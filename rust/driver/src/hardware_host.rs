//! Physical-device ownership for one prepared station.
//!
//! The audio callbacks own only native PCM work. This host resolves one
//! canonical CM119 and runs USB/parallel control I/O on a bounded non-real-time
//! service thread. Both compositions apply their configured ALSA hardware gains;
//! native startup preserves omitted controls and all unrelated hardware tuning.

#[cfg(test)]
use crate::hardware_site::SiteReadQuality;
use crate::hardware_site::{
    SiteBank, SiteBankState, SiteCache, SiteDigitalBinding, SiteDigitalRequest,
    SiteDigitalSnapshot, SiteError,
};
use crate::remote_hardware::{EncoderBank, PhysicalPttControl, RemotePttSource};
use crate::{RemoteQueue, RemoteRequestError, RemoteSetup, RemoteTicket};
use usbradioplus_core::remote_operation::RemoteOperation;
#[path = "ordinary_hamlib.rs"]
mod ordinary_hamlib;
#[path = "hardware_remote.rs"]
mod remote;
use ordinary_hamlib::OrdinaryRig;
#[path = "transport_claim.rs"]
mod transport_claim;
use std::cell::{Cell, RefCell, RefMut};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{
    Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError, sync_channel,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use usbradioplus_asl3::{ControlAction, ControlMessage};
use usbradioplus_audio::{
    AudioError, AudioProvider, Mixer, MixerPath, SelectedDevice, StreamTiming,
};
use usbradioplus_core::ChannelConfiguration;
use usbradioplus_core::radio_control::{
    CtcssTone, GpioPin, OutputRequest, ParallelPin, ParallelRadioRequest, RemoteRadio,
};
use usbradioplus_gpio::{
    Cm119Device, Cm119Inputs, Cm119Outputs, Cm119Pulse, Cm119Statistics, EepromImage, GpioAdapter,
    GpioError, ParallelDevice, ParallelInputs, ParallelOutputs, ParallelPulse, ParallelRbi1,
    ParallelRtx, ParallelStatistics,
};
use usbradioplus_radio::RadioProvider;
use usbradioplus_runtime::NativeProcessingFactory;
use usbradioplus_station::{
    ControllerTransport, HardwareInputs, HardwarePlan, HardwarePlanError, ParallelPlan,
    ReceiveObservation, SelectedHardwarePlan, SharedHardwareState, StationControlHost,
    StationMedia, StationPlan, StationRuntime, StationRuntimeStatistics, StationUpdate,
    StationUpdateError, StationUpdatePreparation,
};

const SERVICE_INTERVAL: Duration = Duration::from_millis(5);
const NATIVE_SERVICE_INTERVAL: Duration = Duration::from_millis(2);
const RETRY_INTERVAL: Duration = Duration::from_millis(500);
const CONTROL_QUEUE_CAPACITY: usize = 32;
const INPUT_EVENT_QUEUE_CAPACITY: usize = 64;
const CONTROL_TICK_MILLISECONDS: u32 = 100;
const CONTROL_RESPONSE_TIMEOUT: Duration = Duration::from_secs(2);
const CLIP_LED_HOLD: Duration = Duration::from_millis(500);
const PARALLEL_BINARY_MASK: u8 = 0xf0;
const PARALLEL_RBI1_CONTROL_MASK: u8 = 0x03;
const PARALLEL_RTX_CONTROL_MASK: u8 = 0x1f;
const PARALLEL_RTX_TRANSMIT_MASK: u8 = 0x08;
const PARALLEL_RTX_POWER_MASK: u8 = 0x10;
const EEPROM_TUNING_START_WORD: usize = 51;
const EEPROM_RECEIVE_MIXER_OFFSET: usize = 1;
const EEPROM_TRANSMIT_A_MIXER_OFFSET: usize = 2;
const EEPROM_TRANSMIT_B_MIXER_OFFSET: usize = 3;
const EEPROM_TRANSMIT_CTCSS_OFFSET: usize = 8;
const EEPROM_RECEIVE_SQUELCH_OFFSET: usize = 9;
const MAXIMUM_TUNING_LEVEL: u16 = 999;

/// Hardware operation which most recently failed.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HardwareOperation {
    /// Opening the selected CM119 HID interface.
    OpenCm119 = 1,
    /// Opening the configured parallel port.
    OpenParallel,
    /// Publishing CM119 outputs.
    PublishCm119,
    /// Servicing CM119 HID input and output.
    ServiceCm119,
    /// Reading CM119 inputs.
    ReadCm119,
    /// Reading CM119 statistics.
    ReadCm119Statistics,
    /// Publishing parallel-port outputs.
    PublishParallel,
    /// Servicing parallel-port input and output.
    ServiceParallel,
    /// Reading parallel-port inputs.
    ReadParallel,
    /// Reading parallel-port statistics.
    ReadParallelStatistics,
    /// Scheduling a CM119 GPIO pulse.
    PulseCm119,
    /// Scheduling a parallel-port pulse.
    PulseParallel,
    /// Reading CM119 tuning EEPROM.
    ReadEeprom,
    /// Writing CM119 tuning EEPROM.
    WriteEeprom,
    /// Applying a parallel-port binary channel selection.
    SelectChannel,
    /// Programming a parallel-port RTX synthesizer.
    ProgramRemoteRadio,
    /// Releasing a parallel-port RTX transmitter.
    ClearRemoteRadioTransmit,
    /// Applying CM119 hardware local-repeat gain or switching.
    ApplySidetone,
    /// Confirming the serviced CM119 PTT level before remote retune.
    ConfirmCm119Ptt,
    /// Confirming all serviced parallel PTT bits before remote retune.
    ConfirmParallelPtt,
    /// Selected remote engine or CAT/DSP owner failure.
    RemoteControl,
    /// Opening, servicing or safely retiring dedicated serial modem lines.
    Serial,
    /// Applying or confirming ordinary Hamlib PTT.
    HamlibPtt,
    /// Sampling an explicitly selected evdev observation endpoint.
    Keyboard,
}

impl HardwareOperation {
    fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::OpenCm119),
            2 => Some(Self::OpenParallel),
            3 => Some(Self::PublishCm119),
            4 => Some(Self::ServiceCm119),
            5 => Some(Self::ReadCm119),
            6 => Some(Self::ReadCm119Statistics),
            7 => Some(Self::PublishParallel),
            8 => Some(Self::ServiceParallel),
            9 => Some(Self::ReadParallel),
            10 => Some(Self::ReadParallelStatistics),
            11 => Some(Self::PulseCm119),
            12 => Some(Self::PulseParallel),
            13 => Some(Self::ReadEeprom),
            14 => Some(Self::WriteEeprom),
            15 => Some(Self::SelectChannel),
            16 => Some(Self::ProgramRemoteRadio),
            17 => Some(Self::ClearRemoteRadioTransmit),
            18 => Some(Self::ApplySidetone),
            19 => Some(Self::ConfirmCm119Ptt),
            20 => Some(Self::ConfirmParallelPtt),
            21 => Some(Self::RemoteControl),
            22 => Some(Self::Serial),
            23 => Some(Self::HamlibPtt),
            24 => Some(Self::Keyboard),
            _ => None,
        }
    }
}

impl fmt::Display for HardwareOperation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::OpenCm119 => "open CM119",
            Self::OpenParallel => "open parallel port",
            Self::PublishCm119 => "publish CM119 outputs",
            Self::ServiceCm119 => "service CM119",
            Self::ReadCm119 => "read CM119 inputs",
            Self::ReadCm119Statistics => "read CM119 statistics",
            Self::PublishParallel => "publish parallel outputs",
            Self::ServiceParallel => "service parallel port",
            Self::ReadParallel => "read parallel inputs",
            Self::ReadParallelStatistics => "read parallel statistics",
            Self::PulseCm119 => "schedule CM119 pulse",
            Self::PulseParallel => "schedule parallel pulse",
            Self::ReadEeprom => "read CM119 EEPROM",
            Self::WriteEeprom => "write CM119 EEPROM",
            Self::SelectChannel => "select parallel channel",
            Self::ProgramRemoteRadio => "program parallel remote radio",
            Self::ClearRemoteRadioTransmit => "release parallel remote-radio transmitter",
            Self::ApplySidetone => "apply CM119 hardware local repeat",
            Self::ConfirmCm119Ptt => "confirm serviced CM119 PTT",
            Self::ConfirmParallelPtt => "confirm serviced parallel PTT",
            Self::RemoteControl => "service remote radio",
            Self::Serial => "service dedicated serial modem lines",
            Self::HamlibPtt => "service ordinary Hamlib PTT",
            Self::Keyboard => "sample held keyboard input",
        })
    }
}

/// Failure to compose or operate one physical station.
#[derive(Debug)]
pub enum HardwareStationError {
    /// PortAudio/ALSA selection, mixer, or stream failure.
    Audio(AudioError),
    /// The selected audio endpoint conflicts with the configured HID identity.
    Plan(HardwarePlanError),
    /// CM119 or parallel-port adapter failure.
    Gpio {
        /// Operation which failed.
        operation: HardwareOperation,
        /// Adapter failure.
        source: GpioError,
    },
    /// Querying the selected CM119 identity without opening it failed.
    GpioProbe(GpioError),
    /// The audio-selected CM119 is absent from the GPIO provider.
    GpioNotPresent,
    /// A GPIO or parallel output is not configured for product control.
    UnavailableOutput,
    /// A pulse duration cannot be represented in milliseconds.
    PulseTooLong,
    /// The bounded control queue is full.
    ControlQueueFull,
    /// Hardware service is not running.
    NotRunning,
    /// EEPROM tuning storage is disabled in station configuration.
    EepromDisabled,
    /// A synchronous control-plane request did not complete within its bound.
    ControlTimeout,
    /// The hardware service thread terminated unexpectedly.
    WorkerPanicked,
    /// Preparing or adopting a callback-owned radio update failed.
    Update(StationUpdateError),
    /// Spare-pin ownership or cached-snapshot validation failed.
    Site(SiteError),
}

impl fmt::Display for HardwareStationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Audio(error) => write!(formatter, "audio hardware failed: {error}"),
            Self::Plan(error) => write!(formatter, "hardware identity failed: {error}"),
            Self::Gpio { operation, source } => write!(formatter, "{operation} failed: {source}"),
            Self::GpioProbe(error) => write!(formatter, "probe CM119 identity failed: {error}"),
            Self::GpioNotPresent => formatter.write_str("selected CM119 is not present on GPIO"),
            Self::UnavailableOutput => formatter.write_str("output is not configured for control"),
            Self::PulseTooLong => formatter.write_str("output pulse duration is too long"),
            Self::ControlQueueFull => formatter.write_str("hardware control queue is full"),
            Self::NotRunning => formatter.write_str("hardware service is not running"),
            Self::EepromDisabled => formatter.write_str("EEPROM tuning storage is disabled"),
            Self::ControlTimeout => formatter.write_str("hardware control request timed out"),
            Self::WorkerPanicked => formatter.write_str("hardware service thread panicked"),
            Self::Update(error) => write!(formatter, "station update failed: {error}"),
            Self::Site(error) => write!(formatter, "site hardware request failed: {error:?}"),
        }
    }
}

impl std::error::Error for HardwareStationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Audio(error) => Some(error),
            Self::Plan(error) => Some(error),
            Self::Gpio { source, .. } => Some(source),
            Self::GpioProbe(error) => Some(error),
            Self::Update(error) => Some(error),
            _ => None,
        }
    }
}

impl From<AudioError> for HardwareStationError {
    fn from(error: AudioError) -> Self {
        Self::Audio(error)
    }
}

impl From<StationUpdateError> for HardwareStationError {
    fn from(error: StationUpdateError) -> Self {
        Self::Update(error)
    }
}

impl From<HardwarePlanError> for HardwareStationError {
    fn from(error: HardwarePlanError) -> Self {
        Self::Plan(error)
    }
}

/// Lock-free snapshot of non-real-time hardware service health.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HardwareServiceStatistics {
    /// Completed service attempts.
    pub service_cycles: u64,
    /// Service attempts which failed.
    pub service_failures: u64,
    /// Most recent failing operation, retained after recovery.
    pub last_failure: Option<HardwareOperation>,
    /// Latest CM119 adapter statistics.
    pub cm119: Cm119Statistics,
    /// Latest parallel-port statistics when configured.
    pub parallel: Option<ParallelStatistics>,
    /// Input edges dropped because the bounded consumer queue was full.
    pub dropped_input_events: u64,
}

/// Physical digital input which changed state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HardwareInput {
    /// One-based CM119 GPIO input.
    Cm119(GpioPin),
    /// Physical parallel-port status input: 10, 12, 13, or 15.
    Parallel(u8),
}

/// One ordinary hardware-input edge for the Asterisk control boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HardwareInputEvent {
    /// Input whose logical state changed.
    pub input: HardwareInput,
    /// New logical state.
    pub active: bool,
}

/// Persistent operator-controlled hardware state transferable across reload.
///
/// Timed pulses are deliberately excluded and restart from the inactive state;
/// retained state covers ordinary outputs, parallel channel selection, and the
/// current parallel remote-radio request. Site outputs transfer their safe
/// levels, never a retired owner's active intent or ownership generation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HardwareTransientState {
    cm119_output_mask: u8,
    parallel_output_mask: u8,
    remote_radio: Option<RemoteRadio>,
    site_safe_high: [u8; 2],
}

impl HardwareTransientState {
    /// Return the retained logical CM119 output mask.
    #[must_use]
    pub const fn cm119_output_mask(self) -> u8 {
        self.cm119_output_mask
    }

    /// Return the retained logical parallel-port output and channel mask.
    #[must_use]
    pub const fn parallel_output_mask(self) -> u8 {
        self.parallel_output_mask
    }

    /// Return the retained parallel remote-radio request.
    #[must_use]
    pub const fn remote_radio(self) -> Option<RemoteRadio> {
        self.remote_radio
    }
}

/// Complete physical-station diagnostic snapshot.
#[derive(Clone, Debug, PartialEq)]
pub struct HardwareStationDiagnostics {
    /// PortAudio and native callback statistics.
    pub runtime: StationRuntimeStatistics,
    /// PortAudio stream latency and rate.
    pub timing: StreamTiming,
    /// CM119 and optional parallel-port service statistics.
    pub hardware: HardwareServiceStatistics,
    /// Latest complete native receive measurement.
    pub receive: ReceiveObservation,
}

/// One user-adjustable CM119 audio mixer path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HardwareMixer {
    /// Receiver capture level.
    Receive,
    /// First transmitter playback output.
    TransmitA,
    /// Second transmitter playback output.
    TransmitB,
}

/// Current persisted radio tuning independent of EEPROM word layout.
///
/// Mixer and signaling values retain their established zero-through-999
/// calibration scales. Raw EEPROM offsets remain private to this host.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EepromTuning {
    /// Receiver hardware-mixer level.
    receive_mixer_level: u16,
    /// Transmitter output-A hardware-mixer level.
    transmit_a_mixer_level: u16,
    /// Transmitter output-B hardware-mixer level.
    transmit_b_mixer_level: u16,
    /// Generated transmit CTCSS peak level.
    transmit_ctcss_level: u16,
    /// DSP carrier-squelch threshold.
    receive_squelch_level: u16,
}

impl EepromTuning {
    /// Construct one complete current tuning set.
    ///
    /// Returns `None` when any value is outside its zero-through-999 scale.
    #[must_use]
    pub fn new(
        receive_mixer_level: u16,
        transmit_a_mixer_level: u16,
        transmit_b_mixer_level: u16,
        transmit_ctcss_level: u16,
        receive_squelch_level: u16,
    ) -> Option<Self> {
        let tuning = Self {
            receive_mixer_level,
            transmit_a_mixer_level,
            transmit_b_mixer_level,
            transmit_ctcss_level,
            receive_squelch_level,
        };
        tuning.valid().then_some(tuning)
    }

    /// Return the receiver hardware-mixer level.
    #[must_use]
    pub const fn receive_mixer_level(self) -> u16 {
        self.receive_mixer_level
    }

    /// Return the transmitter output-A hardware-mixer level.
    #[must_use]
    pub const fn transmit_a_mixer_level(self) -> u16 {
        self.transmit_a_mixer_level
    }

    /// Return the transmitter output-B hardware-mixer level.
    #[must_use]
    pub const fn transmit_b_mixer_level(self) -> u16 {
        self.transmit_b_mixer_level
    }

    /// Return the generated transmit CTCSS level.
    #[must_use]
    pub const fn transmit_ctcss_level(self) -> u16 {
        self.transmit_ctcss_level
    }

    /// Return the DSP carrier-squelch threshold.
    #[must_use]
    pub const fn receive_squelch_level(self) -> u16 {
        self.receive_squelch_level
    }

    fn decode(image: &EepromImage) -> Option<Self> {
        if !image.magic_valid || !image.checksum_valid {
            return None;
        }
        Self::new(
            image.words[EEPROM_TUNING_START_WORD + EEPROM_RECEIVE_MIXER_OFFSET],
            image.words[EEPROM_TUNING_START_WORD + EEPROM_TRANSMIT_A_MIXER_OFFSET],
            image.words[EEPROM_TUNING_START_WORD + EEPROM_TRANSMIT_B_MIXER_OFFSET],
            image.words[EEPROM_TUNING_START_WORD + EEPROM_TRANSMIT_CTCSS_OFFSET],
            image.words[EEPROM_TUNING_START_WORD + EEPROM_RECEIVE_SQUELCH_OFFSET],
        )
    }

    fn valid(self) -> bool {
        [
            self.receive_mixer_level,
            self.transmit_a_mixer_level,
            self.transmit_b_mixer_level,
            self.transmit_ctcss_level,
            self.receive_squelch_level,
        ]
        .into_iter()
        .all(|value| value <= MAXIMUM_TUNING_LEVEL)
    }

    fn encode(self) -> EepromImage {
        let mut image = EepromImage::default();
        image.words[EEPROM_TUNING_START_WORD + EEPROM_RECEIVE_MIXER_OFFSET] =
            self.receive_mixer_level;
        image.words[EEPROM_TUNING_START_WORD + EEPROM_TRANSMIT_A_MIXER_OFFSET] =
            self.transmit_a_mixer_level;
        image.words[EEPROM_TUNING_START_WORD + EEPROM_TRANSMIT_B_MIXER_OFFSET] =
            self.transmit_b_mixer_level;
        image.words[EEPROM_TUNING_START_WORD + EEPROM_TRANSMIT_CTCSS_OFFSET] =
            self.transmit_ctcss_level;
        image.words[EEPROM_TUNING_START_WORD + EEPROM_RECEIVE_SQUELCH_OFFSET] =
            self.receive_squelch_level;
        image
    }

    /// Apply persistent tuning to mutable effective configuration before preparation.
    pub fn apply_to(self, configuration: &mut ChannelConfiguration) {
        let station = &mut configuration.station;
        station.hardware.input_gain_db = hardware_level_to_db(self.receive_mixer_level);
        station.hardware.output_a_gain_db = hardware_level_to_db(self.transmit_a_mixer_level);
        station.hardware.output_b_gain_db = hardware_level_to_db(self.transmit_b_mixer_level);
        station.ctcss.transmit_peak_dbfs = ctcss_level_to_dbfs(self.transmit_ctcss_level);
        station.receive.squelch_level = self.receive_squelch_level;
    }
}

/// Canonical device selection and optional startup EEPROM read completed before audio opens.
///
/// The temporary HID owner is closed before this value is returned. A caller
/// may therefore apply the exposed tuning image, rebuild immutable station
/// media, and pass this same selection to [`HardwareStation::open_preflighted`].
#[derive(Clone, Debug, PartialEq)]
pub struct HardwarePreflight {
    selected: SelectedDevice,
    startup_tuning: Option<EepromTuning>,
    eeprom_enabled: bool,
}

impl HardwarePreflight {
    fn new(selected: SelectedDevice, startup_eeprom: Option<EepromImage>) -> Self {
        let startup_tuning = startup_eeprom.as_ref().and_then(EepromTuning::decode);
        Self {
            selected,
            startup_tuning,
            eeprom_enabled: false,
        }
    }

    /// Resolve native audio/GPIO identity and optional startup EEPROM before
    /// immutable radio preparation. The temporary HID owner closes on return;
    /// disabled, unreadable or invalid tuning never changes file configuration.
    pub fn native(
        plan: &HardwarePlan,
        eeprom_enabled: bool,
        audio: AudioProvider,
        gpio: GpioAdapter,
        maximum_frame_count: u32,
    ) -> Result<(Self, SelectedHardwarePlan), HardwareStationError> {
        let (selected, selected_plan) =
            select_native_hardware(plan, audio, gpio, maximum_frame_count)?;
        let startup_eeprom = read_startup_eeprom(&selected_plan, eeprom_enabled, gpio)?;
        let mut preflight = Self::new(selected, startup_eeprom);
        preflight.eeprom_enabled = eeprom_enabled;
        Ok((preflight, selected_plan))
    }

    /// Apply startup EEPROM tuning before immutable station preparation.
    ///
    /// Returns whether a complete valid current tuning image was available.
    pub fn apply_startup_tuning(&self, configuration: &mut ChannelConfiguration) -> bool {
        if let Some(tuning) = self.startup_tuning {
            tuning.apply_to(configuration);
            true
        } else {
            false
        }
    }
}

fn read_startup_eeprom(
    selected: &SelectedHardwarePlan,
    enabled: bool,
    gpio: GpioAdapter,
) -> Result<Option<EepromImage>, HardwareStationError> {
    if !enabled || selected.cm119.is_none() {
        return Ok(None);
    }
    let mut device = gpio
        .open_cm119(selected.cm119.as_ref().expect("configured CM119"))
        .map_err(|source| HardwareStationError::Gpio {
            operation: HardwareOperation::OpenCm119,
            source,
        })?;
    Ok(device
        .read_eeprom()
        .ok()
        .filter(|image| image.magic_valid && image.checksum_valid))
}

/// Select and cross-check native audio/GPIO identity without opening a device or tuning it.
///
/// The physical channel layout and CM119 wiring are supplied by the native caller. A GPIO
/// serial is compared with the audio serial only when both providers report one, preserving
/// standalone discovery semantics. The returned GPIO request retains the probed USB IDs.
///
/// # Errors
///
/// Returns audio selection, configured identity, GPIO presence, or serial mismatch failures.
fn select_audio(plan: &HardwarePlan, audio: AudioProvider) -> Result<SelectedDevice, AudioError> {
    if plan.cm119.is_some() {
        audio.select_device(&plan.audio_selector)
    } else {
        audio.select_alsa_device(&plan.audio_selector)
    }
}

/// Bind exact audio and optional CM119 identity on the shared control path.
/// Generic ALSA audio never probes or opens a USB HID device.
pub fn select_native_hardware(
    plan: &HardwarePlan,
    audio: AudioProvider,
    gpio: GpioAdapter,
    maximum_frame_count: u32,
) -> Result<(SelectedDevice, SelectedHardwarePlan), HardwareStationError> {
    let mut selected = select_audio(plan, audio)?;
    let mut bound = plan.select(&selected, maximum_frame_count)?;
    let Some(cm119) = &mut bound.cm119 else {
        return Ok((selected, bound));
    };
    cm119.usb_port_path = selected
        .interface_path
        .as_deref()
        .ok_or(AudioError::InvalidArgument)?
        .split(':')
        .next()
        .filter(|path| !path.is_empty())
        .ok_or(AudioError::InvalidArgument)?
        .to_owned();
    let identity = gpio.probe(cm119).map_err(HardwareStationError::GpioProbe)?;
    if !identity.present {
        return Err(HardwareStationError::GpioNotPresent);
    }
    if let (Some(audio_serial), Some(gpio_serial)) = (&selected.serial, &identity.serial) {
        if audio_serial != gpio_serial {
            return Err(HardwarePlanError::SerialMismatch.into());
        }
    }
    selected.serial = selected.serial.or(identity.serial);
    cm119.vendor_id = identity.vendor_id;
    cm119.product_id = identity.product_id;
    Ok((selected, bound))
}

/// One selected CM119, its mixers, hardware service, and native station stream.
pub struct HardwareStation {
    runtime: StationRuntime,
    control: StationControlHost,
    maintenance: HardwareMaintenance,
    remote_dsp: Option<usbradioplus_station::RemoteDspControl>,
}

impl HardwareStation {
    pub(crate) fn retire_programme(
        &mut self,
        factory: &NativeProcessingFactory,
        provider: RadioProvider,
        expected_generation: u64,
        request: u64,
    ) -> Result<(), StationUpdateError> {
        if !self.runtime.started()
            || (self
                .remote_dsp
                .as_ref()
                .is_some_and(usbradioplus_station::RemoteDspControl::is_busy)
                && !self.runtime.programme_retirement_pending())
        {
            return Err(StationUpdateError::Busy);
        }
        self.runtime.retire_programme(
            &mut self.control,
            factory,
            provider,
            expected_generation,
            request,
        )
    }

    /// Bind a borrowed serial-TX feedback endpoint while audio is quiescent.
    ///
    /// # Safety
    /// The bounded no-unwind callback and context remain live until stopped
    /// unbind/rebind or quiescent destruction; stop alone retains the binding.
    pub unsafe fn bind_feedback(
        &mut self,
        port: Option<usbradioplus_station::RadioFeedbackPort>,
    ) -> Result<(), HardwareStationError> {
        // SAFETY: forwarded to the same stopped runtime without another owner.
        unsafe { self.runtime.bind_feedback(port) }.map_err(Into::into)
    }

    /// Bind a borrowed final-programme fence while audio is quiescent.
    ///
    /// # Safety
    /// Its bounded no-unwind callback/context remain live until stopped
    /// unbind/rebind or quiescent destruction; stop retains it for restart.
    pub unsafe fn bind_programme_fence(
        &mut self,
        port: Option<usbradioplus_runtime::ProgrammeFence>,
    ) -> Result<(), HardwareStationError> {
        // SAFETY: forwarded to the same stopped runtime without another owner.
        unsafe { self.runtime.bind_programme_fence(port) }.map_err(Into::into)
    }

    /// Select one canonical USB identity and read its optional tuning EEPROM.
    ///
    /// This pre-audio operation temporarily owns only the CM119 HID handle and
    /// closes it before returning. Invalid or unreadable EEPROM data is treated
    /// as absent, preserving the established best-effort startup behavior.
    ///
    /// # Errors
    ///
    /// Returns a device-selection, identity-binding, or CM119-open failure.
    pub fn preflight(
        plan: &HardwarePlan,
        eeprom_enabled: bool,
        audio: AudioProvider,
        gpio: GpioAdapter,
    ) -> Result<HardwarePreflight, HardwareStationError> {
        let selected = select_audio(plan, audio)?;
        let selected_plan = plan.select(&selected, 1)?;
        let startup_eeprom = read_startup_eeprom(&selected_plan, eeprom_enabled, gpio)?;
        Ok(HardwarePreflight::new(selected, startup_eeprom))
    }

    /// Preflight a replacement while preserving prepare-before-stop reloads.
    ///
    /// When the replacement resolves to the live CM119, EEPROM is read through
    /// its existing serialized service owner instead of attempting a second
    /// exclusive HID open. A distinct physical device uses normal preflight.
    ///
    /// # Errors
    ///
    /// Returns a selection, identity, live-service, or EEPROM adapter failure.
    pub fn preflight_replacement(
        &self,
        plan: &HardwarePlan,
        eeprom_enabled: bool,
        audio: AudioProvider,
        gpio: GpioAdapter,
    ) -> Result<HardwarePreflight, HardwareStationError> {
        let selected = select_audio(plan, audio)?;
        let selected_plan = plan.select(&selected, 1)?;
        self.maintenance.preflight_selected_replacement(
            selected,
            &selected_plan,
            eeprom_enabled,
            gpio,
        )
    }

    /// Prepare a station from a previously completed canonical-device preflight.
    ///
    /// This is the startup path for callers which apply EEPROM tuning before
    /// constructing immutable [`StationMedia`]. No device is started here.
    ///
    /// # Errors
    ///
    /// Returns an identity, mixer, or stream preparation failure. Partially
    /// opened resources are released by RAII.
    pub fn open_preflighted(
        media: StationMedia,
        audio: AudioProvider,
        gpio: GpioAdapter,
        maximum_frame_count: u32,
        preflight: HardwarePreflight,
    ) -> Result<Self, HardwareStationError> {
        let plan = media.plan.hardware().clone();
        let hardware = media.plan.configuration().station.hardware.clone();
        let local_repeat_level = hardware_local_repeat_level(
            media.plan.transport(),
            media.plan.configuration().station.duplex.local_repeat_level,
        );
        let initial_remote_radio = configured_remote_radio(media.plan.configuration());
        let selected = preflight.selected;
        let selected_plan = plan.select(&selected, maximum_frame_count)?;
        let (mixers, sidetone) = if selected.interface_path.is_some() {
            let (mixers, sidetone) = HardwareMixers::open(
                audio,
                &selected,
                &hardware,
                preflight.startup_tuning,
                local_repeat_level,
            )?;
            (Some(mixers), sidetone)
        } else {
            (None, None)
        };
        let (runtime, control) = StationRuntime::open(media, &selected_plan, audio)?;
        let service = HardwareService::new(
            gpio,
            &plan,
            selected_plan,
            runtime.hardware_state(),
            HardwareServiceSetup {
                eeprom_enabled: hardware.eeprom_enabled,
                sidetone,
                initial_remote_radio,
            },
        );
        let maintenance = HardwareMaintenance {
            service,
            mixers: RefCell::new(mixers),
            native_mixers: None,
            hardware: runtime.hardware_state(),
            selected: selected.clone(),
            update_mixers: None,
        };
        Ok(Self {
            runtime,
            control,
            maintenance,
            remote_dsp: None,
        })
    }

    /// Open the channel media with the exact physical selection and native mixer policy.
    ///
    /// # Errors
    /// Returns the underlying device or maintenance failure before stream startup.
    pub fn open_prepared_physical(
        media: StationMedia,
        audio: AudioProvider,
        gpio: GpioAdapter,
        preflight: HardwarePreflight,
        selected: SelectedHardwarePlan,
        gains: [Option<f64>; 3],
    ) -> Result<Self, HardwareStationError> {
        let plan = media.plan.hardware().clone();
        let (runtime, control) = StationRuntime::open(media, &selected, audio)?;
        let maintenance = HardwareMaintenance::native(
            &plan,
            preflight,
            selected,
            runtime.hardware_state(),
            audio,
            gpio,
            gains,
        )?;
        Ok(Self {
            runtime,
            control,
            maintenance,
            remote_dsp: None,
        })
    }

    /// Bind the prepared remote composition before either audio callback starts.
    /// Keep the DSP pump on this original serialized station owner.
    pub fn bind_remote(
        &mut self,
        setup: RemoteSetup,
        control: usbradioplus_station::RemoteDspControl,
    ) -> Result<(), HardwareStationError> {
        self.maintenance.service.bind_remote(setup)?;
        self.remote_dsp = Some(control);
        Ok(())
    }

    pub(crate) fn service_remote(
        &mut self,
        factory: &NativeProcessingFactory,
        provider: RadioProvider,
    ) {
        if let Some(control) = &mut self.remote_dsp {
            control.pump(&mut self.runtime, &mut self.control, factory, provider);
        }
    }

    /// Start hardware servicing and then the prepared audio callbacks.
    ///
    /// Repeated calls are harmless.
    ///
    /// # Errors
    ///
    /// Returns a GPIO open/service failure or a PortAudio start failure.
    pub fn start(&mut self) -> Result<(), HardwareStationError> {
        self.maintenance.start_station(&mut self.runtime)
    }

    /// Stop audio, fail-safe unkey hardware, and join the service thread.
    ///
    /// Repeated calls are harmless.
    ///
    /// # Errors
    ///
    /// Returns an audio stop failure or an unexpected service-thread panic.
    pub fn stop(&mut self) -> Result<(), HardwareStationError> {
        let audio = self.runtime.stop().map_err(HardwareStationError::Audio);
        let hardware = self.maintenance.service.stop();
        audio.and(hardware)
    }

    /// Stop callbacks, then poll safe physical retirement without waiting for CAT.
    pub fn poll_stop(&mut self) -> Result<bool, HardwareStationError> {
        self.runtime.stop().map_err(HardwareStationError::Audio)?;
        self.maintenance.poll_stop()
    }

    /// Quiesce audio and hardware, then release the audio device for reload.
    ///
    /// The service is joined and GPIO fail-safe unkeyed before stream destruction.
    /// Media and callback contexts remain owned here for transaction rollback.
    ///
    /// # Errors
    ///
    /// Returns a stop failure without releasing a possibly active stream.
    pub fn suspend(&mut self) -> Result<(), HardwareStationError> {
        self.stop()?;
        self.runtime.suspend().map_err(HardwareStationError::Audio)
    }

    /// Reacquire a suspended audio device without starting callbacks or GPIO.
    ///
    /// # Errors
    ///
    /// Returns an audio open failure, leaving the station suspended and RF-safe.
    pub fn reopen(&mut self) -> Result<(), HardwareStationError> {
        self.runtime.reopen().map_err(HardwareStationError::Audio)
    }

    /// Borrow serialized controller and radio-observer ownership.
    pub fn control(&mut self) -> &mut StationControlHost {
        &mut self.control
    }

    /// Borrow the active immutable station configuration for shared maintenance.
    #[must_use]
    pub fn configuration(&self) -> &ChannelConfiguration {
        self.control.plan().configuration()
    }

    /// Borrow the shared physical maintenance owner on the serialized control path.
    pub fn maintenance_mut(&mut self) -> &mut HardwareMaintenance {
        &mut self.maintenance
    }

    /// Borrow the existing hardware owner for control-only site queues/snapshots.
    /// This shared reference cannot stop, reopen or duplicate the device owner.
    pub fn site_service(&self) -> &HardwareService {
        &self.maintenance.service
    }

    /// Whether the existing stream and control-service owners can adopt this plan.
    #[must_use]
    pub fn supports_live_update(&self, plan: &StationPlan) -> bool {
        let current = self.control.plan();
        current.transport() == plan.transport()
            && current.remote_configuration() == plan.remote_configuration()
            && current.hardware() == plan.hardware()
            && current.configuration().station.hardware.eeprom_enabled
                == plan.configuration().station.hardware.eeprom_enabled
            && hardware_local_repeat_level(
                current.transport(),
                current.configuration().station.duplex.local_repeat_level,
            ) == hardware_local_repeat_level(
                plan.transport(),
                plan.configuration().station.duplex.local_repeat_level,
            )
            && configured_remote_radio(current.configuration())
                == configured_remote_radio(plan.configuration())
    }

    /// Retain EEPROM-derived values unless the operator explicitly changes their file setting.
    pub fn preserve_startup_tuning(
        &self,
        previous: &ChannelConfiguration,
        candidate: &mut ChannelConfiguration,
    ) {
        HardwareMaintenance::preserve_startup_tuning(
            previous,
            self.control.plan().configuration(),
            candidate,
        );
    }

    /// Capture safe graph ownership for construction outside the control-delivery task.
    ///
    /// # Errors
    ///
    /// Rejects an overlapping update or incompatible provider state.
    pub fn update_snapshot(
        &self,
        factory: &NativeProcessingFactory,
        provider: RadioProvider,
    ) -> Result<StationUpdatePreparation, StationUpdateError> {
        self.runtime
            .snapshot_update(&self.control, factory, provider)
    }

    /// Publish a prepared update without stopping audio or the GPIO service.
    ///
    /// Only explicitly changed mixer settings are written; unrelated unsaved
    /// calibration remains live. The original levels are retained for rollback.
    ///
    /// # Errors
    ///
    /// Returns the runtime publication or hardware mixer failure.
    pub fn begin_update(
        &mut self,
        update: StationUpdate,
        explicitly_changed_mixers: [bool; 3],
    ) -> Result<(), HardwareStationError> {
        let old = self.control.plan().configuration().clone();
        let next = update.plan().configuration().clone();
        self.runtime.begin_update(&self.control, update)?;
        self.maintenance
            .begin_mixer_update(&old, &next, explicitly_changed_mixers)
    }

    /// Accept the candidate after both audio owners have adopted it.
    ///
    /// # Errors
    ///
    /// `Pending` means callbacks have not yet reached their update boundaries.
    pub fn accept_update(&mut self) -> Result<(), StationUpdateError> {
        self.runtime.accept_update(&mut self.control)
    }

    /// Commit or roll back a live update; pending rollback can be retried.
    ///
    /// # Errors
    ///
    /// Returns pending callback adoption, a radio failure, or a mixer failure.
    pub fn finish_update(&mut self, commit: bool) -> Result<(), HardwareStationError> {
        self.runtime.finish_update(&mut self.control, commit)?;
        self.maintenance.finish_mixer_update(commit)
    }

    /// Retain the committed native gain intentions for future physical maintenance and restart.
    pub fn adopt_native_gain_intents(&mut self, gains: [Option<f64>; 3]) {
        self.maintenance
            .adopt_native_gain_intents(gains, self.control.plan().configuration());
    }

    /// Clone the lock-free state shared with the native callbacks.
    #[must_use]
    pub fn hardware_state(&self) -> SharedHardwareState {
        self.runtime.hardware_state()
    }

    /// Read the last applied value on the established zero-through-999 scale.
    ///
    /// # Errors
    ///
    /// Retains a result type shared with mixer mutation for a uniform tuner API.
    pub fn mixer_level(&self, mixer: HardwareMixer) -> Result<u32, HardwareStationError> {
        self.maintenance.mixer_level(mixer)
    }

    /// Set one hardware mixer on its normalized zero-through-999 scale.
    ///
    /// All paths representing the selected logical mixer are changed together.
    ///
    /// # Errors
    ///
    /// Returns an audio-adapter error when the value or mixer operation is invalid.
    pub fn set_mixer_level(
        &mut self,
        mixer: HardwareMixer,
        level: u32,
    ) -> Result<(), HardwareStationError> {
        self.maintenance.set_mixer_level(mixer, level)
    }

    /// Read the latest complete native receive measurement without locking.
    #[must_use]
    pub fn receive_observation(&self) -> ReceiveObservation {
        self.maintenance.receive_observation()
    }

    /// Publish controller PTT and audio-admission intent atomically.
    ///
    /// DAC admission remains independent of PTT so an unkeyed callback can
    /// finish transmitter signaling and release the hardware.
    pub fn set_transmit_request(
        &self,
        transmit: bool,
        render_admitted: bool,
        forced_ctcss: Option<CtcssTone>,
    ) {
        self.maintenance
            .set_transmit_request(transmit, render_admitted, forced_ctcss)
    }

    /// Enable or disable the calibrated transmitter test tone.
    pub fn set_calibrated_test_tone(&self, enabled: bool) {
        self.maintenance.set_calibrated_test_tone(enabled)
    }

    /// Temporarily inhibit or restore configured transmit CTCSS generation.
    pub fn set_ctcss_inhibited(&self, inhibited: bool) {
        self.maintenance.set_ctcss_inhibited(inhibited)
    }

    /// Temporarily bypass or restore receive subaudible qualification.
    pub fn set_subaudible_override(&self, enabled: bool) {
        self.maintenance.set_subaudible_override(enabled)
    }

    /// Apply one translated controller request through its single hardware boundary.
    ///
    /// Controller state and lock-free native callback controls are updated
    /// before any bounded GPIO or parallel-port work is queued.
    ///
    /// # Errors
    ///
    /// Returns an error when a requested GPIO or parallel operation is not
    /// configured, the hardware service is stopped, or its bounded queue is full.
    pub fn apply_control(
        &mut self,
        message: ControlMessage,
    ) -> Result<ControlAction, HardwareStationError> {
        let action = self.control.controller().apply_control(message);
        match action {
            ControlAction::SetTransmit {
                keyed,
                forced_ctcss,
            } => {
                // A live DAC callback remains admitted while the radio core
                // finishes its tone-off sequence and releases logical PTT.
                self.set_transmit_request(keyed, true, forced_ctcss);
            }
            ControlAction::SelectChannel(channel) => self.select_channel(channel)?,
            ControlAction::SetReceiveCtcss(enabled) => self.set_subaudible_override(!enabled),
            ControlAction::SetTransmitCtcss(enabled) => {
                self.set_ctcss_inhibited(!enabled);
            }
            ControlAction::SetGpio(pin, request) => self.set_gpio(pin, request)?,
            ControlAction::SetParallel(pin, request) => self.set_parallel(pin, request)?,
            ControlAction::ConfigureRemoteRadio(settings) => {
                self.configure_remote_radio(settings)?;
            }
        }
        Ok(action)
    }

    /// Queue one persistent or timed CM119 GPIO request.
    ///
    /// # Errors
    ///
    /// Returns an error if the pin is not a configured ordinary output, the
    /// pulse duration overflows, or the bounded service queue cannot accept it.
    pub fn set_gpio(
        &self,
        pin: GpioPin,
        request: OutputRequest,
    ) -> Result<(), HardwareStationError> {
        self.maintenance.set_gpio(pin, request)
    }

    /// Queue one persistent or timed parallel-port output request.
    ///
    /// # Errors
    ///
    /// Returns an error if the pin is unavailable or reserved for PTT, the
    /// pulse duration overflows, or the bounded service queue cannot accept it.
    pub fn set_parallel(
        &self,
        pin: ParallelPin,
        request: OutputRequest,
    ) -> Result<(), HardwareStationError> {
        self.maintenance.set_parallel(pin, request)
    }

    /// Submit a typed parallel request through this host's existing physical owner.
    ///
    /// # Errors
    ///
    /// Returns the existing unavailable-output, stopped-service, or full-queue error.
    pub fn remote_radio_request(
        &self,
        request: ParallelRadioRequest,
    ) -> Result<(), HardwareStationError> {
        self.maintenance.remote_radio_request(request)
    }

    /// Queue one established active-low parallel channel selection.
    ///
    /// # Errors
    ///
    /// Returns an error when no parallel transport is configured or the
    /// bounded service queue cannot accept the request.
    pub fn select_channel(&self, channel: u8) -> Result<(), HardwareStationError> {
        self.maintenance.select_channel(channel)
    }

    /// Queue one complete parallel-port remote-radio request.
    ///
    /// The service owner reapplies this request whenever logical PTT changes.
    ///
    /// # Errors
    ///
    /// Returns an error when no parallel transport is configured or the
    /// bounded service queue cannot accept the request.
    pub fn configure_remote_radio(
        &self,
        settings: RemoteRadio,
    ) -> Result<(), HardwareStationError> {
        self.maintenance.configure_remote_radio(settings)
    }

    /// Read tuning EEPROM through the serialized hardware service owner.
    ///
    /// # Errors
    ///
    /// Returns an error when EEPROM is disabled, hardware is stopped, the
    /// request times out, or the GPIO adapter rejects the transfer.
    pub fn read_eeprom(&self) -> Result<EepromImage, HardwareStationError> {
        self.maintenance.read_eeprom()
    }

    /// Write tuning EEPROM through the serialized hardware service owner.
    ///
    /// The adapter returns any checksum or metadata changes in `image`.
    ///
    /// # Errors
    ///
    /// Returns an error when EEPROM is disabled, hardware is stopped, the
    /// request times out, or the GPIO adapter rejects the transfer.
    pub fn write_eeprom(&self, image: &mut EepromImage) -> Result<(), HardwareStationError> {
        self.maintenance.write_eeprom(image)
    }

    /// Encode and persist current live radio tuning through the hardware owner.
    ///
    /// The tuner need not know EEPROM offsets or checksum policy. Mixer values
    /// are read live; CTCSS and squelch values come from the active immutable
    /// station generation.
    ///
    /// # Errors
    ///
    /// Returns a mixer, service-state, timeout, or EEPROM adapter failure.
    pub fn save_current_tuning_to_eeprom(&self) -> Result<EepromTuning, HardwareStationError> {
        self.maintenance
            .save_current_tuning_to_eeprom(self.control.plan().configuration())
    }

    /// Take the next ordinary CM119 or parallel input edge without waiting.
    #[must_use]
    pub fn take_input_event(&self) -> Option<HardwareInputEvent> {
        self.maintenance.take_input_event()
    }

    /// Capture persistent GPIO, parallel-channel, and remote-radio state.
    ///
    /// # Errors
    ///
    /// Returns an error when the service is stopped, busy, or unavailable.
    pub fn transient_state(&self) -> Result<HardwareTransientState, HardwareStationError> {
        self.maintenance.transient_state()
    }

    /// Stage persistent state for the next hardware-service start.
    ///
    /// Reload calls this on a stopped generation before [`Self::start`]. It
    /// only replaces pending state; it never queues work to a running service.
    pub fn stage_transient_state(&mut self, state: HardwareTransientState) {
        self.maintenance.stage_transient_state(state)
    }

    /// Apply persistent state captured from the station being replaced.
    ///
    /// This may be called before [`Self::start`], avoiding an initial-output
    /// glitch during a prepared hot reload. Timed pulses intentionally restart
    /// inactive.
    ///
    /// # Errors
    ///
    /// Returns an error when a running service cannot accept the request.
    pub fn restore_transient_state(
        &mut self,
        state: HardwareTransientState,
    ) -> Result<(), HardwareStationError> {
        self.maintenance.restore_transient_state(state)
    }

    /// Read runtime, stream-timing, and hardware-service diagnostics.
    ///
    /// # Errors
    ///
    /// Returns an audio adapter failure if its statistics cannot be read.
    pub fn diagnostics(&self) -> Result<HardwareStationDiagnostics, HardwareStationError> {
        self.maintenance.diagnostics(&self.runtime)
    }
}

impl Drop for HardwareStation {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// Single physical maintenance owner shared by ASL3 and native compositions.
/// Mixer conversion, EEPROM coding and bounded GPIO commands have one implementation.
/// Audio callbacks only read its shared atomic request and measurement snapshots.
pub struct HardwareMaintenance {
    service: HardwareService,
    mixers: RefCell<Option<HardwareMixers>>,
    native_mixers: Option<NativeMixerSetup>,
    hardware: SharedHardwareState,
    selected: SelectedDevice,
    update_mixers: Option<[u32; 3]>,
}

struct NativeMixerSetup {
    audio: AudioProvider,
    gains: [Option<f64>; 3],
    tuning: Cell<Option<EepromTuning>>,
}

impl HardwareMaintenance {
    /// Preserve current EEPROM-derived tuning only where the candidate file has
    /// not explicitly changed its previous setting. Both compositions share this
    /// precedence rule before preparing immutable update state.
    pub fn preserve_startup_tuning(
        previous: &ChannelConfiguration,
        active: &ChannelConfiguration,
        candidate: &mut ChannelConfiguration,
    ) {
        let current = &active.station;
        let previous = &previous.station;
        let candidate = &mut candidate.station;
        for (old, active, next) in [
            (
                previous.hardware.input_gain_db,
                current.hardware.input_gain_db,
                &mut candidate.hardware.input_gain_db,
            ),
            (
                previous.hardware.output_a_gain_db,
                current.hardware.output_a_gain_db,
                &mut candidate.hardware.output_a_gain_db,
            ),
            (
                previous.hardware.output_b_gain_db,
                current.hardware.output_b_gain_db,
                &mut candidate.hardware.output_b_gain_db,
            ),
        ] {
            if *next == old {
                *next = active;
            }
        }
        if candidate.receive.squelch_level == previous.receive.squelch_level {
            candidate.receive.squelch_level = current.receive.squelch_level;
        }
        if candidate.ctcss.transmit_peak_dbfs == previous.ctcss.transmit_peak_dbfs {
            candidate.ctcss.transmit_peak_dbfs = current.ctcss.transmit_peak_dbfs;
        }
    }

    /// Retain committed native gain intentions for the next stopped/start cycle.
    /// EEPROM-enabled generations retain the effective shared tuning values.
    pub fn adopt_native_gain_intents(
        &mut self,
        gains: [Option<f64>; 3],
        configuration: &ChannelConfiguration,
    ) {
        if let Some(setup) = &mut self.native_mixers {
            let hardware = &configuration.station.hardware;
            setup.gains = if hardware.eeprom_enabled {
                [
                    Some(hardware.input_gain_db),
                    Some(hardware.output_a_gain_db),
                    Some(hardware.output_b_gain_db),
                ]
            } else {
                gains
            };
            setup.tuning.set(None);
        }
    }

    /// Bind native maintenance to the already selected physical device and its
    /// callback state. EEPROM-derived mixer values override configured gains;
    /// omitted gains preserve existing hardware levels. This never opens HID,
    /// changes mixer switches, restores hardware repeat or configures sidetone.
    pub fn native(
        plan: &HardwarePlan,
        preflight: HardwarePreflight,
        selected: SelectedHardwarePlan,
        state: SharedHardwareState,
        audio: AudioProvider,
        gpio: GpioAdapter,
        gains: [Option<f64>; 3],
    ) -> Result<Self, HardwareStationError> {
        if selected.stream.input_device_index != preflight.selected.input_device_index
            || selected.stream.output_device_index != preflight.selected.output_device_index
            || preflight
                .selected
                .interface_path
                .as_deref()
                .and_then(|path| path.split(':').next())
                != selected
                    .cm119
                    .as_ref()
                    .map(|cm119| cm119.usb_port_path.as_str())
        {
            return Err(HardwarePlanError::UsbIdentityMismatch.into());
        }
        if gains
            .iter()
            .flatten()
            .any(|gain| !(-30.0..=30.0).contains(gain))
        {
            return Err(AudioError::InvalidArgument.into());
        }
        let mut service = HardwareService::native(plan, selected, state.clone(), gpio);
        service.eeprom_enabled = preflight.eeprom_enabled;
        Ok(Self {
            service,
            mixers: RefCell::new(None),
            native_mixers: preflight
                .selected
                .interface_path
                .is_some()
                .then(|| NativeMixerSetup {
                    audio,
                    gains,
                    tuning: Cell::new(preflight.startup_tuning),
                }),
            hardware: state,
            selected: preflight.selected,
            update_mixers: None,
        })
    }

    /// Read replacement EEPROM through the current bounded owner for the same
    /// selected interface. A distinct device uses the ordinary startup preflight.
    pub fn preflight_replacement(
        &self,
        plan: &HardwarePlan,
        eeprom_enabled: bool,
        audio: AudioProvider,
        gpio: GpioAdapter,
        maximum_frame_count: u32,
    ) -> Result<(HardwarePreflight, SelectedHardwarePlan), HardwareStationError> {
        let (selected, selected_plan) =
            select_native_hardware(plan, audio, gpio, maximum_frame_count)?;
        let preflight =
            self.preflight_selected_replacement(selected, &selected_plan, eeprom_enabled, gpio)?;
        Ok((preflight, selected_plan))
    }

    fn preflight_selected_replacement(
        &self,
        selected: SelectedDevice,
        selected_plan: &SelectedHardwarePlan,
        eeprom_enabled: bool,
        gpio: GpioAdapter,
    ) -> Result<HardwarePreflight, HardwareStationError> {
        let image =
            if selected.interface_path == self.selected.interface_path && self.service.running() {
                if eeprom_enabled {
                    self.service.read_eeprom_for_preflight()?
                } else {
                    None
                }
            } else {
                read_startup_eeprom(selected_plan, eeprom_enabled, gpio)?
            };
        let mut preflight = HardwarePreflight::new(selected, image);
        preflight.eeprom_enabled = eeprom_enabled;
        Ok(preflight)
    }

    /// Apply changed configuration gains while retaining unsaved calibration on
    /// unchanged paths. Call after the runtime has admitted its prepared update.
    /// The original levels remain owned here until commit or completed rollback.
    pub fn begin_mixer_update(
        &mut self,
        previous: &ChannelConfiguration,
        next: &ChannelConfiguration,
        explicitly_changed_mixers: [bool; 3],
    ) -> Result<(), HardwareStationError> {
        if self.update_mixers.is_some() {
            return Err(StationUpdateError::Busy.into());
        }
        let old = &previous.station.hardware;
        let next = &next.station.hardware;
        let gains = [
            (old.input_gain_db, next.input_gain_db),
            (old.output_a_gain_db, next.output_a_gain_db),
            (old.output_b_gain_db, next.output_b_gain_db),
        ];
        if gains
            .iter()
            .zip(explicitly_changed_mixers)
            .all(|(&(old, next), changed)| !changed && old == next)
        {
            // A DSP-only edit on an exact ALSA endpoint has no CM119 mixer to discover.
            return Ok(());
        }
        let levels = self.mixers()?.levels;
        self.update_mixers = Some(levels);
        for ((mixer, (old, next)), changed) in [
            HardwareMixer::Receive,
            HardwareMixer::TransmitA,
            HardwareMixer::TransmitB,
        ]
        .into_iter()
        .zip(gains)
        .zip(explicitly_changed_mixers)
        {
            if changed || old != next {
                self.set_mixer_level(mixer, mixer_level(next))?;
            }
        }
        Ok(())
    }

    /// Commit mixer levels or restore the retained originals after both radio
    /// callbacks acknowledge rollback. Failed restores remain retryable.
    pub fn finish_mixer_update(&mut self, commit: bool) -> Result<(), HardwareStationError> {
        if let Some(levels) = self.update_mixers {
            if !commit {
                for (mixer, level) in [
                    HardwareMixer::Receive,
                    HardwareMixer::TransmitA,
                    HardwareMixer::TransmitB,
                ]
                .into_iter()
                .zip(levels)
                {
                    self.set_mixer_level(mixer, level)?;
                }
            }
            self.update_mixers = None;
        }
        Ok(())
    }

    /// Clone the callback-safe physical request and observation surface.
    #[must_use]
    pub fn hardware_state(&self) -> SharedHardwareState {
        self.hardware.clone()
    }

    /// Borrow the existing serialized GPIO owner without opening another device.
    #[must_use]
    pub fn service(&self) -> &HardwareService {
        &self.service
    }

    /// Install pre-admitted remote providers before starting this stopped owner.
    pub fn bind_remote(&mut self, setup: RemoteSetup) -> Result<(), HardwareStationError> {
        self.service.bind_remote(setup)
    }

    /// Apply native startup gains before acquiring GPIO and starting callbacks.
    /// Omitted controls skip discovery entirely; a failure remains retryable.
    pub fn start(&mut self) -> Result<(), HardwareStationError> {
        if self.service.running() {
            return Ok(());
        }
        if let Some(setup) = &self.native_mixers {
            HardwareMixers::apply_native_gains(
                setup.audio,
                self.selected
                    .interface_path
                    .as_deref()
                    .ok_or(AudioError::Unsupported)?,
                setup.gains,
                setup.tuning.get(),
            )?;
            self.mixers.borrow_mut().take();
        }
        self.service.start()
    }

    /// Start the physical service before audio, preserving live gains across a failed stop.
    ///
    /// # Errors
    ///
    /// Returns a hardware or audio error while keeping the station available for recovery.
    pub fn start_station(
        &mut self,
        runtime: &mut StationRuntime,
    ) -> Result<(), HardwareStationError> {
        if runtime.running() && !runtime.started() {
            // A partial start can leave callbacks active. Confirm stop before writing any gains.
            runtime.stop()?;
        }
        if runtime.started() {
            self.start_preserving_gains()?;
        } else {
            self.start()?;
        }
        if let Err(error) = runtime.start() {
            let _ = self.stop();
            return Err(error.into());
        }
        Ok(())
    }

    /// Reacquire GPIO after an audio-stop failure without writing gains beneath
    /// callbacks which remain started. Ordinary first/start-after-stop uses start.
    pub fn start_preserving_gains(&mut self) -> Result<(), HardwareStationError> {
        self.service.start()
    }

    fn mixers(&self) -> Result<RefMut<'_, HardwareMixers>, HardwareStationError> {
        let mut mixers = self.mixers.borrow_mut();
        if mixers.is_none() {
            let setup = self.native_mixers.as_ref().ok_or(AudioError::Unsupported)?;
            *mixers = Some(HardwareMixers::native(setup.audio, &self.selected)?);
        }
        Ok(RefMut::map(mixers, |mixers| {
            mixers.as_mut().expect("initialized mixer owner")
        }))
    }

    /// Clear session intent and synchronously stop the fail-safe hardware owner.
    pub fn stop(&mut self) -> Result<(), HardwareStationError> {
        self.clear_manual_requests();
        self.service.stop()
    }

    /// Retain this owner while a physical operation finishes and safe outputs
    /// are confirmed. This never waits for the service thread to exit.
    pub fn poll_stop(&mut self) -> Result<bool, HardwareStationError> {
        self.clear_manual_requests();
        self.service.poll_stop()
    }

    /// Release temporary tuner intent while direct controller callbacks retain
    /// their independent key and CTCSS results.
    pub fn clear_manual_requests(&self) {
        self.hardware
            .publish_requests(usbradioplus_station::ControllerRequests::default());
    }

    /// Read the last applied value on the established zero-through-999 scale.
    ///
    /// # Errors
    ///
    /// Retains a result type shared with mixer mutation for a uniform tuner API.
    pub fn mixer_level(&self, mixer: HardwareMixer) -> Result<u32, HardwareStationError> {
        Ok(self.mixers()?.level(mixer))
    }

    /// Read receive, transmitter-A and transmitter-B levels from one retained mixer snapshot.
    ///
    /// # Errors
    ///
    /// Returns an audio-adapter error if lazy mixer discovery or initialization fails.
    pub fn mixer_levels(&self) -> Result<[u32; 3], HardwareStationError> {
        Ok(self.mixers()?.levels)
    }

    /// Set one hardware mixer on its normalized zero-through-999 scale.
    ///
    /// All paths representing the selected logical mixer are changed together.
    ///
    /// # Errors
    ///
    /// Returns an audio-adapter error when the value or mixer operation is invalid.
    pub fn set_mixer_level(
        &mut self,
        mixer: HardwareMixer,
        level: u32,
    ) -> Result<(), HardwareStationError> {
        self.mixers()?.set_level(mixer, level)?;
        Ok(())
    }

    /// Read the latest complete native receive measurement without locking.
    #[must_use]
    pub fn receive_observation(&self) -> ReceiveObservation {
        self.hardware_state().receive_observation()
    }

    /// Publish controller PTT and audio-admission intent atomically.
    ///
    /// DAC admission remains independent of PTT so an unkeyed callback can
    /// finish transmitter signaling and release the hardware.
    pub fn set_transmit_request(
        &self,
        transmit: bool,
        render_admitted: bool,
        forced_ctcss: Option<CtcssTone>,
    ) {
        self.update_requests(|requests| {
            requests.transmit = transmit;
            requests.render_admitted = render_admitted;
            requests.forced_ctcss = forced_ctcss;
        });
    }

    /// Enable or disable the calibrated transmitter test tone.
    pub fn set_calibrated_test_tone(&self, enabled: bool) {
        self.update_requests(|requests| requests.calibrated_test_tone = enabled);
    }

    /// Temporarily inhibit or restore configured transmit CTCSS generation.
    pub fn set_ctcss_inhibited(&self, inhibited: bool) {
        self.update_requests(|requests| requests.ctcss_inhibit = inhibited);
    }

    /// Temporarily bypass or restore receive subaudible qualification.
    pub fn set_subaudible_override(&self, enabled: bool) {
        self.update_requests(|requests| requests.subaudible_override = enabled);
    }

    fn update_requests(&self, update: impl FnOnce(&mut usbradioplus_station::ControllerRequests)) {
        let state = self.hardware_state();
        let mut requests = state.requests();
        update(&mut requests);
        state.publish_requests(requests);
    }

    /// Queue one persistent or timed CM119 GPIO request.
    ///
    /// # Errors
    ///
    /// Returns an error if the pin is not a configured ordinary output, the
    /// pulse duration overflows, or the bounded service queue cannot accept it.
    pub fn set_gpio(
        &self,
        pin: GpioPin,
        request: OutputRequest,
    ) -> Result<(), HardwareStationError> {
        let bit = 1_u8 << (pin.get() - 1);
        self.service.queue(OutputCommand::Cm119(bit, request))
    }

    /// Queue one persistent or timed parallel-port output request.
    ///
    /// # Errors
    ///
    /// Returns an error if the pin is unavailable or reserved for PTT, the
    /// pulse duration overflows, or the bounded service queue cannot accept it.
    pub fn set_parallel(
        &self,
        pin: ParallelPin,
        request: OutputRequest,
    ) -> Result<(), HardwareStationError> {
        let bit = 1_u8 << (pin.get() - 2);
        self.service.queue(OutputCommand::Parallel(bit, request))
    }

    /// Submit a source-neutral parallel request through this existing physical owner.
    ///
    /// # Errors
    ///
    /// Returns the existing unavailable-output, stopped-service, or full-queue error.
    pub fn remote_radio_request(
        &self,
        request: ParallelRadioRequest,
    ) -> Result<(), HardwareStationError> {
        if let Some(queue) = &self.service.remote_queue {
            queue.submit_parallel(request).map_err(|error| {
                if error == RemoteRequestError::Stopped {
                    HardwareStationError::NotRunning
                } else {
                    HardwareStationError::ControlQueueFull
                }
            })?;
            // An accepting queue is published only with its serialized live owner.
            self.service
                .worker
                .as_ref()
                .expect("accepting remote queue retains its worker")
                .thread()
                .unpark();
            return Ok(());
        }
        self.service.queue_service(match request {
            ParallelRadioRequest::SelectChannel(channel) => ServiceCommand::SelectChannel(channel),
            ParallelRadioRequest::Configure(settings) => {
                ServiceCommand::ConfigureRemoteRadio(settings)
            }
        })
    }

    /// Queue one established active-low parallel channel selection.
    ///
    /// # Errors
    ///
    /// Returns an error when no parallel transport is configured or the
    /// bounded service queue cannot accept the request.
    pub fn select_channel(&self, channel: u8) -> Result<(), HardwareStationError> {
        self.remote_radio_request(ParallelRadioRequest::SelectChannel(channel))
    }

    /// Queue one complete parallel-port remote-radio request.
    ///
    /// The service owner reapplies this request whenever logical PTT changes.
    ///
    /// # Errors
    ///
    /// Returns an error when no parallel transport is configured or the
    /// bounded service queue cannot accept the request.
    pub fn configure_remote_radio(
        &self,
        settings: RemoteRadio,
    ) -> Result<(), HardwareStationError> {
        self.remote_radio_request(ParallelRadioRequest::Configure(settings))
    }

    /// Read tuning EEPROM through the serialized hardware service owner.
    ///
    /// # Errors
    ///
    /// Returns an error when EEPROM is disabled, hardware is stopped, the
    /// request times out, or the GPIO adapter rejects the transfer.
    pub fn read_eeprom(&self) -> Result<EepromImage, HardwareStationError> {
        self.service.read_eeprom()
    }

    /// Write tuning EEPROM through the serialized hardware service owner.
    ///
    /// The adapter returns any checksum or metadata changes in `image`.
    ///
    /// # Errors
    ///
    /// Returns an error when EEPROM is disabled, hardware is stopped, the
    /// request times out, or the GPIO adapter rejects the transfer.
    pub fn write_eeprom(&self, image: &mut EepromImage) -> Result<(), HardwareStationError> {
        self.service.write_eeprom(image)?;
        if let Some(setup) = &self.native_mixers {
            // Successful persistence becomes the next native startup image.
            // Invalid images preserve the existing file-gain fallback rule.
            setup.tuning.set(EepromTuning::decode(image));
        }
        Ok(())
    }

    /// Encode and persist current live radio tuning through the hardware owner.
    ///
    /// The tuner need not know EEPROM offsets or checksum policy. Mixer values
    /// are read live; CTCSS and squelch values come from the active immutable
    /// station generation supplied by the serialized composition owner.
    ///
    /// # Errors
    ///
    /// Returns a mixer, service-state, timeout, or EEPROM adapter failure.
    pub fn save_current_tuning_to_eeprom(
        &self,
        configuration: &ChannelConfiguration,
    ) -> Result<EepromTuning, HardwareStationError> {
        let station = &configuration.station;
        let tuning = EepromTuning {
            receive_mixer_level: self.mixer_level(HardwareMixer::Receive)? as u16,
            transmit_a_mixer_level: self.mixer_level(HardwareMixer::TransmitA)? as u16,
            transmit_b_mixer_level: self.mixer_level(HardwareMixer::TransmitB)? as u16,
            transmit_ctcss_level: ctcss_dbfs_to_level(station.ctcss.transmit_peak_dbfs),
            receive_squelch_level: station.receive.squelch_level,
        };
        let mut image = tuning.encode();
        self.write_eeprom(&mut image)?;
        Ok(tuning)
    }

    /// Take the next ordinary CM119 or parallel input edge without waiting.
    #[must_use]
    pub fn take_input_event(&self) -> Option<HardwareInputEvent> {
        self.service.take_input_event()
    }

    /// Capture persistent GPIO, parallel-channel, and remote-radio state.
    ///
    /// # Errors
    ///
    /// Returns an error when the service is stopped, busy, or unavailable.
    pub fn transient_state(&self) -> Result<HardwareTransientState, HardwareStationError> {
        self.service.transient_state()
    }

    /// Stage persistent state for the next hardware-service start.
    ///
    /// Reload calls this on a stopped generation before [`Self::start`]. It
    /// only replaces pending state; it never queues work to a running service.
    pub fn stage_transient_state(&mut self, state: HardwareTransientState) {
        self.service.pending_transient = Some(state);
    }

    /// Apply persistent state captured from the station being replaced.
    ///
    /// This may be called before [`Self::start`], avoiding an initial-output
    /// glitch during a prepared hot reload. Timed pulses intentionally restart
    /// inactive.
    ///
    /// # Errors
    ///
    /// Returns an error when a running service cannot accept the request.
    pub fn restore_transient_state(
        &mut self,
        state: HardwareTransientState,
    ) -> Result<(), HardwareStationError> {
        self.service.restore_transient_state(state)
    }

    /// Read runtime, stream-timing, and hardware-service diagnostics.
    ///
    /// # Errors
    ///
    /// Returns an audio adapter failure if its statistics cannot be read.
    pub fn diagnostics(
        &self,
        runtime: &StationRuntime,
    ) -> Result<HardwareStationDiagnostics, HardwareStationError> {
        Ok(HardwareStationDiagnostics {
            runtime: runtime.statistics()?,
            timing: runtime.timing()?,
            hardware: self.service.statistics(),
            receive: self.receive_observation(),
        })
    }
}

struct HardwareMixers {
    receive: Vec<Mixer>,
    transmit: Vec<Mixer>,
    levels: [u32; 3],
    _receive_compatibility: Vec<Mixer>,
}

impl HardwareMixers {
    fn native(provider: AudioProvider, selected: &SelectedDevice) -> Result<Self, AudioError> {
        let paths = provider.cm119_mixer_paths(
            selected
                .interface_path
                .as_deref()
                .ok_or(AudioError::Unsupported)?,
        )?;
        // AudioProvider already rejects an empty receive-path list.
        if paths.transmit.len() != 2 {
            return Err(AudioError::Unsupported);
        }
        let receive = open_paths(
            provider,
            selected
                .interface_path
                .as_deref()
                .ok_or(AudioError::Unsupported)?,
            &paths.receive,
        )?;
        let transmit = open_paths(
            provider,
            selected
                .interface_path
                .as_deref()
                .ok_or(AudioError::Unsupported)?,
            &paths.transmit,
        )?;
        Ok(Self {
            levels: [
                receive[0].normalized()?,
                transmit[0].normalized()?,
                transmit[1].normalized()?,
            ],
            receive,
            transmit,
            _receive_compatibility: Vec::new(),
        })
    }

    fn apply_native_gains(
        provider: AudioProvider,
        interface: &str,
        gains: [Option<f64>; 3],
        tuning: Option<EepromTuning>,
    ) -> Result<(), AudioError> {
        if gains
            .iter()
            .flatten()
            .any(|gain| !(-30.0..=30.0).contains(gain))
        {
            return Err(AudioError::InvalidArgument);
        }
        let levels = tuning.map_or_else(
            || gains.map(|gain| gain.map(mixer_level)),
            |tuning| {
                [
                    Some(u32::from(tuning.receive_mixer_level)),
                    Some(u32::from(tuning.transmit_a_mixer_level)),
                    Some(u32::from(tuning.transmit_b_mixer_level)),
                ]
            },
        );
        if levels.iter().all(Option::is_none) {
            return Ok(());
        }
        let paths = provider.cm119_mixer_paths(interface)?;
        for (index, level) in levels.into_iter().enumerate() {
            if let Some(level) = level {
                let selected = if index == 0 {
                    paths.receive.as_slice()
                } else {
                    paths
                        .transmit
                        .get(index - 1..index)
                        .ok_or(AudioError::Unsupported)?
                };
                apply_gain(&mut open_paths(provider, interface, selected)?, level)?;
            }
        }
        Ok(())
    }

    fn open(
        provider: AudioProvider,
        selected: &SelectedDevice,
        config: &usbradioplus_core::HardwareConfig,
        startup_tuning: Option<EepromTuning>,
        local_repeat_level: u32,
    ) -> Result<(Self, Option<HardwareSidetone>), AudioError> {
        let paths = provider.cm119_mixer_paths(
            selected
                .interface_path
                .as_deref()
                .ok_or(AudioError::Unsupported)?,
        )?;
        if paths.transmit.len() != 2 {
            return Err(AudioError::Unsupported);
        }
        let mut receive = open_paths(
            provider,
            selected
                .interface_path
                .as_deref()
                .ok_or(AudioError::Unsupported)?,
            &paths.receive,
        )?;
        let mut transmit = open_paths(
            provider,
            selected
                .interface_path
                .as_deref()
                .ok_or(AudioError::Unsupported)?,
            &paths.transmit,
        )?;
        let sidetone = open_paths(
            provider,
            selected
                .interface_path
                .as_deref()
                .ok_or(AudioError::Unsupported)?,
            &paths.sidetone,
        )?;
        let mut receive_compatibility = open_paths(
            provider,
            selected
                .interface_path
                .as_deref()
                .ok_or(AudioError::Unsupported)?,
            &paths.receive_compatibility_switch,
        )?;

        let levels = startup_tuning.map_or_else(
            || {
                [
                    mixer_level(config.input_gain_db),
                    mixer_level(config.output_a_gain_db),
                    mixer_level(config.output_b_gain_db),
                ]
            },
            |tuning| {
                [
                    u32::from(tuning.receive_mixer_level),
                    u32::from(tuning.transmit_a_mixer_level),
                    u32::from(tuning.transmit_b_mixer_level),
                ]
            },
        );
        apply_gain(&mut receive, levels[0])?;
        apply_gain(&mut transmit[..1], levels[1])?;
        apply_gain(&mut transmit[1..], levels[2])?;
        set_enabled_where_supported(&paths.receive, &mut receive, true)?;
        set_enabled_where_supported(&paths.transmit, &mut transmit, true)?;
        let sidetone = HardwareSidetone::new(paths.sidetone, sidetone, local_repeat_level)?;
        for mixer in &mut receive_compatibility {
            mixer.set_enabled(true)?;
        }
        Ok((
            Self {
                receive,
                transmit,
                levels,
                _receive_compatibility: receive_compatibility,
            },
            sidetone,
        ))
    }

    fn level(&self, mixer: HardwareMixer) -> u32 {
        self.levels[mixer as usize]
    }

    fn set_level(&mut self, mixer: HardwareMixer, level: u32) -> Result<(), AudioError> {
        for path in self.paths_mut(mixer) {
            path.set_hardware_level(level)?;
        }
        self.levels[mixer as usize] = level;
        Ok(())
    }

    fn paths_mut(&mut self, mixer: HardwareMixer) -> &mut [Mixer] {
        match mixer {
            HardwareMixer::Receive => &mut self.receive,
            HardwareMixer::TransmitA => &mut self.transmit[..1],
            HardwareMixer::TransmitB => &mut self.transmit[1..],
        }
    }
}

fn open_paths(
    provider: AudioProvider,
    interface: &str,
    paths: &[MixerPath],
) -> Result<Vec<Mixer>, AudioError> {
    paths
        .iter()
        .map(|path| provider.open_mixer(interface, path))
        .collect()
}

fn apply_gain(mixers: &mut [Mixer], level: u32) -> Result<(), AudioError> {
    for mixer in mixers {
        mixer.set_hardware_level(level)?;
    }
    Ok(())
}

fn set_enabled_where_supported(
    paths: &[MixerPath],
    mixers: &mut [Mixer],
    enabled: bool,
) -> Result<(), AudioError> {
    for (path, mixer) in paths.iter().zip(mixers) {
        if path.has_switch {
            mixer.set_enabled(enabled)?;
        }
    }
    Ok(())
}

struct HardwareSidetone {
    paths: Vec<MixerPath>,
    mixers: Vec<Mixer>,
    level: u32,
    applied: Option<bool>,
}

impl HardwareSidetone {
    fn new(
        paths: Vec<MixerPath>,
        mixers: Vec<Mixer>,
        level: u32,
    ) -> Result<Option<Self>, AudioError> {
        if level > 999 {
            return Err(AudioError::InvalidArgument);
        }
        if paths.is_empty() {
            return if level == 0 {
                Ok(None)
            } else {
                Err(AudioError::Unsupported)
            };
        }
        if level != 0
            && paths
                .iter()
                .any(|path| !path.has_switch || !path.has_volume)
        {
            return Err(AudioError::Unsupported);
        }
        let mut result = Self {
            paths,
            mixers,
            level,
            applied: None,
        };
        result.apply(false)?;
        Ok(Some(result))
    }

    fn apply(&mut self, receiver_keyed: bool) -> Result<(), AudioError> {
        let enabled = self.level != 0 && receiver_keyed;
        if self.applied == Some(enabled) {
            return Ok(());
        }
        self.applied = None;
        if !enabled {
            set_enabled_where_supported(&self.paths, &mut self.mixers, false)?;
        }
        for mixer in &mut self.mixers {
            mixer.set_normalized(if enabled { self.level } else { 0 })?;
        }
        if enabled {
            set_enabled_where_supported(&self.paths, &mut self.mixers, true)?;
        }
        self.applied = Some(enabled);
        Ok(())
    }
}

impl Drop for HardwareSidetone {
    fn drop(&mut self) {
        let _ = self.apply(false);
    }
}

const fn hardware_local_repeat_level(transport: ControllerTransport, configured: u16) -> u32 {
    match transport {
        ControllerTransport::AppRpt => configured as u32,
        ControllerTransport::RptAdvanced => 0,
    }
}

fn configured_remote_radio(configuration: &ChannelConfiguration) -> Option<RemoteRadio> {
    (configuration.station.receive.frequency_hz != 0).then_some(RemoteRadio {
        receive_hz: configuration.station.receive.frequency_hz,
        transmit_hz: configuration.station.transmit.frequency_hz,
        receive_ctcss: None,
        transmit_ctcss: None,
        high_power: false,
    })
}

fn mixer_level(gain_db: f64) -> u32 {
    (500.0 * 10.0_f64.powf(gain_db / 20.0))
        .round()
        .clamp(0.0, 999.0) as u32
}

fn hardware_level_to_db(level: u16) -> f64 {
    if level == 0 {
        -30.0
    } else {
        (20.0 * (f64::from(level) / 500.0).log10()).clamp(-30.0, 30.0)
    }
}

fn ctcss_level_to_dbfs(level: u16) -> f64 {
    if level == 0 {
        -90.0
    } else {
        (20.0 * (f64::from(level) / 999.0).log10()).clamp(-90.0, 0.0)
    }
}

fn ctcss_dbfs_to_level(level_dbfs: f64) -> u16 {
    (999.0 * 10.0_f64.powf(level_dbfs / 20.0))
        .round()
        .clamp(0.0, 999.0) as u16
}

#[derive(Clone, Copy)]
enum OutputCommand {
    Cm119(u8, OutputRequest),
    Parallel(u8, OutputRequest),
}

enum ServiceCommand {
    Output(OutputCommand),
    SiteBind(SiteBank, SiteDigitalBinding),
    SitePublish(SiteBank, SiteDigitalRequest),
    ReadEeprom(SyncSender<Result<EepromImage, GpioError>>),
    WriteEeprom(EepromImage, SyncSender<Result<EepromImage, GpioError>>),
    SelectChannel(u8),
    ConfigureRemoteRadio(RemoteRadio),
    Snapshot(SyncSender<HardwareTransientState>),
    Restore(HardwareTransientState),
}

/// One off-callback GPIO owner shared by native and Asterisk station compositions.
///
/// Stop audio before stopping this service, so no later callback can republish PTT intent.
/// Dropping the service joins its worker and applies the existing fail-safe unkey sequence.
pub struct HardwareService {
    native: bool,
    ordinary_ptt: usbradioplus_station::OrdinaryPtt,
    hamlib: Option<usbradioplus_station::HamlibPttPlan>,
    hamlib_ready: Arc<AtomicBool>,
    transport: Option<transport_claim::Lease>,
    provider: GpioAdapter,
    selected: SelectedHardwarePlan,
    parallel: Option<ParallelPlan>,
    state: SharedHardwareState,
    cm119_input_mask: u8,
    clip_led_mask: u8,
    eeprom_enabled: bool,
    sidetone: Option<HardwareSidetone>,
    initial_remote_radio: Option<RemoteRadio>,
    pending_transient: Option<HardwareTransientState>,
    statistics: Arc<ServiceStatistics>,
    stop: Arc<AtomicBool>,
    sender: Option<SyncSender<ServiceCommand>>,
    input_events: Option<Receiver<HardwareInputEvent>>,
    worker: Option<JoinHandle<ServiceExit>>,
    retiring: Option<Box<RetiringDevices>>,
    site: [Arc<SiteCache>; 2],
    site_clock: Instant,
    remote: Option<Arc<RemoteSetup>>,
    remote_queue: Option<Arc<RemoteQueue>>,
    remote_error: Arc<AtomicI32>,
}

struct HardwareServiceSetup {
    eeprom_enabled: bool,
    sidetone: Option<HardwareSidetone>,
    initial_remote_radio: Option<RemoteRadio>,
}

impl HardwareService {
    /// Prepare native GPIO servicing without mixer, EEPROM, sidetone, or remote-radio setup.
    ///
    /// `selected` must come from [`select_native_hardware`]. Preparation performs no I/O;
    /// [`Self::start`] opens the selected GPIO device after native audio has been prepared.
    /// Native polling retains its handle at a 2 ms cadence and gates PTT on healthy inputs.
    pub fn native(
        plan: &HardwarePlan,
        selected: SelectedHardwarePlan,
        state: SharedHardwareState,
        provider: GpioAdapter,
    ) -> Self {
        let mut service = Self::new(
            provider,
            plan,
            selected,
            state,
            HardwareServiceSetup {
                eeprom_enabled: false,
                sidetone: None,
                initial_remote_radio: None,
            },
        );
        service.native = true;
        service
    }

    fn new(
        provider: GpioAdapter,
        plan: &HardwarePlan,
        selected: SelectedHardwarePlan,
        state: SharedHardwareState,
        setup: HardwareServiceSetup,
    ) -> Self {
        Self {
            native: false,
            ordinary_ptt: plan.ordinary_ptt,
            hamlib: plan.hamlib_ptt.clone(),
            hamlib_ready: Arc::new(AtomicBool::new(false)),
            transport: None,
            provider,
            parallel: plan.parallel.clone(),
            statistics: Arc::new(ServiceStatistics::new(plan.parallel.is_some())),
            cm119_input_mask: plan.cm119.as_ref().map_or(0, |cm119| cm119.input_mask),
            clip_led_mask: plan.cm119.as_ref().map_or(0, |cm119| cm119.clip_led_mask),
            selected,
            state,
            eeprom_enabled: setup.eeprom_enabled,
            sidetone: setup.sidetone,
            initial_remote_radio: setup.initial_remote_radio,
            pending_transient: None,
            stop: Arc::new(AtomicBool::new(false)),
            sender: None,
            input_events: None,
            worker: None,
            retiring: None,
            site: std::array::from_fn(|_| Arc::new(SiteCache::default())),
            site_clock: Instant::now(),
            remote: None,
            remote_queue: None,
            remote_error: Arc::new(AtomicI32::new(0)),
        }
    }

    fn running(&self) -> bool {
        self.worker.is_some()
    }

    /// Bind pre-admitted libraries while stopped, before starting any audio.
    /// Actual thread-affine rig/engine contexts open only on the service worker.
    pub fn bind_remote(&mut self, setup: RemoteSetup) -> Result<(), HardwareStationError> {
        if self.running() {
            return Err(HardwareStationError::ControlQueueFull);
        }
        self.state
            .publish_remote_control(usbradioplus_station::RemoteRadioControl {
                enabled: true,
                ..Default::default()
            });
        self.remote = Some(Arc::new(setup));
        Ok(())
    }

    /// Submit without waiting for CAT, DSP adoption or another source's reply.
    pub fn remote_submit(
        &self,
        operation: RemoteOperation,
        local: bool,
        active: bool,
    ) -> Result<RemoteTicket, RemoteRequestError> {
        let ticket = self
            .remote_queue
            .as_ref()
            .ok_or(RemoteRequestError::Stopped)?
            .submit(operation, local, active)?;
        self.worker
            .as_ref()
            .expect("accepting remote queue retains its worker")
            .thread()
            .unpark();
        Ok(ticket)
    }

    /// First physical-generation error, preserving the dependency's status code.
    pub fn remote_error(&self) -> i32 {
        self.remote_error.load(Ordering::Acquire)
    }
    /// Nonblocking activation observation, not a thread-start acknowledgment.
    /// An ordinary CAT radio requires confirmed idle. A remote radio requires its operating owner.
    pub fn remote_ready(&self) -> Result<bool, i32> {
        if self.remote.is_none() {
            let error = self.remote_error();
            if self.hamlib.is_some() && error != 0 {
                return Err(error);
            }
            return Ok(self.hamlib.is_none() || self.hamlib_ready.load(Ordering::Acquire));
        }
        let failure = self.remote_error();
        if failure != 0 {
            return Err(failure);
        }
        Ok(self
            .remote_queue
            .as_ref()
            .is_some_and(|queue| queue.ready()))
    }

    /// Open GPIO and start its single service owner.
    ///
    /// # Errors
    ///
    /// Returns GPIO open failures. Asterisk mode also validates its first service cycle;
    /// native mode retains the device and retries transient polling failures in its worker.
    pub fn start(&mut self) -> Result<(), HardwareStationError> {
        if self.retiring.is_some() {
            self.stop()?;
        }
        if self.running() {
            return Ok(());
        }
        let serial = self.selected.serial.as_ref().map(|s| s.port.path.as_str());
        let cat = self
            .hamlib
            .as_ref()
            .map(|plan| (plan.model.as_str(), &plan.options))
            .or_else(|| {
                let config = self.remote.as_ref()?.configuration();
                (config.backend == usbradioplus_core::RemoteBackend::Hamlib)
                    .then_some((config.hamlib_model.as_str(), &config.hamlib_options))
            });
        let transport = transport_claim::TransportClaim::acquire(serial, cat)?;
        let mut selected = self.selected.clone();
        if let Some(serial) = selected.serial.as_mut() {
            transport.path(&mut serial.port.path);
        }
        let mut hamlib = self.hamlib.clone();
        if let Some(plan) = hamlib.as_mut() {
            if let Some(options) = transport.cat_options(&plan.options) {
                plan.options = options;
            }
        }
        let mut remote = self.remote.clone();
        if let Some(setup) = remote.as_mut() {
            if let Some(options) = transport.cat_options(&setup.configuration().hamlib_options) {
                Arc::make_mut(setup).pin_hamlib_options(options);
            }
        }
        let mut outputs = OutputState::new(
            &selected,
            self.parallel.as_ref(),
            self.initial_remote_radio
                .filter(|_| !self.state.remote_control().enabled),
        );
        if let Some(state) = self.pending_transient {
            outputs.restore(state, &self.selected, self.parallel.as_ref());
        }
        let mut devices = ServiceDevices::open_at_outputs(
            self.provider,
            &selected,
            self.parallel.as_ref(),
            &outputs,
        )
        .map_err(HardwareStationError::from)?;
        let mut inputs = InputTracker::default();
        let (input_sender, input_receiver) = sync_channel(INPUT_EVENT_QUEUE_CAPACITY);
        let (sender, receiver) = sync_channel(CONTROL_QUEUE_CAPACITY);
        self.stop.store(false, Ordering::Release);
        self.site_clock = Instant::now();
        self.remote_error.store(0, Ordering::Release);
        self.hamlib_ready.store(false, Ordering::Release);
        self.remote_queue = self
            .remote
            .as_ref()
            .map(|_| Arc::new(RemoteQueue::new(CONTROL_QUEUE_CAPACITY)));
        let worker = ServiceWorker {
            native: self.native,
            ptt_control: Cell::new(if self.state.remote_control().enabled {
                PhysicalPttControl::Remote {
                    selected: None,
                    key: false,
                }
            } else {
                PhysicalPttControl::ordinary(self.ordinary_ptt)
            }),
            provider: self.provider,
            selected,
            parallel: self.parallel.clone(),
            state: self.state.clone(),
            statistics: Arc::clone(&self.statistics),
            stop: Arc::clone(&self.stop),
            receiver,
            cm119_input_mask: self.cm119_input_mask,
            clip_led_mask: self.clip_led_mask,
            input_sender,
            clock: self.site_clock,
            site: self.site.clone(),
            remote,
            remote_queue: self.remote_queue.as_ref().map(Arc::clone),
            remote_error: Arc::clone(&self.remote_error),
        };
        self.transport = Some(transport);
        let setup = outputs.prepare_site(&devices, &worker).and_then(|()| {
            worker.publish_site(&outputs);
            if self.native {
                Ok(())
            } else {
                service_once(
                    &mut devices,
                    &mut outputs,
                    &mut inputs,
                    self.sidetone.as_mut(),
                    &worker,
                )
            }
        });
        if let Err(failure) = setup {
            outputs.retire_site();
            self.retiring = Some(Box::new(RetiringDevices { devices, outputs }));
            // Reuse safe retirement even before a worker exists. Failed cleanup
            // retains the owner, and pending state remains available for retry.
            self.stop()?;
            return Err(failure.into());
        }
        let sidetone = self.sidetone.take();
        let ready = Arc::clone(&self.hamlib_ready);
        self.worker = Some(thread::spawn(move || {
            worker.run_with_hamlib(devices, outputs, inputs, sidetone, hamlib, ready)
        }));
        self.sender = Some(sender);
        self.input_events = Some(input_receiver);
        self.pending_transient = None;
        Ok(())
    }

    /// Join the service owner and apply fail-safe unkey; repeated calls are harmless.
    ///
    /// # Errors
    ///
    /// Returns a service-worker panic or failed safe-output write. Failed device
    /// retirement retains ownership; a later stop/start retries before reopening.
    pub fn stop(&mut self) -> Result<(), HardwareStationError> {
        if let Some(queue) = &self.remote_queue {
            queue.retire();
        }
        if let Some(worker) = self.worker.take() {
            self.stop.store(true, Ordering::Release);
            worker.thread().unpark();
            self.sender = None;
            self.input_events = None;
            let exit = worker
                .join()
                .map_err(|_| HardwareStationError::WorkerPanicked)?;
            self.sidetone = exit.sidetone;
            self.retiring = exit.retiring;
            if let Some(error) = exit.failure {
                return Err(error.into());
            }
        }
        if let Some(retiring) = &mut self.retiring {
            let result = retiring
                .devices
                .close_outputs(self.parallel.as_ref(), &mut retiring.outputs);
            for (cache, state) in self.site.iter().zip(&retiring.outputs.site) {
                cache.publish(
                    state.snapshot(),
                    self.site_clock.elapsed().as_millis() as u64,
                );
            }
            if let Err(error) = result {
                self.statistics.failure(error);
                return Err(error.into());
            }
            self.retiring = None;
        }
        self.transport = None;
        Ok(())
    }

    /// Request fail-safe retirement without waiting for rig I/O. A false result
    /// retains the creating worker and every physical handle for the next poll.
    /// The caller must retain this service until true, including on setup errors.
    pub fn poll_stop(&mut self) -> Result<bool, HardwareStationError> {
        if let Some(queue) = &self.remote_queue {
            queue.retire();
        }
        if let Some(worker) = &self.worker {
            self.stop.store(true, Ordering::Release);
            worker.thread().unpark();
            self.sender = None;
            self.input_events = None;
            if !worker.is_finished() {
                return Ok(false);
            }
        }
        self.stop().map(|()| true)
    }

    fn queue(&self, command: OutputCommand) -> Result<(), HardwareStationError> {
        self.validate_command(command)?;
        self.queue_service(ServiceCommand::Output(command))
    }

    fn queue_service(&self, command: ServiceCommand) -> Result<(), HardwareStationError> {
        if matches!(
            &command,
            ServiceCommand::SelectChannel(_) | ServiceCommand::ConfigureRemoteRadio(_)
        ) && self.parallel.is_none()
        {
            return Err(HardwareStationError::UnavailableOutput);
        }
        let sender = self
            .sender
            .as_ref()
            .ok_or(HardwareStationError::NotRunning)?;
        sender.try_send(command).map_err(|error| match error {
            TrySendError::Full(_) => HardwareStationError::ControlQueueFull,
            TrySendError::Disconnected(_) => HardwareStationError::NotRunning,
        })?;
        self.worker
            .as_ref()
            .expect("a running service owns its worker")
            .thread()
            .unpark();
        Ok(())
    }

    fn read_eeprom(&self) -> Result<EepromImage, HardwareStationError> {
        if !self.eeprom_enabled {
            return Err(HardwareStationError::EepromDisabled);
        }
        self.read_eeprom_required()
    }

    fn read_eeprom_for_preflight(&self) -> Result<Option<EepromImage>, HardwareStationError> {
        self.read_eeprom_required().map(Some).or_else(|error| {
            if matches!(error, HardwareStationError::Gpio { .. }) {
                Ok(None)
            } else {
                Err(error)
            }
        })
    }

    fn read_eeprom_required(&self) -> Result<EepromImage, HardwareStationError> {
        let (sender, receiver) = sync_channel(1);
        self.queue_service(ServiceCommand::ReadEeprom(sender))?;
        receive_response(receiver, HardwareOperation::ReadEeprom)
    }

    fn write_eeprom(&self, image: &mut EepromImage) -> Result<(), HardwareStationError> {
        if !self.eeprom_enabled {
            return Err(HardwareStationError::EepromDisabled);
        }
        let (sender, receiver) = sync_channel(1);
        self.queue_service(ServiceCommand::WriteEeprom(image.clone(), sender))?;
        *image = receive_response(receiver, HardwareOperation::WriteEeprom)?;
        Ok(())
    }

    fn take_input_event(&self) -> Option<HardwareInputEvent> {
        self.input_events
            .as_ref()
            .and_then(|receiver| receiver.try_recv().ok())
    }

    fn transient_state(&self) -> Result<HardwareTransientState, HardwareStationError> {
        let (sender, receiver) = sync_channel(1);
        self.queue_service(ServiceCommand::Snapshot(sender))?;
        receive_value(receiver)
    }

    fn restore_transient_state(
        &mut self,
        state: HardwareTransientState,
    ) -> Result<(), HardwareStationError> {
        if self.running() {
            self.queue_service(ServiceCommand::Restore(state))
        } else {
            self.pending_transient = Some(state);
            Ok(())
        }
    }

    fn validate_command(&self, command: OutputCommand) -> Result<(), HardwareStationError> {
        let encoder = self
            .remote
            .as_ref()
            .and_then(|setup| {
                crate::remote_hardware::ExternalEncoder::configured(setup.configuration())
            })
            .or_else(|| {
                self.selected
                    .ordinary_encoder
                    .map(|(pin, inv)| crate::remote_hardware::ExternalEncoder::binding(pin, inv))
            });
        if encoder.is_some_and(|encoder| match command {
            OutputCommand::Cm119(bit, _) => {
                encoder.bank == EncoderBank::Site(SiteBank::Cm119) && encoder.mask & bit != 0
            }
            OutputCommand::Parallel(bit, _) => {
                encoder.bank == EncoderBank::Site(SiteBank::Parallel) && encoder.mask & bit != 0
            }
        }) {
            return Err(HardwareStationError::UnavailableOutput);
        }
        let (available, request) = match command {
            OutputCommand::Cm119(bit, request) => (
                self.selected
                    .cm119
                    .as_ref()
                    .map_or(0, |cm119| cm119.output_enable_mask)
                    & bit
                    != 0,
                request,
            ),
            OutputCommand::Parallel(bit, request) => (
                self.parallel
                    .as_ref()
                    .is_some_and(|plan| plan.config.output_enable_mask & !plan.ptt_mask & bit != 0),
                request,
            ),
        };
        if !available {
            return Err(HardwareStationError::UnavailableOutput);
        }
        if let OutputRequest::Pulse(ticks) = request {
            ticks
                .checked_mul(CONTROL_TICK_MILLISECONDS)
                .ok_or(HardwareStationError::PulseTooLong)?;
        }
        Ok(())
    }

    /// Read the latest GPIO service counters and applied hardware state without waiting.
    pub fn statistics(&self) -> HardwareServiceStatistics {
        self.statistics.snapshot()
    }

    /// Queue spare-pin ownership replacement on the existing hardware worker.
    ///
    /// Success means queued, not physically applied. Observe the changed generation
    /// and submitted levels through [`Self::site_snapshot`] before completing a handoff.
    /// # Errors
    /// Rejects unavailable banks, malformed masks, stale generations, or queue failure.
    pub fn site_bind(
        &self,
        bank: SiteBank,
        binding: SiteDigitalBinding,
    ) -> Result<(), HardwareStationError> {
        let snapshot = self.site_snapshot(bank)?;
        SiteBankState::from_snapshot(snapshot)
            .validate_binding(binding)
            .map_err(HardwareStationError::Site)?;
        self.queue_service(ServiceCommand::SiteBind(bank, binding))
    }

    /// Queue steady spare-pin levels; the worker validates ownership again at dispatch.
    /// # Errors
    /// Rejects stale or unowned requests and bounded queue failures.
    pub fn site_publish(
        &self,
        bank: SiteBank,
        request: SiteDigitalRequest,
    ) -> Result<(), HardwareStationError> {
        let snapshot = self.site_snapshot(bank)?;
        SiteBankState::from_snapshot(snapshot)
            .validate_request(request)
            .map_err(HardwareStationError::Site)?;
        self.queue_service(ServiceCommand::SitePublish(bank, request))
    }

    /// Copy a cached physical-owner observation without waiting for device I/O.
    /// # Errors
    /// Reports stopped/unconfigured banks or a concurrently changing cache.
    pub fn site_snapshot(
        &self,
        bank: SiteBank,
    ) -> Result<SiteDigitalSnapshot, HardwareStationError> {
        if !self.running() {
            return Err(HardwareStationError::NotRunning);
        }
        if bank == SiteBank::Parallel && self.parallel.is_none() {
            return Err(HardwareStationError::Site(SiteError::Unavailable));
        }
        let mut snapshot = self.site[bank.index()]
            .read()
            .map_err(HardwareStationError::Site)?;
        snapshot.snapshot_at_ms = self
            .site_clock
            .elapsed()
            .as_millis()
            .min(u128::from(u64::MAX)) as u64;
        Ok(snapshot)
    }
}

impl Drop for HardwareService {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn receive_response<T>(
    receiver: Receiver<Result<T, GpioError>>,
    operation: HardwareOperation,
) -> Result<T, HardwareStationError> {
    match receive_value(receiver) {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(source)) => Err(HardwareStationError::Gpio { operation, source }),
        Err(error) => Err(error),
    }
}

fn receive_value<T>(receiver: Receiver<T>) -> Result<T, HardwareStationError> {
    receiver
        .recv_timeout(CONTROL_RESPONSE_TIMEOUT)
        .map_err(|error| match error {
            RecvTimeoutError::Timeout => HardwareStationError::ControlTimeout,
            RecvTimeoutError::Disconnected => HardwareStationError::NotRunning,
        })
}

struct ServiceDevices {
    // A failed modem poll requires one confirmed idle sample before demand may drive any PTT again.
    serial_interlocked: bool,
    serial: Option<usbradioplus_gpio::SerialDevice>,
    keyboard: Option<usbradioplus_gpio::KeyboardDevice>,
    keyboard_retry: Option<Instant>,
    cm119: Option<Cm119Device>,
    parallel: Option<ParallelDevice>,
    ptt_inverted: bool,
}

/// A failed final write retains the physical owner across a bounded stop call.
struct RetiringDevices {
    devices: ServiceDevices,
    outputs: OutputState,
}

#[derive(Default)]
struct ServiceExit {
    sidetone: Option<HardwareSidetone>,
    retiring: Option<Box<RetiringDevices>>,
    failure: Option<ServiceFailure>,
}

impl ServiceDevices {
    fn cm119(&self, operation: HardwareOperation) -> Result<&Cm119Device, ServiceFailure> {
        self.cm119
            .as_ref()
            .ok_or(ServiceFailure(operation, GpioError::Unsupported))
    }
    fn cm119_snapshot(&mut self) -> Result<Option<(Cm119Inputs, Cm119Statistics)>, ServiceFailure> {
        self.cm119
            .as_mut()
            .map(|device| {
                device
                    .service()
                    .map_err(|source| ServiceFailure(HardwareOperation::ServiceCm119, source))?;
                let inputs = device
                    .inputs()
                    .map_err(|source| ServiceFailure(HardwareOperation::ReadCm119, source))?;
                let statistics = device.statistics().map_err(|source| {
                    ServiceFailure(HardwareOperation::ReadCm119Statistics, source)
                })?;
                Ok((inputs, statistics))
            })
            .transpose()
    }
    fn open_at_outputs(
        provider: GpioAdapter,
        selected: &SelectedHardwarePlan,
        parallel: Option<&ParallelPlan>,
        outputs: &OutputState,
    ) -> Result<Self, ServiceFailure> {
        // Use the resolved safe baseline even if a later open fails and drops
        // the first handle. Startup and recovery share this ownership transfer.
        let mut selected = selected.clone();
        if let Some(cm119) = &mut selected.cm119 {
            cm119.output_initial_mask = outputs.cm119;
        }
        let mut parallel = parallel.cloned();
        if let Some(plan) = &mut parallel {
            plan.config.output_initial_mask =
                parallel_output(plan, outputs.parallel, false, selected.ptt_inverted());
        }
        Self::open(provider, &selected, parallel.as_ref())
    }

    fn open(
        provider: GpioAdapter,
        selected: &SelectedHardwarePlan,
        parallel: Option<&ParallelPlan>,
    ) -> Result<Self, ServiceFailure> {
        let cm119 = selected
            .cm119
            .as_ref()
            .map(|config| {
                provider
                    .open_cm119(config)
                    .map_err(|source| ServiceFailure(HardwareOperation::OpenCm119, source))
            })
            .transpose()?;
        let parallel = parallel
            .map(|plan| {
                provider
                    .open_parallel(&plan.config)
                    .map_err(|source| ServiceFailure(HardwareOperation::OpenParallel, source))
            })
            .transpose()?;
        let keyboard = selected
            .keyboard
            .as_ref()
            .map(|plan| Self::open_keyboard(provider, plan))
            .transpose()?;
        let serial = selected
            .serial
            .as_ref()
            .map(|s| {
                provider
                    .open_serial_retiring(&s.port)
                    .map_err(|e| ServiceFailure(HardwareOperation::Serial, e))
            })
            .transpose()?;
        Ok(Self {
            serial_interlocked: false,
            keyboard,
            keyboard_retry: None,
            serial,
            cm119,
            parallel,
            ptt_inverted: selected.ptt_inverted(),
        })
    }

    fn open_keyboard(
        provider: GpioAdapter,
        plan: &usbradioplus_station::KeyboardPlan,
    ) -> Result<usbradioplus_gpio::KeyboardDevice, ServiceFailure> {
        provider
            .open_keyboard(&plan.device, &[plan.carrier])
            .map_err(|error| ServiceFailure(HardwareOperation::Keyboard, error))
    }

    fn sample_keyboard(&mut self, worker: &ServiceWorker, inputs: &mut HardwareInputs) {
        let Some(plan) = worker.selected.keyboard.as_ref() else {
            return;
        };
        if self
            .keyboard_retry
            .is_some_and(|deadline| Instant::now() < deadline)
        {
            return;
        }
        let down = (|| {
            if self.keyboard.is_none() {
                self.keyboard = Some(Self::open_keyboard(worker.provider, plan)?);
            }
            self.keyboard
                .as_mut()
                .expect("opened evdev owner")
                .sample_valid()
                .map_err(|error| ServiceFailure(HardwareOperation::Keyboard, error))
        })();
        match down {
            Ok((down, valid)) => {
                self.keyboard_retry = None;
                inputs.keyboard_carrier =
                    (valid & 1 != 0).then_some((down & 1 != 0) != plan.carrier_inverted);
            }
            Err(failure) => {
                self.keyboard = None;
                self.keyboard_retry = Some(Instant::now() + RETRY_INTERVAL);
                worker.statistics.failure(failure);
            }
        }
    }

    fn close_outputs(
        &mut self,
        parallel: Option<&ParallelPlan>,
        outputs: &mut OutputState,
    ) -> Result<(), ServiceFailure> {
        outputs.set_encoder(false);
        let cm119 = if let Some(device) = &mut self.cm119 {
            let result = device
                .schedule_pulse(Cm119Pulse {
                    cancel_ptt: true,
                    cancel_gpio_mask: outputs.site[0].snapshot().output_mask as u8,
                    ..Cm119Pulse::default()
                })
                .map_err(|source| ServiceFailure(HardwareOperation::PulseCm119, source))
                .and_then(|()| {
                    device
                        .publish_outputs(Cm119Outputs {
                            ptt_asserted: false,
                            gpio_output_mask: outputs.cm119,
                        })
                        .map_err(|source| {
                            ServiceFailure(HardwareOperation::PublishCm119, source)
                        })?;
                    outputs.site[0].submitted(u32::from(outputs.cm119));
                    device
                        .service()
                        .map_err(|source| ServiceFailure(HardwareOperation::ServiceCm119, source))
                });
            outputs.site[0].serviced(result.is_ok());
            if result.is_err() {
                outputs.site[0].reject(SiteError::Fault);
            }
            result
        } else {
            Ok(())
        };
        // Attempt both banks even when one fails. Successful closes are not
        // repeated; failed closes keep their handle for retry, never a second owner.
        let port = if let Some(device) = self.parallel.take() {
            let plan = parallel.expect("an owned parallel device has a plan");
            // Retain only configured site safe levels. Other data bits keep the
            // existing close-to-low policy; PTT is deasserted with its polarity.
            let mut persistent = outputs.site[1].safe_high();
            if let Some(encoder) = outputs
                .encoder
                .filter(|encoder| encoder.bank == EncoderBank::Site(SiteBank::Parallel))
            {
                persistent =
                    (persistent & !encoder.mask) | (u8::from(encoder.inverted) * encoder.mask);
            }
            let value = parallel_output(plan, persistent, false, self.ptt_inverted);
            match device.close_outputs(value) {
                Ok(()) => {
                    outputs.site[1].submitted(u32::from(value));
                    outputs.site[1].serviced(true);
                    Ok(())
                }
                Err((device, source)) => {
                    self.parallel = Some(*device);
                    outputs.site[1].serviced(false);
                    outputs.site[1].reject(SiteError::Fault);
                    Err(ServiceFailure(HardwareOperation::PublishParallel, source))
                }
            }
        } else {
            Ok(())
        };
        let serial = self
            .serial
            .as_mut()
            .map_or(Ok(()), |s| s.close())
            .map_err(|e| ServiceFailure(HardwareOperation::Serial, e));
        cm119.and(port).and(serial)
    }
}

struct OutputState {
    encoder: Option<crate::remote_hardware::ExternalEncoder>,
    serial_encoder_active: bool,
    native_outputs: Option<Cm119Outputs>,
    cm119: u8,
    parallel: u8,
    remote_radio: Option<RemoteRadio>,
    remote_radio_dirty: bool,
    remote_radio_ptt: Option<bool>,
    clip_events_seen: u64,
    clip_led_until: Option<Instant>,
    site: [SiteBankState; 2],
}

impl OutputState {
    fn set_encoder(&mut self, active: bool) {
        if let Some(encoder) = self.encoder {
            let output = match encoder.bank {
                EncoderBank::Site(SiteBank::Cm119) => &mut self.cm119,
                EncoderBank::Site(SiteBank::Parallel) => &mut self.parallel,
                EncoderBank::Serial => {
                    self.serial_encoder_active = active;
                    return;
                }
            };
            if active != encoder.inverted {
                *output |= encoder.mask;
            } else {
                *output &= !encoder.mask;
            }
        }
    }
    fn bind_encoder(
        &mut self,
        encoder: Option<crate::remote_hardware::ExternalEncoder>,
        devices: &ServiceDevices,
    ) -> Result<(), ServiceFailure> {
        if let Some(encoder) = encoder {
            // Startup/recovery bind signaling before site commands can own a pin.
            if let EncoderBank::Site(bank) = encoder.bank {
                if !self.site[bank.index()].reserve(u32::from(encoder.mask)) {
                    return Err(ServiceFailure(
                        HardwareOperation::RemoteControl,
                        GpioError::Unsupported,
                    ));
                }
                Self::cancel_pulses(bank, encoder.mask, devices)?;
            }
            self.set_encoder(false);
            self.encoder = Some(encoder);
            self.set_encoder(false);
        } else {
            self.set_encoder(false);
            self.encoder = None;
        }
        Ok(())
    }
    // Shared with site takeover: no old pulse may override the new steady owner.
    fn cancel_pulses(
        bank: SiteBank,
        mask: u8,
        devices: &ServiceDevices,
    ) -> Result<(), ServiceFailure> {
        match bank {
            SiteBank::Cm119 => devices
                .cm119(HardwareOperation::PulseCm119)?
                .schedule_pulse(Cm119Pulse {
                    cancel_gpio_mask: mask,
                    ..Cm119Pulse::default()
                })
                .map_err(|source| ServiceFailure(HardwareOperation::PulseCm119, source)),
            SiteBank::Parallel => devices
                .parallel
                .as_ref()
                .ok_or(ServiceFailure(
                    HardwareOperation::PulseParallel,
                    GpioError::Unsupported,
                ))?
                .schedule_pulse(ParallelPulse {
                    cancel_mask: mask,
                    ..ParallelPulse::default()
                })
                .map_err(|source| ServiceFailure(HardwareOperation::PulseParallel, source)),
        }
    }
    fn retire_site(&mut self) {
        self.set_encoder(false);
        self.site[0].retire(&mut self.cm119);
        self.site[1].retire(&mut self.parallel);
        self.native_outputs = None;
    }
    fn new(
        selected: &SelectedHardwarePlan,
        parallel: Option<&ParallelPlan>,
        remote_radio: Option<RemoteRadio>,
    ) -> Self {
        Self {
            encoder: selected
                .ordinary_encoder
                .map(|(pin, inv)| crate::remote_hardware::ExternalEncoder::binding(pin, inv)),
            serial_encoder_active: false,
            native_outputs: None,
            cm119: selected
                .cm119
                .as_ref()
                .map_or(0, |cm119| cm119.output_initial_mask),
            parallel: parallel.map_or(0, |plan| plan.config.output_initial_mask),
            remote_radio,
            remote_radio_dirty: remote_radio.is_some(),
            remote_radio_ptt: None,
            clip_events_seen: 0,
            clip_led_until: None,
            site: [
                SiteBankState::new(
                    0,
                    u32::from(
                        selected
                            .cm119
                            .as_ref()
                            .map_or(0, |cm119| cm119.output_enable_mask),
                    ),
                    0,
                    u32::from(
                        selected
                            .cm119
                            .as_ref()
                            .map_or(0, |cm119| cm119.output_initial_mask),
                    ),
                ),
                SiteBankState::new(
                    0,
                    parallel.map_or(0, |plan| u32::from(plan.config.output_enable_mask)),
                    parallel.map_or(0, |plan| u32::from(plan.ptt_mask)),
                    parallel.map_or(0, |plan| u32::from(plan.config.output_initial_mask)),
                ),
            ],
        }
    }

    fn prepare_site(
        &mut self,
        devices: &ServiceDevices,
        worker: &ServiceWorker,
    ) -> Result<(), ServiceFailure> {
        if let Some(serial) = &devices.serial {
            serial
                .startup()
                .map_err(|e| ServiceFailure(HardwareOperation::Serial, e))?;
        }
        let safe_high = self.site.each_ref().map(SiteBankState::safe_high);
        self.site[0] = if let Some(device) = &devices.cm119 {
            let caps = device
                .capabilities()
                .map_err(|error| ServiceFailure(HardwareOperation::OpenCm119, error))?;
            SiteBankState::new(
                (caps.input_pin_mask as u32) & u32::from(worker.cm119_input_mask),
                (caps.output_pin_mask as u32)
                    & u32::from(
                        worker
                            .selected
                            .cm119
                            .as_ref()
                            .map_or(0, |cm119| cm119.output_enable_mask),
                    ),
                u32::from(worker.clip_led_mask),
                u32::from(self.cm119),
            )
        } else {
            SiteBankState::new(0, 0, 0, 0)
        };
        self.site[0].restore_safe_high(safe_high[0]);
        if let Some((device, plan)) = devices.parallel.as_ref().zip(worker.parallel.as_ref()) {
            let caps = device
                .capabilities()
                .map_err(|error| ServiceFailure(HardwareOperation::OpenParallel, error))?;
            self.site[1] = SiteBankState::new(
                (caps.input_pin_mask as u32) & (u32::from(plan.input_mask) << 8),
                (caps.output_pin_mask as u32) & u32::from(plan.config.output_enable_mask),
                u32::from(
                    plan.ptt_mask
                        | if self.remote_radio.is_some() {
                            PARALLEL_RTX_CONTROL_MASK
                        } else {
                            0
                        },
                ),
                u32::from(self.parallel),
            );
            self.site[1].restore_safe_high(safe_high[1]);
        }
        // Recovery rebuilds site claims; retain the existing radio-signaling owner.
        self.bind_encoder(self.encoder, devices)?;
        Ok(())
    }

    fn site_bind(
        &mut self,
        bank: SiteBank,
        binding: SiteDigitalBinding,
        devices: &ServiceDevices,
    ) -> Result<(), ServiceFailure> {
        let state = &mut self.site[bank.index()];
        if let Err(error) = state.validate_binding(binding) {
            state.reject(error);
            return Ok(());
        }
        // A pulse queued by the former owner must not change a newly claimed pin.
        let mask = (state.snapshot().claimed_mask | binding.output_mask) as u8;
        if mask != 0 {
            let result = Self::cancel_pulses(bank, mask, devices);
            if let Err(error) = result {
                state.reject(SiteError::Fault);
                return Err(error);
            }
        }
        let output = match bank {
            SiteBank::Cm119 => &mut self.cm119,
            SiteBank::Parallel => &mut self.parallel,
        };
        if let Err(error) = state.bind(binding, output) {
            state.reject(error);
        }
        Ok(())
    }

    fn site_publish(&mut self, bank: SiteBank, request: SiteDigitalRequest) {
        let state = &mut self.site[bank.index()];
        let output = match bank {
            SiteBank::Cm119 => &mut self.cm119,
            SiteBank::Parallel => &mut self.parallel,
        };
        if let Err(error) = state.apply(request, output) {
            state.reject(error);
        }
    }

    fn apply(
        &mut self,
        command: OutputCommand,
        devices: &ServiceDevices,
    ) -> Result<(), ServiceFailure> {
        if self.encoder.is_some_and(|encoder| match command {
            OutputCommand::Cm119(bit, _) => {
                encoder.bank == EncoderBank::Site(SiteBank::Cm119) && encoder.mask & bit != 0
            }
            OutputCommand::Parallel(bit, _) => {
                encoder.bank == EncoderBank::Site(SiteBank::Parallel) && encoder.mask & bit != 0
            }
        }) {
            return Err(ServiceFailure(
                HardwareOperation::RemoteControl,
                GpioError::Unsupported,
            ));
        }
        let (bank, bit) = match command {
            OutputCommand::Cm119(bit, _) => (0, bit),
            OutputCommand::Parallel(bit, _) => (1, bit),
        };
        if !self.site[bank].permits_ordinary(u32::from(bit)) {
            self.site[bank].reject(SiteError::Unavailable);
            return Ok(());
        }
        match command {
            OutputCommand::Cm119(bit, request) => {
                let pulse = match request {
                    OutputRequest::Pulse(ticks) => Cm119Pulse {
                        invert_gpio_mask: bit,
                        duration_milliseconds: ticks * CONTROL_TICK_MILLISECONDS,
                        ..Cm119Pulse::default()
                    },
                    OutputRequest::Inactive | OutputRequest::Active => Cm119Pulse {
                        cancel_gpio_mask: bit,
                        ..Cm119Pulse::default()
                    },
                };
                devices
                    .cm119(HardwareOperation::PulseCm119)?
                    .schedule_pulse(pulse)
                    .map_err(|source| ServiceFailure(HardwareOperation::PulseCm119, source))?;
                apply_persistent(&mut self.cm119, bit, request);
            }
            OutputCommand::Parallel(bit, request) => {
                let device = devices
                    .parallel
                    .as_ref()
                    .expect("a validated parallel output owns a device");
                let pulse = match request {
                    OutputRequest::Pulse(ticks) => ParallelPulse {
                        invert_mask: bit,
                        duration_milliseconds: ticks * CONTROL_TICK_MILLISECONDS,
                        cancel_mask: 0,
                    },
                    OutputRequest::Inactive | OutputRequest::Active => ParallelPulse {
                        invert_mask: 0,
                        duration_milliseconds: 0,
                        cancel_mask: bit,
                    },
                };
                device
                    .schedule_pulse(pulse)
                    .map_err(|source| ServiceFailure(HardwareOperation::PulseParallel, source))?;
                apply_persistent(&mut self.parallel, bit, request);
            }
        }
        self.site[bank].release_safe_high(bit);
        Ok(())
    }

    const fn snapshot(&self) -> HardwareTransientState {
        HardwareTransientState {
            cm119_output_mask: self.site[0].retired_output(self.cm119),
            parallel_output_mask: self.site[1].retired_output(self.parallel),
            remote_radio: self.remote_radio,
            site_safe_high: [self.site[0].safe_high(), self.site[1].safe_high()],
        }
    }

    fn restore(
        &mut self,
        state: HardwareTransientState,
        selected: &SelectedHardwarePlan,
        parallel: Option<&ParallelPlan>,
    ) {
        for (site, high) in self.site.iter_mut().zip(state.site_safe_high) {
            site.restore_safe_high(high);
        }
        let cm119_mask = selected
            .cm119
            .as_ref()
            .map_or(0, |cm119| cm119.output_enable_mask)
            & !(self.site[0].snapshot().claimed_mask as u8);
        self.cm119 = (self.cm119 & !cm119_mask) | (state.cm119_output_mask & cm119_mask);
        if let Some(plan) = parallel {
            let preserved = self.site[1].snapshot().claimed_mask as u8;
            self.parallel = (self.parallel & preserved)
                | (state.parallel_output_mask & !plan.ptt_mask & !preserved);
            if preserved & PARALLEL_RTX_CONTROL_MASK == 0 {
                self.remote_radio = state.remote_radio;
                self.remote_radio_dirty = state.remote_radio.is_some();
                self.remote_radio_ptt = None;
            }
        }
    }

    fn select_channel(
        &mut self,
        channel: u8,
        devices: &mut ServiceDevices,
    ) -> Result<(), ServiceFailure> {
        if !self.site[1].reserve(u32::from(PARALLEL_BINARY_MASK)) {
            return Err(ServiceFailure(
                HardwareOperation::SelectChannel,
                GpioError::Unsupported,
            ));
        }
        let device = devices.parallel.as_mut().ok_or(ServiceFailure(
            HardwareOperation::SelectChannel,
            GpioError::Unsupported,
        ))?;
        device
            .set_binary_channel(channel)
            .map_err(|source| ServiceFailure(HardwareOperation::SelectChannel, source))?;
        self.parallel = (self.parallel | PARALLEL_BINARY_MASK) & !(channel << 4);
        Ok(())
    }

    fn program_rbi1(
        &mut self,
        settings: ParallelRbi1,
        devices: &mut ServiceDevices,
    ) -> Result<(), ServiceFailure> {
        let unavailable = || {
            ServiceFailure(
                HardwareOperation::ProgramRemoteRadio,
                GpioError::Unsupported,
            )
        };
        if !self.site[1].reserve(u32::from(PARALLEL_RBI1_CONTROL_MASK)) {
            return Err(unavailable());
        }
        devices
            .parallel
            .as_mut()
            .ok_or_else(unavailable)?
            .program_rbi1(settings)
            .map_err(|source| ServiceFailure(HardwareOperation::ProgramRemoteRadio, source))?;
        self.parallel &= !PARALLEL_RBI1_CONTROL_MASK;
        Ok(())
    }

    fn configure_remote_radio(&mut self, settings: RemoteRadio) -> Result<(), ServiceFailure> {
        if !self.site[1].reserve(u32::from(PARALLEL_RTX_CONTROL_MASK)) {
            return Err(ServiceFailure(
                HardwareOperation::ProgramRemoteRadio,
                GpioError::Unsupported,
            ));
        }
        self.remote_radio = Some(settings);
        self.remote_radio_dirty = true;
        Ok(())
    }

    fn service_remote_radio(
        &mut self,
        devices: &mut ServiceDevices,
        logical_ptt: bool,
    ) -> Result<(), ServiceFailure> {
        let Some(settings) = self.remote_radio else {
            return Ok(());
        };
        if !self.remote_radio_dirty && self.remote_radio_ptt == Some(logical_ptt) {
            return Ok(());
        }
        let device = devices.parallel.as_mut().ok_or(ServiceFailure(
            HardwareOperation::ProgramRemoteRadio,
            GpioError::Unsupported,
        ))?;
        if settings.receive_hz == 0 {
            if self.remote_radio_ptt == Some(true) && !logical_ptt {
                device.clear_rtx_transmit().map_err(|source| {
                    ServiceFailure(HardwareOperation::ClearRemoteRadioTransmit, source)
                })?;
                self.parallel &= !(PARALLEL_RTX_TRANSMIT_MASK | PARALLEL_RTX_POWER_MASK);
            }
        } else {
            device
                .program_rtx(ParallelRtx {
                    receive_hz: settings.receive_hz,
                    transmit_hz: settings.transmit_hz,
                    transmitting: logical_ptt,
                    high_power: settings.high_power,
                })
                .map_err(|source| ServiceFailure(HardwareOperation::ProgramRemoteRadio, source))?;
            self.parallel &= !PARALLEL_RTX_CONTROL_MASK;
            if logical_ptt {
                self.parallel |= PARALLEL_RTX_TRANSMIT_MASK;
            }
        }
        self.remote_radio_dirty = false;
        self.remote_radio_ptt = Some(logical_ptt);
        Ok(())
    }

    fn service_clip_led(
        &mut self,
        devices: &ServiceDevices,
        clip_led_mask: u8,
        clip_events: u64,
    ) -> Result<(), ServiceFailure> {
        if clip_events == self.clip_events_seen {
            return Ok(());
        }
        self.clip_events_seen = clip_events;
        if clip_led_mask == 0
            || self
                .clip_led_until
                .is_some_and(|deadline| Instant::now() < deadline)
        {
            return Ok(());
        }
        devices
            .cm119(HardwareOperation::PulseCm119)?
            .schedule_pulse(Cm119Pulse {
                invert_gpio_mask: clip_led_mask,
                duration_milliseconds: CLIP_LED_HOLD.as_millis() as u32,
                ..Cm119Pulse::default()
            })
            .map_err(|source| ServiceFailure(HardwareOperation::PulseCm119, source))?;
        self.clip_led_until = Some(Instant::now() + CLIP_LED_HOLD);
        Ok(())
    }
}

fn apply_persistent(value: &mut u8, bit: u8, request: OutputRequest) {
    match request {
        OutputRequest::Inactive => *value &= !bit,
        OutputRequest::Active => *value |= bit,
        OutputRequest::Pulse(_) => {}
    }
}

struct ServiceWorker {
    native: bool,
    ptt_control: Cell<PhysicalPttControl>,
    provider: GpioAdapter,
    selected: SelectedHardwarePlan,
    parallel: Option<ParallelPlan>,
    state: SharedHardwareState,
    statistics: Arc<ServiceStatistics>,
    stop: Arc<AtomicBool>,
    receiver: Receiver<ServiceCommand>,
    cm119_input_mask: u8,
    clip_led_mask: u8,
    input_sender: SyncSender<HardwareInputEvent>,
    clock: Instant,
    site: [Arc<SiteCache>; 2],
    remote: Option<Arc<RemoteSetup>>,
    remote_queue: Option<Arc<RemoteQueue>>,
    remote_error: Arc<AtomicI32>,
}

impl ServiceWorker {
    fn remote_failed(&self, error: usbradioplus_remote::CallError) {
        let _ = self
            .remote_error
            .compare_exchange(0, error.0, Ordering::AcqRel, Ordering::Acquire);
        self.statistics
            .failure_operation(HardwareOperation::RemoteControl);
        self.state
            .publish_remote_control(usbradioplus_station::RemoteRadioControl {
                enabled: true,
                ..Default::default()
            });
    }
    fn ptt_for(&self, source: RemotePttSource, rendered: bool) -> bool {
        self.ptt_control.get().key_for(source, rendered)
    }
    fn now_ms(&self) -> u64 {
        self.clock.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
    }
    fn publish_site(&self, outputs: &OutputState) {
        let now = self.now_ms();
        for (cache, state) in self.site.iter().zip(&outputs.site) {
            cache.publish(state.snapshot(), now);
        }
    }
    fn interval(&self) -> Duration {
        if self.native {
            NATIVE_SERVICE_INTERVAL
        } else {
            SERVICE_INTERVAL
        }
    }

    #[cfg(test)]
    fn run(
        self,
        devices: ServiceDevices,
        outputs: OutputState,
        inputs: InputTracker,
        sidetone: Option<HardwareSidetone>,
    ) -> ServiceExit {
        self.run_with_hamlib(
            devices,
            outputs,
            inputs,
            sidetone,
            None,
            Arc::new(AtomicBool::new(false)),
        )
    }

    fn run_with_hamlib(
        self,
        initial_devices: ServiceDevices,
        mut outputs: OutputState,
        mut inputs: InputTracker,
        mut sidetone: Option<HardwareSidetone>,
        hamlib: Option<usbradioplus_station::HamlibPttPlan>,
        hamlib_ready: Arc<AtomicBool>,
    ) -> ServiceExit {
        self.state.publish_cat_key(None);
        let mut rig = hamlib.as_ref().and_then(|plan| {
            let opened = OrdinaryRig::open(plan);
            match opened {
                Ok(mut rig) => {
                    match rig.service(false, true) {
                        Ok(_) => hamlib_ready.store(true, Ordering::Release),
                        Err(error) => self.remote_error.store(error.0, Ordering::Release),
                    }
                    Some(rig)
                }
                Err(error) => {
                    self.remote_error.store(error.0, Ordering::Release);
                    None
                }
            }
        });
        let mut devices = Some(initial_devices);
        // A remote generation starts with every dedicated PTT output proven
        // inactive before its rig owner can perform a tune transaction.
        let mut retiring = if matches!(self.ptt_control.get(), PhysicalPttControl::Remote { .. }) {
            match service_remote_ptt(devices.as_mut().unwrap(), &mut outputs, &self) {
                Ok(()) => false,
                Err(failure) => {
                    self.statistics.failure(failure);
                    true
                }
            }
        } else {
            false
        };
        let mut remote =
            self.remote.as_ref().and_then(|setup| {
                match remote::RemoteGeneration::open(
                    Arc::clone(setup),
                    Arc::clone(
                        self.remote_queue
                            .as_ref()
                            .expect("remote setup retains its queue"),
                    ),
                    &self,
                    devices.as_mut().unwrap(),
                    &mut outputs,
                ) {
                    Ok(generation) => Some(generation),
                    Err(error) => {
                        self.remote_failed(error);
                        None
                    }
                }
            });
        while !self.stop.load(Ordering::Acquire) {
            if retiring {
                let current = devices.as_mut().expect("retirement retains its owner");
                if let Some(remote) = &mut remote {
                    if let Err(error) = remote.unkey(&self, current, &mut outputs) {
                        self.remote_failed(error);
                        thread::park_timeout(RETRY_INTERVAL);
                        continue;
                    }
                }
                let result = current.close_outputs(self.parallel.as_ref(), &mut outputs);
                self.publish_site(&outputs);
                if let Err(failure) = result {
                    self.statistics.failure(failure);
                    thread::park_timeout(RETRY_INTERVAL);
                    continue;
                }
                devices = None;
                retiring = false;
                // Make outputs safe first; the delay only limits reopen attempts.
                thread::park_timeout(RETRY_INTERVAL);
                continue;
            }
            if devices.is_none() {
                // Reopen at the safe baseline, not the previous configuration's
                // startup byte. Commands queued for the retired owner are obsolete.
                for command in self.receiver.try_iter().take(CONTROL_QUEUE_CAPACITY) {
                    if let ServiceCommand::SiteBind(bank, _)
                    | ServiceCommand::SitePublish(bank, _) = command
                    {
                        outputs.site[bank.index()].reject(SiteError::StaleGeneration);
                    }
                }
                match ServiceDevices::open_at_outputs(
                    self.provider,
                    &self.selected,
                    self.parallel.as_ref(),
                    &outputs,
                ) {
                    Ok(opened) => {
                        if let Err(failure) = outputs.prepare_site(&opened, &self) {
                            self.statistics.failure(failure);
                            devices = Some(opened);
                            outputs.retire_site();
                            retiring = true;
                            continue;
                        }
                        devices = Some(opened);
                        self.publish_site(&outputs);
                    }
                    Err(failure) => {
                        self.statistics.failure(failure);
                        self.state.invalidate_physical_feedback();
                        self.state.invalidate_inputs();
                        thread::park_timeout(RETRY_INTERVAL);
                        continue;
                    }
                }
            }
            let current = devices.as_mut().expect("devices were opened above");
            if let Some(remote) = &mut remote {
                if let Err(error) = remote.service(&self, current, &mut outputs) {
                    self.remote_failed(error);
                    if let Err(error) = remote.unkey(&self, current, &mut outputs) {
                        self.remote_failed(error);
                    }
                }
            }
            let mut sampled_native = false;
            let result = service_commands(
                &self.receiver,
                &mut outputs,
                current,
                &self.selected,
                self.parallel.as_ref(),
            )
            .and_then(|()| {
                sampled_native = self.native;
                if let Some(rig) = rig.as_mut() {
                    service_native_with_rig(
                        current,
                        &mut outputs,
                        &self,
                        self.state.outputs().logical_ptt && hamlib_ready.load(Ordering::Acquire),
                        Some(rig),
                    )
                } else {
                    service_once(current, &mut outputs, &mut inputs, sidetone.as_mut(), &self)
                }
            });
            self.publish_site(&outputs);
            match result {
                Ok(()) => thread::park_timeout(self.interval()),
                Err(failure) => {
                    self.state.invalidate_physical_feedback();
                    if !sampled_native {
                        self.state.invalidate_inputs();
                    }
                    if self.native
                        && matches!(
                            self.ptt_control.get(),
                            PhysicalPttControl::Selected(_) | PhysicalPttControl::Independent
                        )
                    {
                        // Clear every explicitly selected ordinary actuator on a failed input/drive. The
                        // declared electrical idle is serviced immediately, independent of later audio.
                        outputs.set_encoder(false);
                        if let Err(error) = service_remote_ptt(current, &mut outputs, &self) {
                            self.statistics.failure(error);
                        }
                    }
                    if let Some(rig) = rig.as_mut() {
                        if let Err(error) = rig.service(false, true) {
                            hamlib_ready.store(false, Ordering::Release);
                            self.remote_error.store(error.0, Ordering::Release);
                        }
                    }
                    self.statistics.failure(failure);
                    if let Some(remote) = &mut remote {
                        if let Err(error) = remote.unkey(&self, current, &mut outputs) {
                            self.remote_failed(error);
                        }
                    }
                    if self.native {
                        // Native polling already published safe inputs/PTT and keeps its handle.
                        thread::park_timeout(self.interval());
                    } else {
                        self.state.invalidate_inputs();
                        outputs.retire_site();
                        self.publish_site(&outputs);
                        retiring = true;
                    }
                }
            }
        }
        if let Some(rig) = rig.as_mut() {
            self.state.publish_cat_key(None);
            while let Err(error) = rig.service(false, true) {
                self.remote_error.store(error.0, Ordering::Release);
                self.statistics
                    .failure_operation(HardwareOperation::HamlibPtt);
                thread::park_timeout(RETRY_INTERVAL);
            }
        }
        hamlib_ready.store(false, Ordering::Release);
        let remote_managed = remote.is_some();
        if let Some(mut remote) = remote {
            loop {
                if devices.is_none() {
                    match ServiceDevices::open_at_outputs(
                        self.provider,
                        &self.selected,
                        self.parallel.as_ref(),
                        &outputs,
                    ) {
                        Ok(opened) => devices = Some(opened),
                        Err(error) => {
                            self.statistics.failure(error);
                            thread::park_timeout(RETRY_INTERVAL);
                            continue;
                        }
                    }
                }
                let current = devices
                    .as_mut()
                    .expect("a remote owner retains GPIO until safe retirement");
                match remote.retire(&self, current, &mut outputs) {
                    Ok(()) => break,
                    Err(error) => {
                        self.remote_failed(error);
                        thread::park_timeout(RETRY_INTERVAL);
                    }
                }
            }
        }
        outputs.retire_site();
        let failure = loop {
            let failure = devices.as_mut().and_then(|current| {
                current
                    .close_outputs(self.parallel.as_ref(), &mut outputs)
                    .err()
            });
            if !remote_managed || failure.is_none() {
                break failure;
            }
            self.statistics
                .failure(failure.expect("failed remote retirement retains its owner"));
            self.publish_site(&outputs);
            thread::park_timeout(RETRY_INTERVAL);
        };
        self.publish_site(&outputs);
        if let Some(failure) = failure {
            self.statistics.failure(failure);
        }
        if let Some(control) = &mut sidetone {
            let _ = control.apply(false);
        }
        self.state.invalidate_inputs();
        self.state.invalidate_physical_feedback();
        ServiceExit {
            sidetone,
            retiring: if failure.is_some() {
                devices.map(|devices| Box::new(RetiringDevices { devices, outputs }))
            } else {
                None
            },
            failure,
        }
    }
}

fn service_commands(
    receiver: &Receiver<ServiceCommand>,
    outputs: &mut OutputState,
    devices: &mut ServiceDevices,
    selected: &SelectedHardwarePlan,
    parallel: Option<&ParallelPlan>,
) -> Result<(), ServiceFailure> {
    loop {
        match receiver.try_recv() {
            Ok(ServiceCommand::Output(command)) => outputs.apply(command, devices)?,
            Ok(ServiceCommand::SiteBind(bank, binding)) => {
                outputs.site_bind(bank, binding, devices)?
            }
            Ok(ServiceCommand::SitePublish(bank, request)) => outputs.site_publish(bank, request),
            Ok(ServiceCommand::ReadEeprom(response)) => {
                let _ = response.send(
                    devices
                        .cm119
                        .as_mut()
                        .ok_or(GpioError::Unsupported)
                        .and_then(Cm119Device::read_eeprom),
                );
            }
            Ok(ServiceCommand::WriteEeprom(mut image, response)) => {
                let result = devices
                    .cm119
                    .as_mut()
                    .ok_or(GpioError::Unsupported)
                    .and_then(|device| device.write_eeprom(&mut image))
                    .map(|()| image);
                let _ = response.send(result);
            }
            Ok(ServiceCommand::SelectChannel(channel)) => {
                outputs.select_channel(channel, devices)?;
            }
            Ok(ServiceCommand::ConfigureRemoteRadio(settings)) => {
                outputs.configure_remote_radio(settings)?;
            }
            Ok(ServiceCommand::Snapshot(response)) => {
                let _ = response.send(outputs.snapshot());
            }
            Ok(ServiceCommand::Restore(state)) => {
                outputs.restore(state, selected, parallel);
            }
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => return Ok(()),
        }
    }
}

fn service_once(
    devices: &mut ServiceDevices,
    outputs: &mut OutputState,
    input_tracker: &mut InputTracker,
    sidetone: Option<&mut HardwareSidetone>,
    worker: &ServiceWorker,
) -> Result<(), ServiceFailure> {
    let radio = worker.state.outputs();
    if worker.native {
        return service_native_once(devices, outputs, worker, radio.logical_ptt);
    }
    if let Some(control) = sidetone {
        if control.apply(radio.receiver_keyed).is_err() {
            worker
                .statistics
                .failure_operation(HardwareOperation::ApplySidetone);
        }
    }
    outputs.service_clip_led(
        devices,
        worker.clip_led_mask,
        worker.state.receive_clip_events(),
    )?;
    if let Some(device) = &devices.cm119 {
        device
            .publish_outputs(Cm119Outputs {
                ptt_asserted: worker.ptt_for(RemotePttSource::Usb, radio.logical_ptt),
                gpio_output_mask: outputs.cm119,
            })
            .map_err(|source| ServiceFailure(HardwareOperation::PublishCm119, source))?;
        outputs.site[0].submitted(u32::from(outputs.cm119));
    }
    let snapshot = devices.cm119_snapshot()?;
    observe_cm119(outputs, snapshot, worker.now_ms());
    let parallel = service_parallel_once(
        devices,
        outputs,
        worker,
        worker.ptt_for(RemotePttSource::Parallel, radio.logical_ptt),
    )?;
    worker
        .state
        .publish_inputs(collected_inputs(devices, worker, snapshot, parallel)?);
    publish_gpio_feedback(devices, worker, snapshot);
    input_tracker.publish(
        snapshot.map_or_else(Cm119Inputs::default, |(inputs, _)| inputs),
        worker.cm119_input_mask,
        parallel,
        worker.parallel.as_ref(),
        &worker.input_sender,
        &worker.statistics,
    );
    worker
        .statistics
        .success(snapshot.map(|(_, statistics)| statistics));
    Ok(())
}

/// Synchronous physical output proof used by remote key/unkey transactions.
/// Publication alone is not confirmation. Preserve site baselines/pulses and
/// attempt both banks even when the first fails; only reserved PTT pulses clear.
fn service_remote_ptt(
    devices: &mut ServiceDevices,
    outputs: &mut OutputState,
    worker: &ServiceWorker,
) -> Result<(), ServiceFailure> {
    let cm119 = (|| {
        let Some(device) = &devices.cm119 else {
            return Ok(());
        };
        let desired = Cm119Outputs {
            ptt_asserted: worker.ptt_for(RemotePttSource::Usb, false),
            gpio_output_mask: outputs.cm119,
        };
        outputs.native_outputs = None;
        device
            .schedule_pulse(Cm119Pulse {
                cancel_ptt: true,
                ..Default::default()
            })
            .map_err(|error| ServiceFailure(HardwareOperation::PulseCm119, error))?;
        device
            .publish_outputs(desired)
            .map_err(|error| ServiceFailure(HardwareOperation::PublishCm119, error))?;
        outputs.site[0].submitted(u32::from(desired.gpio_output_mask));
        let snapshot = devices.cm119_snapshot()?;
        observe_cm119(outputs, snapshot, worker.now_ms());
        let (input, statistics) = snapshot.expect("the CM119 owner was retained");
        worker.statistics.success(Some(statistics));
        if !input.online || !statistics.online || statistics.ptt_applied != desired.ptt_asserted {
            return Err(ServiceFailure(
                HardwareOperation::ConfirmCm119Ptt,
                GpioError::Usb,
            ));
        }
        outputs.native_outputs = Some(desired);
        Ok(())
    })();
    let parallel = (|| {
        let Some(plan) = worker.parallel.as_ref() else {
            return Ok(());
        };
        let Some(device) = devices.parallel.as_ref() else {
            // Safe close can consume this bank while another bank still retries.
            // A closed output is already OFF, but cannot acknowledge a key request.
            return if worker.ptt_for(RemotePttSource::Parallel, false) {
                Err(ServiceFailure(
                    HardwareOperation::ConfirmParallelPtt,
                    GpioError::Io,
                ))
            } else {
                Ok(())
            };
        };
        device
            .schedule_pulse(ParallelPulse {
                cancel_mask: plan.ptt_mask,
                ..Default::default()
            })
            .map_err(|error| ServiceFailure(HardwareOperation::PulseParallel, error))?;
        let key = worker.ptt_for(RemotePttSource::Parallel, false);
        service_parallel_once(devices, outputs, worker, key)?;
        let statistics = devices
            .parallel
            .as_ref()
            .expect("the parallel owner was retained")
            .statistics()
            .map_err(|error| ServiceFailure(HardwareOperation::ReadParallelStatistics, error))?;
        let expected = parallel_output(plan, outputs.parallel, key, devices.ptt_inverted);
        if !statistics.online
            || statistics.applied_output_mask & plan.ptt_mask != expected & plan.ptt_mask
        {
            return Err(ServiceFailure(
                HardwareOperation::ConfirmParallelPtt,
                GpioError::Io,
            ));
        }
        Ok(())
    })();
    let serial = devices.serial.as_mut().map_or(Ok(()), |device| {
        let plan = worker.selected.serial.as_ref().ok_or(ServiceFailure(
            HardwareOperation::Serial,
            GpioError::Unsupported,
        ))?;
        let active = (u32::from(worker.ptt_for(RemotePttSource::Serial, false)) * plan.ptt)
            | (u32::from(outputs.serial_encoder_active) * plan.encoder);
        device
            .service_outputs(active)
            .map(|_| ())
            .map_err(|e| ServiceFailure(HardwareOperation::Serial, e))
    });
    cm119.and(parallel).and(serial)
}

fn observe_cm119(
    outputs: &mut OutputState,
    snapshot: Option<(Cm119Inputs, Cm119Statistics)>,
    now: u64,
) {
    outputs.site[0].observe(
        snapshot
            .filter(|(input, _)| input.online)
            .map(|(input, _)| u32::from(input.gpio_input_mask)),
        now,
    );
    outputs.site[0].serviced(snapshot.is_some_and(|(input, _)| input.online));
}

fn collected_inputs(
    devices: &ServiceDevices,
    worker: &ServiceWorker,
    snapshot: Option<(Cm119Inputs, Cm119Statistics)>,
    parallel: Option<ParallelInputs>,
) -> Result<HardwareInputs, ServiceFailure> {
    // Missing CM119 observations represent absent signals, not successful device I/O.
    let (cm119, statistics) = snapshot.unwrap_or_default();
    let mut inputs = hardware_inputs(cm119, worker.parallel.as_ref(), parallel, statistics);
    if worker
        .ptt_control
        .get()
        .parallel_feedback(devices.cm119.is_some())
    {
        inputs.physical_ptt = false;
        if let Some((device, plan)) = devices.parallel.as_ref().zip(worker.parallel.as_ref()) {
            let statistics = device.statistics().map_err(|error| {
                ServiceFailure(HardwareOperation::ReadParallelStatistics, error)
            })?;
            inputs.physical_ptt =
                parallel_feedback(&statistics, plan, devices.ptt_inverted) == Some(true);
        }
    }
    Ok(inputs)
}

fn service_parallel_once(
    devices: &mut ServiceDevices,
    outputs: &mut OutputState,
    worker: &ServiceWorker,
    logical_ptt: bool,
) -> Result<Option<ParallelInputs>, ServiceFailure> {
    outputs.service_remote_radio(devices, logical_ptt)?;
    if let Some(plan) = worker.parallel.as_ref() {
        let device = devices
            .parallel
            .as_mut()
            .expect("a configured parallel plan owns a device");
        let output_mask =
            parallel_output(plan, outputs.parallel, logical_ptt, devices.ptt_inverted);
        let acquisition = device
            .publish_outputs(ParallelOutputs {
                output_mask,
                ..ParallelOutputs::default()
            })
            .map_err(|source| ServiceFailure(HardwareOperation::PublishParallel, source))
            .and_then(|()| {
                outputs.site[1].submitted(u32::from(output_mask));
                device
                    .service()
                    .map_err(|source| ServiceFailure(HardwareOperation::ServiceParallel, source))?;
                device
                    .inputs()
                    .map_err(|source| ServiceFailure(HardwareOperation::ReadParallel, source))
            });
        outputs.site[1].observe(
            acquisition
                .as_ref()
                .ok()
                .filter(|input| input.online)
                .map(|input| u32::from(input.status_mask) << 8),
            worker.now_ms(),
        );
        outputs.site[1].serviced(acquisition.as_ref().is_ok_and(|input| input.online));
        let inputs = acquisition?;
        let device_statistics = device
            .statistics()
            .map_err(|source| ServiceFailure(HardwareOperation::ReadParallelStatistics, source))?;
        worker.statistics.publish_parallel(device_statistics);
        Ok(Some(inputs))
    } else {
        Ok(None)
    }
}

fn service_native_once(
    devices: &mut ServiceDevices,
    outputs: &mut OutputState,
    worker: &ServiceWorker,
    logical_ptt: bool,
) -> Result<(), ServiceFailure> {
    service_native_with_rig(devices, outputs, worker, logical_ptt, None)
}

fn service_native_with_rig(
    devices: &mut ServiceDevices,
    outputs: &mut OutputState,
    worker: &ServiceWorker,
    logical_ptt: bool,
    rig: Option<&mut OrdinaryRig>,
) -> Result<(), ServiceFailure> {
    let acquired = Instant::now();
    // Indicator failures never prevent native input sampling or fail-safe PTT handling.
    let _ = outputs.service_clip_led(
        devices,
        worker.clip_led_mask,
        worker.state.receive_clip_events(),
    );
    let demand = logical_ptt && !devices.serial_interlocked;
    if worker.selected.ordinary_encoder.is_some() {
        outputs.set_encoder(demand && worker.state.remote_activity().ctcss_requested);
    }
    let snapshots = devices.cm119_snapshot();
    let snapshot = snapshots.as_ref().ok().copied().flatten();
    let mut failure = snapshots.err();
    observe_cm119(outputs, snapshot, worker.now_ms());
    let chip_ready =
        failure.is_none() && snapshot.is_none_or(|(input, stats)| input.online && stats.online);
    let parallel = service_parallel_once(
        devices,
        outputs,
        worker,
        chip_ready
            && !devices.serial_interlocked
            && worker.ptt_for(RemotePttSource::Parallel, demand),
    );
    let bank = parallel.as_ref().ok().copied().flatten();
    let bank_ready = parallel.is_ok() && bank.is_none_or(|p| p.online);
    if let Err(error) = parallel {
        failure.get_or_insert(error);
    }
    let active_chip = snapshot.filter(|(input, stats)| input.online && stats.online);
    let mut inputs = collected_inputs(devices, worker, active_chip, bank).unwrap_or_else(|error| {
        failure.get_or_insert(error);
        let (cm119, stats) = active_chip.unwrap_or_default();
        hardware_inputs(cm119, worker.parallel.as_ref(), bank, stats)
    });
    inputs.observe_inverted_cm119(
        worker.selected.inverted_cm119,
        active_chip.map(|(input, _)| [input.cor_active, input.ctcss_active]),
    );
    let healthy = chip_ready && bank_ready && failure.is_none();
    let allow_key = healthy && !devices.serial_interlocked;
    if let Some(device) = &devices.cm119 {
        let requested = Cm119Outputs {
            ptt_asserted: allow_key && worker.ptt_for(RemotePttSource::Usb, demand),
            gpio_output_mask: outputs.cm119,
        };
        if outputs.native_outputs != Some(requested) {
            match device.publish_outputs(requested) {
                Ok(()) => outputs.native_outputs = Some(requested),
                Err(source) => {
                    outputs.native_outputs = None;
                    failure.get_or_insert(ServiceFailure(HardwareOperation::PublishCm119, source));
                }
            }
        }
        if outputs.native_outputs == Some(requested) {
            outputs.site[0].submitted(u32::from(requested.gpio_output_mask));
        }
    }
    devices.sample_keyboard(worker, &mut inputs);
    let mut independent = false;
    if let Some((device, plan)) = devices.serial.as_mut().zip(worker.selected.serial.as_ref()) {
        let keyed =
            allow_key && failure.is_none() && worker.ptt_for(RemotePttSource::Serial, demand);
        let active = (u32::from(keyed) * plan.ptt)
            | (u32::from(allow_key && failure.is_none() && outputs.serial_encoder_active)
                * plan.encoder);
        let acquisition = worker.state.feedback_request();
        match device.service_outputs(active) {
            Ok((raw, levels)) => {
                devices.serial_interlocked = false;
                let sample = |pins: u32, inverted: bool| {
                    (pins != 0).then_some((raw ^ if inverted { pins } else { 0 }) & pins != 0)
                };
                inputs.serial_carrier = sample(plan.carrier, plan.carrier_inverted);
                inputs.serial_tone = sample(plan.tone, plan.tone_inverted);
                if plan.ptt != 0 {
                    independent = true;
                    inputs.physical_ptt = ((levels ^ plan.port.idle) & plan.ptt) == plan.ptt;
                    if let Some(mut request) = acquisition.filter(|_| {
                        failure.is_none() && !worker.state.remote_signals().ptt_selected
                    }) {
                        request.request_id = 0;
                        worker.state.publish_physical_feedback(
                            request,
                            Some(inputs.physical_ptt),
                            None,
                            false,
                        );
                    }
                }
            }
            Err(error) => {
                devices.serial_interlocked = true;
                failure.get_or_insert(ServiceFailure(HardwareOperation::Serial, error));
            }
        }
    }
    if failure.is_some()
        || rig.is_some()
        || matches!(worker.ptt_control.get(), PhysicalPttControl::Independent)
    {
        inputs.physical_ptt = false;
    }
    // Publish disconnects and independent healthy banks before any blocking CAT work.
    worker.state.publish_sampled_banks(
        inputs,
        acquired,
        active_chip.is_some(),
        bank.is_some_and(|sample| sample.online),
    );
    if let Some(failure) = failure {
        worker.state.publish_cat_key(None);
        return Err(failure);
    }
    if let Some(rig) = rig {
        independent = true;
        let keyed = allow_key && demand;
        let acquisition = worker.state.feedback_request();
        if !keyed {
            worker.state.publish_cat_key(None);
        }
        let fresh = rig.service(keyed, false).map_err(|_| {
            worker.state.publish_cat_key(None);
            ServiceFailure(HardwareOperation::HamlibPtt, GpioError::Io)
        })?;
        if fresh {
            worker.state.publish_cat_key(rig.confirmed_key());
            if let Some(request) = acquisition {
                worker
                    .state
                    .publish_physical_feedback(request, Some(keyed), Some(keyed), true);
            }
        }
    }
    if !independent {
        publish_gpio_feedback(devices, worker, snapshot);
    }
    worker
        .statistics
        .success(snapshot.map(|(_, statistics)| statistics));
    Ok(())
}

#[derive(Clone, Copy, Debug)]
struct ServiceFailure(HardwareOperation, GpioError);

/// Cached GPIO statistics certify completed service, never independent readback
/// or a freshly acquired electrical timestamp. Asynchronous adapter statistics
/// provide no request correlation, so the associated request identity is zero.
/// Call only after the existing synchronous service succeeded: cm119_snapshot
/// services before reading its snapshot; service_parallel_once does the same.
/// Online flags and write-attempt counters alone never establish this receipt.
fn publish_gpio_feedback(
    devices: &ServiceDevices,
    worker: &ServiceWorker,
    snapshot: Option<(Cm119Inputs, Cm119Statistics)>,
) {
    if worker.state.remote_signals().ptt_selected
        || matches!(worker.ptt_control.get(), PhysicalPttControl::Independent)
    {
        return;
    }
    let Some(mut request) = worker.state.feedback_request() else {
        worker.state.invalidate_physical_feedback();
        return;
    };
    request.request_id = 0;
    let serviced = if !worker
        .ptt_control
        .get()
        .parallel_feedback(devices.cm119.is_some())
    {
        snapshot
            .filter(|(input, statistics)| input.online && statistics.online)
            .map(|(_, statistics)| statistics.ptt_applied)
    } else {
        devices
            .parallel
            .as_ref()
            .zip(worker.parallel.as_ref())
            .and_then(|(device, plan)| {
                device.statistics().ok().and_then(|statistics| {
                    parallel_feedback(&statistics, plan, devices.ptt_inverted)
                })
            })
    };
    worker
        .state
        .publish_physical_feedback(request, serviced, None, false);
}

impl From<ServiceFailure> for HardwareStationError {
    fn from(failure: ServiceFailure) -> Self {
        Self::Gpio {
            operation: failure.0,
            source: failure.1,
        }
    }
}

fn parallel_feedback(
    statistics: &ParallelStatistics,
    plan: &ParallelPlan,
    inverted: bool,
) -> Option<bool> {
    let levels = statistics.applied_output_mask & plan.ptt_mask;
    (statistics.online && plan.ptt_mask != 0 && (levels == 0 || levels == plan.ptt_mask))
        .then_some((levels != 0) != inverted)
}

fn parallel_output(
    plan: &ParallelPlan,
    persistent: u8,
    logical_ptt: bool,
    ptt_inverted: bool,
) -> u8 {
    let mut output = persistent & !plan.ptt_mask;
    if logical_ptt != ptt_inverted {
        output |= plan.ptt_mask;
    }
    output
}

fn hardware_inputs(
    cm119: Cm119Inputs,
    parallel_plan: Option<&ParallelPlan>,
    parallel: Option<ParallelInputs>,
    statistics: Cm119Statistics,
) -> HardwareInputs {
    let parallel_online = parallel.filter(|inputs| inputs.online);
    HardwareInputs {
        carrier: cm119.online && cm119.cor_active,
        subaudible: cm119.online && cm119.ctcss_active,
        parallel_carrier: parallel_online
            .zip(parallel_plan)
            .is_some_and(|(inputs, plan)| {
                (inputs.status_mask ^ plan.inverted_input_mask) & plan.carrier_mask != 0
            }),
        parallel_subaudible: parallel_online
            .zip(parallel_plan)
            .is_some_and(|(inputs, plan)| {
                (inputs.status_mask ^ plan.inverted_input_mask) & plan.ctcss_mask != 0
            }),
        physical_ptt: statistics.online && statistics.ptt_applied,
        cm119_gpio_mask: if cm119.online {
            cm119.gpio_input_mask
        } else {
            0
        },
        parallel_input_mask: parallel_online.map_or(0, |inputs| inputs.status_mask),
        ..HardwareInputs::default()
    }
}

#[derive(Default)]
struct InputTracker {
    cm119: Option<u8>,
    parallel: Option<u8>,
}

impl InputTracker {
    fn publish(
        &mut self,
        cm119: Cm119Inputs,
        cm119_input_mask: u8,
        parallel: Option<ParallelInputs>,
        parallel_plan: Option<&ParallelPlan>,
        sender: &SyncSender<HardwareInputEvent>,
        statistics: &ServiceStatistics,
    ) {
        let cm119_active = if cm119.online {
            cm119.gpio_input_mask & cm119_input_mask
        } else {
            0
        };
        publish_changed_inputs(
            &mut self.cm119,
            cm119_active,
            cm119_input_mask,
            |index| HardwareInput::Cm119(GpioPin::new(index + 1).expect("GPIO index is bounded")),
            sender,
            statistics,
        );

        if let Some(plan) = parallel_plan {
            let active = parallel
                .filter(|value| value.online)
                .map_or(0, |value| value.status_mask & plan.input_mask);
            publish_changed_inputs(
                &mut self.parallel,
                active,
                plan.input_mask,
                parallel_input,
                sender,
                statistics,
            );
        }
    }
}

fn publish_changed_inputs(
    previous: &mut Option<u8>,
    active: u8,
    configured: u8,
    input: fn(u8) -> HardwareInput,
    sender: &SyncSender<HardwareInputEvent>,
    statistics: &ServiceStatistics,
) {
    let Some(old) = previous.replace(active) else {
        return;
    };
    let mut changed = (old ^ active) & configured;
    while changed != 0 {
        let index = changed.trailing_zeros() as u8;
        let bit = 1_u8 << index;
        let event = HardwareInputEvent {
            input: input(index),
            active: active & bit != 0,
        };
        if matches!(sender.try_send(event), Err(TrySendError::Full(_))) {
            statistics
                .dropped_input_events
                .fetch_add(1, Ordering::Relaxed);
        }
        changed &= !bit;
    }
}

fn parallel_input(index: u8) -> HardwareInput {
    HardwareInput::Parallel([0, 0, 0, 15, 13, 12, 10, 0][usize::from(index)])
}

struct ServiceStatistics {
    cycles: AtomicU64,
    failures: AtomicU64,
    last_failure: AtomicU8,
    cm119_input_reads: AtomicU64,
    cm119_output_applies: AtomicU64,
    cm119_errors: AtomicU64,
    cm119_ptt: AtomicBool,
    cm119_online: AtomicBool,
    cm119_last_error: AtomicI32,
    eeprom_reads: AtomicU64,
    eeprom_writes: AtomicU64,
    parallel_present: bool,
    parallel_input_reads: AtomicU64,
    parallel_output_applies: AtomicU64,
    parallel_errors: AtomicU64,
    parallel_online: AtomicBool,
    parallel_last_error: AtomicI32,
    parallel_applied_output: AtomicU8,
    dropped_input_events: AtomicU64,
}

impl ServiceStatistics {
    fn new(parallel_present: bool) -> Self {
        Self {
            cycles: AtomicU64::new(0),
            failures: AtomicU64::new(0),
            last_failure: AtomicU8::new(0),
            cm119_input_reads: AtomicU64::new(0),
            cm119_output_applies: AtomicU64::new(0),
            cm119_errors: AtomicU64::new(0),
            cm119_ptt: AtomicBool::new(false),
            cm119_online: AtomicBool::new(false),
            cm119_last_error: AtomicI32::new(0),
            eeprom_reads: AtomicU64::new(0),
            eeprom_writes: AtomicU64::new(0),
            parallel_present,
            parallel_input_reads: AtomicU64::new(0),
            parallel_output_applies: AtomicU64::new(0),
            parallel_errors: AtomicU64::new(0),
            parallel_online: AtomicBool::new(false),
            parallel_last_error: AtomicI32::new(0),
            parallel_applied_output: AtomicU8::new(0),
            dropped_input_events: AtomicU64::new(0),
        }
    }

    fn success(&self, value: Option<Cm119Statistics>) {
        self.cycles.fetch_add(1, Ordering::Relaxed);
        let Some(value) = value else {
            return;
        };
        self.cm119_input_reads
            .store(value.input_read_count, Ordering::Relaxed);
        self.cm119_output_applies
            .store(value.output_apply_count, Ordering::Relaxed);
        self.cm119_errors
            .store(value.usb_error_count, Ordering::Relaxed);
        self.cm119_ptt.store(value.ptt_applied, Ordering::Relaxed);
        self.cm119_online.store(value.online, Ordering::Relaxed);
        self.cm119_last_error
            .store(value.last_usb_error, Ordering::Relaxed);
        self.eeprom_reads
            .store(value.eeprom_read_count, Ordering::Relaxed);
        self.eeprom_writes
            .store(value.eeprom_write_count, Ordering::Relaxed);
    }

    fn publish_parallel(&self, value: ParallelStatistics) {
        self.parallel_input_reads
            .store(value.input_read_count, Ordering::Relaxed);
        self.parallel_output_applies
            .store(value.output_apply_count, Ordering::Relaxed);
        self.parallel_errors
            .store(value.io_error_count, Ordering::Relaxed);
        self.parallel_online.store(value.online, Ordering::Relaxed);
        self.parallel_last_error
            .store(value.last_io_error, Ordering::Relaxed);
        self.parallel_applied_output
            .store(value.applied_output_mask, Ordering::Relaxed);
    }

    fn failure(&self, failure: ServiceFailure) {
        let ServiceFailure(operation, _source) = failure;
        self.cycles.fetch_add(1, Ordering::Relaxed);
        self.failure_operation(operation);
    }

    fn failure_operation(&self, operation: HardwareOperation) {
        self.failures.fetch_add(1, Ordering::Relaxed);
        self.last_failure.store(operation as u8, Ordering::Relaxed);
    }

    fn snapshot(&self) -> HardwareServiceStatistics {
        HardwareServiceStatistics {
            service_cycles: self.cycles.load(Ordering::Relaxed),
            service_failures: self.failures.load(Ordering::Relaxed),
            last_failure: HardwareOperation::from_u8(self.last_failure.load(Ordering::Relaxed)),
            cm119: Cm119Statistics {
                input_read_count: self.cm119_input_reads.load(Ordering::Relaxed),
                output_apply_count: self.cm119_output_applies.load(Ordering::Relaxed),
                usb_error_count: self.cm119_errors.load(Ordering::Relaxed),
                ptt_applied: self.cm119_ptt.load(Ordering::Relaxed),
                online: self.cm119_online.load(Ordering::Relaxed),
                last_usb_error: self.cm119_last_error.load(Ordering::Relaxed),
                eeprom_read_count: self.eeprom_reads.load(Ordering::Relaxed),
                eeprom_write_count: self.eeprom_writes.load(Ordering::Relaxed),
            },
            parallel: self.parallel_present.then(|| ParallelStatistics {
                input_read_count: self.parallel_input_reads.load(Ordering::Relaxed),
                output_apply_count: self.parallel_output_applies.load(Ordering::Relaxed),
                io_error_count: self.parallel_errors.load(Ordering::Relaxed),
                online: self.parallel_online.load(Ordering::Relaxed),
                last_io_error: self.parallel_last_error.load(Ordering::Relaxed),
                applied_output_mask: self.parallel_applied_output.load(Ordering::Relaxed),
            }),
            dropped_input_events: self.dropped_input_events.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
#[path = "tests/hardware_host_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/hardware_site_tests.rs"]
mod site_tests;
