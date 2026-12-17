//! Owned binding between prepared station media and released runtime providers.

use std::ffi::{c_int, c_void};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use usbradioplus_asl3::{
    AdapterSetupError, AppRptConverter, ControllerState, EchoConfiguration, ReceivePublisher,
};
use usbradioplus_radio::{
    ControlObserver, RadioError, RadioProvider, ReceiveEndpoint, TransmitEndpoint,
};
use usbradioplus_ring::RingProvider;
use usbradioplus_runtime::ProcessingGeneration;

use crate::{
    ControllerTransport, PreparedStation, ProgramRingConsumer, ProgramRingSetupError, StationPlan,
    prepare_program_ring,
};

/// Exact native source identity and raw-versus-speech receive qualification.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DirectReceiveMetadata {
    /// Exact complete record size.
    pub struct_size: u32,
    /// Receive metadata version.
    pub abi_version: u32,
    /// Source radio generation.
    pub generation_id: u64,
    /// First source-native frame in this span.
    pub first_sample_index: u64,
    /// Exact accompanying mono sample count.
    pub frame_count: u32,
    /// RF and guard qualification before VAD, zero or one.
    pub raw_receiver_keyed: u32,
    /// Speech-admitted receive, zero or one.
    pub receiver_keyed: u32,
    /// Effective mode: off0, kerchunk1, on2.
    pub vad_mode: u32,
    /// Current or most recent qualified RF burst identity.
    pub rf_burst_id: u64,
    /// Last fresh voiced decision, `u64::MAX` if absent.
    pub vad_voice_sample_index: u64,
    /// Minimum external-ring reserve in native frames.
    pub vad_preroll_frames: u32,
    /// Latest actual neural decision, zero or one.
    pub vad_voice_active: u32,
    /// Latest normalized neural score; priming is not speech.
    pub vad_score: f32,
    /// Zero success; negative cancels receive even when source identity is unavailable.
    pub status: i32,
}

impl DirectReceiveMetadata {
    /// Exact historical receive metadata ABI.
    pub const ABI_VERSION: u32 = 1;
}

/// Complete native Product ABI 8 receive record; v1 is the first member.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DirectReceiveMetadataV2 {
    /// Shared wire prefix. Size and version describe this record.
    pub v1: DirectReceiveMetadata,
    /// Independently resolved carrier for this source-native span.
    pub carrier_active: u32,
    /// Independent qualification indication, which can be CTCSS or DCS.
    pub subaudible_active: u32,
    /// Exact DSP CTCSS table index, or -1 when not decoded.
    pub ctcss_decode_index: i32,
    /// Separate configured DCS validity; this is not CTCSS.
    pub dcs_valid: u32,
}

impl DirectReceiveMetadataV2 {
    /// Exact callback metadata ABI including independent source-timed signals.
    pub const ABI_VERSION: u32 = 2;

    /// Publish only the metadata prefix negotiated by the retained callback.
    pub(crate) fn for_callbacks(mut self, callbacks: DirectCallbacks) -> Self {
        if callbacks.abi_version == DirectCallbacks::METADATA_V1_ABI_VERSION {
            self.v1.struct_size = std::mem::size_of::<DirectReceiveMetadata>() as u32;
            self.v1.abi_version = DirectReceiveMetadata::ABI_VERSION;
        }
        self
    }

    pub(crate) fn from_result(result: usbradioplus_radio::ReceiveResult) -> Self {
        Self {
            v1: DirectReceiveMetadata {
                struct_size: std::mem::size_of::<Self>() as u32,
                abi_version: Self::ABI_VERSION,
                generation_id: result.generation_id,
                first_sample_index: result.first_sample_index,
                frame_count: result.frame_count,
                raw_receiver_keyed: u32::from(result.raw_receiver_keyed),
                receiver_keyed: u32::from(result.receiver_keyed),
                vad_mode: result.vad_mode as u32,
                rf_burst_id: result.rf_burst_id,
                vad_voice_sample_index: result.vad_voice_sample_index,
                vad_preroll_frames: result.vad_preroll_frames,
                vad_voice_active: u32::from(result.vad_voice_active),
                vad_score: result.vad_score,
                status: 0,
            },
            carrier_active: u32::from(result.carrier_active),
            subaudible_active: u32::from(result.subaudible_active),
            ctcss_decode_index: result
                .ctcss_decoded
                .map_or(-1, |tone| i32::from(tone.get())),
            dcs_valid: u32::from(result.dcs_valid),
        }
    }
}

/// Borrowed native 48 kHz mono F32 callback pair for the private initial-alpha POC.
/// Each callback processes exactly `frame_count` mutable samples and returns zero
/// on success. Context ownership stays with the attaching controller.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DirectCallbacks {
    /// Exact byte size of this descriptor.
    pub struct_size: u32,
    /// Exact direct-callback contract version, seven with metadata v1 or eight with v2.
    pub abi_version: u32,
    /// Borrowed receive context, valid until synchronous stream shutdown.
    pub receive_context: *mut c_void,
    /// Process USB receive DSP output and its source-associated qualification.
    pub receive: Option<
        unsafe extern "C" fn(*mut c_void, *const DirectReceiveMetadata, *mut f32, u32) -> c_int,
    >,
    /// Borrowed transmit context, valid until synchronous stream shutdown.
    pub transmit_context: *mut c_void,
    /// Fill PCM and write zero/one transmitter-key and CTCSS-enable results.
    pub transmit:
        Option<unsafe extern "C" fn(*mut c_void, *mut f32, u32, *mut u32, *mut u32) -> c_int>,
    /// Host writes the accepted version only after successful synchronous retention.
    pub accepted_abi_version: u32,
    /// Optional TX-owner metadata exchange. Input flags: remote enabled1,
    /// receive permitted2, transmit permitted4, non-FM8, local unqualified open16.
    /// Output flags: linked-source activity before muting (bit 0, including buffered
    /// tails), and preserve the current block's timing through TX settle (bit 1).
    /// Only the exchange after PCM rendering applies to that block.
    pub metadata: Option<unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> c_int>,
}

// SAFETY: attaching requires independently serialized, thread-movable callback
// contexts that support concurrent RX/TX calls until synchronous shutdown.
unsafe impl Send for DirectCallbacks {}
// SAFETY: shared descriptor copies are immutable; the attaching contract assigns
// exclusive RX and TX owners and requires disjoint or synchronized context data.
unsafe impl Sync for DirectCallbacks {}

impl DirectCallbacks {
    /// Exact direct-callback contract including protected timing and keying outputs.
    pub const ABI_VERSION: u32 = 8;
    /// Existing callback descriptor using the original receive metadata prefix.
    pub const METADATA_V1_ABI_VERSION: u32 = 7;
    /// Metadata reports linked traffic before controller muting.
    pub const TX_LINKED: u32 = 1;
    /// Metadata protects the current programme block from catch-up.
    pub const TX_PRESERVE_TIMING: u32 = 2;

    /// Validate the exact initial-alpha boundary before copying callback pointers.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.is_valid_native()
            && !self.receive_context.is_null()
            && !self.transmit_context.is_null()
    }

    /// Validate native callbacks, whose functions may deliberately use no context.
    #[must_use]
    pub fn is_valid_native(&self) -> bool {
        self.struct_size as usize == std::mem::size_of::<Self>()
            && matches!(
                self.abi_version,
                Self::ABI_VERSION | Self::METADATA_V1_ABI_VERSION
            )
            && self.receive.is_some()
            && self.transmit.is_some()
    }
}

/// ASL3 controller resources selected for one prepared station.
pub enum ControllerSetup {
    /// Fixed 8 kHz app_rpt compatibility transport.
    AppRpt {
        /// Prepared native-to-app_rpt sample-rate converter.
        converter: Box<dyn AppRptConverter>,
        /// Bounded callback-to-Asterisk handoff slots.
        handoff_slots: usize,
        /// Retained app_rpt echo configuration.
        echo: EchoConfiguration,
    },
    /// Native 48 kHz rpt_advanced transport.
    RptAdvanced {
        /// Bounded callback-to-Asterisk handoff slots.
        handoff_slots: usize,
    },
}

impl ControllerSetup {
    const fn transport(&self) -> ControllerTransport {
        match self {
            Self::AppRpt { .. } => ControllerTransport::AppRpt,
            Self::RptAdvanced { .. } => ControllerTransport::RptAdvanced,
        }
    }

    fn prepare(
        self,
        program: Box<dyn usbradioplus_asl3::ProgramProducer>,
    ) -> Result<(ReceivePublisher, ControllerState), AdapterSetupError> {
        match self {
            Self::AppRpt {
                converter,
                handoff_slots,
                echo,
            } => ControllerState::prepare_app_rpt(converter, program, handoff_slots, echo),
            Self::RptAdvanced { handoff_slots } => {
                ControllerState::prepare_advanced(program, handoff_slots)
            }
        }
    }
}

/// Failure while binding one already-prepared station to runtime providers.
#[derive(Debug)]
pub enum StationMediaError {
    /// Controller resources target the other configured transport.
    ControllerTransportMismatch,
    /// The released program-ring provider rejected setup.
    ProgramRing(ProgramRingSetupError),
    /// The ASL3 callback handoff rejected setup.
    Controller(AdapterSetupError),
    /// The released radio provider rejected setup or warmup.
    Radio(RadioError),
}

impl fmt::Display for StationMediaError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ControllerTransportMismatch => {
                formatter.write_str("controller setup does not match the station transport")
            }
            Self::ProgramRing(error) => error.fmt(formatter),
            Self::Controller(error) => error.fmt(formatter),
            Self::Radio(error) => write!(formatter, "radio session setup failed: {error}"),
        }
    }
}

impl std::error::Error for StationMediaError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::ControllerTransportMismatch => None,
            Self::ProgramRing(error) => Some(error),
            Self::Controller(error) => Some(error),
            Self::Radio(error) => Some(error),
        }
    }
}

impl From<ProgramRingSetupError> for StationMediaError {
    fn from(error: ProgramRingSetupError) -> Self {
        Self::ProgramRing(error)
    }
}

impl From<AdapterSetupError> for StationMediaError {
    fn from(error: AdapterSetupError) -> Self {
        Self::Controller(error)
    }
}

impl From<RadioError> for StationMediaError {
    fn from(error: RadioError) -> Self {
        Self::Radio(error)
    }
}

/// Persistent owners for one warmed station media binding.
pub struct StationMedia {
    /// Immutable effective station plan.
    pub plan: StationPlan,
    /// Sole local receive callback owner.
    pub receive: StationReceive,
    /// Sole radio transmit callback owner.
    pub transmit: StationTransmit,
    /// Sole radio event and diagnostic observer.
    pub control: StationControl,
    /// Serialized ASL3 delivery, program, and compatibility owner.
    pub controller: ControllerState,
}

/// Native radio media with no ASL controller, delivery handoff, or program ring.
pub struct NativeStationMedia {
    pub(crate) config: usbradioplus_radio::SessionConfig,
    pub(crate) receive: StationReceive,
    pub(crate) transmit: StationTransmit,
    pub(crate) control: StationControl,
}

impl NativeStationMedia {
    /// Bind already prepared processing to native exact-frame callbacks.
    ///
    /// # Safety
    /// The callback contract and contexts must remain live until synchronous
    /// stream shutdown; receive and transmit have independent serial owners.
    pub unsafe fn prepare(
        config: usbradioplus_radio::SessionConfig,
        processing: ProcessingGeneration,
        provider: RadioProvider,
        callbacks: DirectCallbacks,
    ) -> Result<Self, StationMediaError> {
        if !callbacks.is_valid_native() {
            return Err(StationMediaError::ControllerTransportMismatch);
        }
        let direct = Arc::new(crate::program::DirectProgram::default());
        // SAFETY: no callbacks or radio session exist during preparation.
        unsafe {
            direct.prepare(config.maximum_transmit_frame_count as usize);
        }
        let mut resources = Arc::new(MediaResources {
            processing,
            program_ring: None,
            direct: Arc::clone(&direct),
        });
        let resources_mut = Arc::get_mut(&mut resources).expect("new resources are uniquely owned");
        // SAFETY: each endpoint below retains this stable allocation until destruction.
        let (receive, transmit, control) =
            unsafe { prepare_owned_session(provider, &config, resources_mut)? };
        Ok(Self {
            config,
            receive: StationReceive {
                radio: receive,
                inactive_qualifier_levels: crate::runtime::inactive_qualifier_levels(
                    config.qualification,
                ),
                controller: None,
                direct: Some(callbacks),
                qualification: None,
                _resources: Arc::clone(&resources),
            },
            transmit: StationTransmit {
                radio: transmit,
                physical_duplex: config.qualification.radio_duplex,
                direct: Some(callbacks),
                native: true,
                program: direct,
                _resources: Arc::clone(&resources),
            },
            control: StationControl {
                radio: control,
                _resources: resources,
            },
        })
    }
}

impl StationMedia {
    /// Attach borrowed direct endpoints before opening the station stream.
    ///
    /// # Safety
    /// Contexts and executable callbacks must outlive this media and every runtime
    /// made from it, until synchronous shutdown. RX and TX may run concurrently;
    /// each endpoint must be nonblocking, allocation-free, lock-free and must not
    /// unwind or mutate reference counts. No Asterisk calls are permitted there.
    ///
    /// # Errors
    /// Rejects incompatible transport, malformed descriptors and repeat attachment.
    pub unsafe fn set_direct_callbacks(
        &mut self,
        callbacks: DirectCallbacks,
    ) -> Result<(), StationMediaError> {
        if self.plan.transport() != ControllerTransport::RptAdvanced
            || !callbacks.is_valid()
            || self.receive.direct.is_some()
        {
            return Err(StationMediaError::ControllerTransportMismatch);
        }
        // SAFETY: media has not been opened; its sole TX owner has no live callback.
        unsafe {
            self.transmit
                .program
                .prepare(self.plan.radio().maximum_transmit_frame_count as usize);
        }
        self.receive.direct = Some(callbacks);
        self.transmit.direct = Some(callbacks);
        Ok(())
    }
}

/// Sole local receive callback owner and its ASL3 publication endpoint.
pub struct StationReceive {
    pub(crate) inactive_qualifier_levels: u32,
    radio: ReceiveEndpoint<'static>,
    controller: Option<ReceivePublisher>,
    pub(crate) direct: Option<DirectCallbacks>,
    qualification: Option<Arc<AtomicU32>>,
    _resources: Arc<MediaResources>,
}

impl StationReceive {
    pub(crate) fn publish_qualification(
        &self,
        qualification: usbradioplus_asl3::ReceiveQualification,
    ) {
        if let Some(shared) = &self.qualification {
            shared.store(
                crate::program::pack_qualification(qualification),
                Ordering::Release,
            );
        }
    }

    /// Borrow the released radio receive endpoint for one bounded callback.
    pub fn radio(&mut self) -> &mut ReceiveEndpoint<'static> {
        &mut self.radio
    }

    /// Borrow the matching non-waiting ASL3 receive publisher.
    pub fn controller(&mut self) -> &mut ReceivePublisher {
        self.controller
            .as_mut()
            .expect("ASL receive owner has a publisher")
    }
}

/// Sole hardware-paced radio transmit callback owner.
pub struct StationTransmit {
    radio: TransmitEndpoint<'static>,
    pub(crate) physical_duplex: bool,
    pub(crate) direct: Option<DirectCallbacks>,
    pub(crate) native: bool,
    program: Arc<crate::program::DirectProgram>,
    _resources: Arc<MediaResources>,
}

impl StationTransmit {
    pub(crate) fn processing(&self) -> &ProcessingGeneration {
        &self._resources.processing
    }

    pub(crate) fn stage_direct(&mut self, samples: &[f32], preserve_timing: bool) {
        // SAFETY: this sole TX owner stages before invoking radio.render(). The
        // separate source cell is shared; the borrowed consumer is never accessed.
        unsafe {
            self.program.stage(samples, preserve_timing);
        }
    }

    /// Borrow the released radio transmit endpoint for one bounded callback.
    pub fn radio(&mut self) -> &mut TransmitEndpoint<'static> {
        &mut self.radio
    }
}

/// Sole control-plane observer of radio events and diagnostics.
pub struct StationControl {
    radio: ControlObserver<'static>,
    _resources: Arc<MediaResources>,
}

impl StationControl {
    pub(crate) fn processing(&self) -> &ProcessingGeneration {
        &self._resources.processing
    }

    pub(crate) fn validate_update(
        &self,
        update: &usbradioplus_radio::PreparedUpdate<'_>,
    ) -> Result<(), RadioError> {
        self.radio.validate_update(update)
    }

    /// Borrow the released radio control observer.
    pub fn radio(&mut self) -> &mut ControlObserver<'static> {
        &mut self.radio
    }
}

struct MediaResources {
    processing: ProcessingGeneration,
    program_ring: Option<ProgramRingConsumer>,
    direct: Arc<crate::program::DirectProgram>,
}

// SAFETY: MediaResources has no public access after binding. Session creation
// splits every processor and the ring consumer into the radio ABI's one serial
// receive owner or one serial transmit owner. The three endpoint wrappers each
// retain this allocation, and field declaration order drops the endpoint before
// its resource lease, so the final session destruction always precedes resource
// destruction.
unsafe impl Send for MediaResources {}
// SAFETY: The same split gives distinct callback contexts exclusive mutation;
// only the radio ABI's lock-free observer reads concurrently.
unsafe impl Sync for MediaResources {}

impl PreparedStation {
    /// Bind prepared processing to the released program-ring and radio providers.
    ///
    /// This control-plane operation allocates and warms all remaining state. It
    /// opens no device and does not publish the resulting callbacks.
    ///
    /// # Errors
    ///
    /// Returns an error when controller resources target the wrong transport or
    /// any released provider rejects construction or warmup.
    pub fn bind_media(
        self,
        ring_provider: RingProvider,
        radio_provider: RadioProvider,
        controller_setup: ControllerSetup,
    ) -> Result<StationMedia, StationMediaError> {
        if self.plan().transport() != controller_setup.transport() {
            return Err(StationMediaError::ControllerTransportMismatch);
        }
        let (program, program_ring) =
            prepare_program_ring(ring_provider, self.plan().program_ring())?;
        let qualification = Arc::clone(&program_ring.qualification);
        let direct_program = program_ring.direct_source();
        let (controller_publisher, controller) = controller_setup.prepare(program)?;
        let (plan, processing) = self.into_parts();
        let mut resources = Arc::new(MediaResources {
            processing,
            program_ring: Some(program_ring),
            direct: Arc::clone(&direct_program),
        });
        // A fresh Arc is uniquely mutable until the callback ports are captured.
        let resources_mut = Arc::get_mut(&mut resources).expect("a new Arc has one owner");
        // SAFETY: each returned endpoint retains an Arc lease to this stable
        // allocation, and its endpoint field is dropped before that lease.
        let (receive, transmit, control) =
            unsafe { prepare_owned_session(radio_provider, plan.radio(), resources_mut)? };
        let physical_duplex = plan.radio().qualification.radio_duplex;
        let inactive_qualifier_levels =
            crate::runtime::inactive_qualifier_levels(plan.radio().qualification);
        Ok(StationMedia {
            plan,
            receive: StationReceive {
                radio: receive,
                inactive_qualifier_levels,
                controller: Some(controller_publisher),
                direct: None,
                qualification: Some(qualification),
                _resources: Arc::clone(&resources),
            },
            transmit: StationTransmit {
                radio: transmit,
                physical_duplex,
                direct: None,
                native: false,
                program: direct_program,
                _resources: Arc::clone(&resources),
            },
            control: StationControl {
                radio: control,
                _resources: resources,
            },
            controller,
        })
    }
}

type OwnedEndpoints = (
    ReceiveEndpoint<'static>,
    TransmitEndpoint<'static>,
    ControlObserver<'static>,
);

unsafe fn prepare_owned_session(
    provider: RadioProvider,
    config: &usbradioplus_radio::SessionConfig,
    resources: &mut MediaResources,
) -> Result<OwnedEndpoints, RadioError> {
    let program_ring = match &mut resources.program_ring {
        Some(ring) => ring.radio_port(),
        // SAFETY: the caller keeps this source stable and assigns a sole TX owner.
        None => unsafe { resources.direct.radio_port() },
    };
    let ports = resources.processing.session_ports(program_ring);
    let endpoints = provider.prepare(config, ports)?.split();
    // SAFETY: the caller keeps the stable MediaResources allocation live until
    // all returned endpoints have been dropped. Erasing only the borrow marker
    // does not alter any endpoint representation or callback pointer.
    Ok(unsafe {
        std::mem::transmute::<
            (
                ReceiveEndpoint<'_>,
                TransmitEndpoint<'_>,
                ControlObserver<'_>,
            ),
            OwnedEndpoints,
        >(endpoints)
    })
}

#[cfg(test)]
#[path = "tests/media_tests.rs"]
pub(crate) mod tests;
