//! Regression coverage at the typed preparation descriptor boundary.
use super::*;

struct Owner(*mut c_void);
impl Drop for Owner {
    fn drop(&mut self) {
        // SAFETY: successful preparation transfers this unique live owner.
        unsafe { crate::native_configuration::destroy(self.0) }
    }
}
impl Owner {
    fn same(&self, other: &Self) -> bool {
        let mut result = 2;
        assert_eq!(
            // SAFETY: both owners and the writable result stay live throughout this call.
            unsafe { (crate::preparation::descriptor().equal)(self.0, other.0, &mut result) },
            0
        );
        result == 1
    }
}

fn prepare(
    raw: &RawSessionConfig,
    dto: &[u8],
    configure: impl FnOnce(&mut UrpNativeStationConfig),
) -> Result<Owner, (c_int, String)> {
    prepare_with(
        crate::usbradioplus_preparation_descriptor(),
        raw,
        dto,
        configure,
    )
}

fn prepare_with(
    descriptor: *const crate::UrpPreparationDescriptor,
    raw: &RawSessionConfig,
    dto: &[u8],
    configure: impl FnOnce(&mut UrpNativeStationConfig),
) -> Result<Owner, (c_int, String)> {
    unsafe extern "C" fn diagnostic(context: *mut c_void, field: *const u8, length: u32) {
        // SAFETY: prepare lends the field and this caller retains its exclusive string.
        unsafe { *context.cast::<String>() = crate::native::text(field, length).unwrap() };
    }
    let mut field = String::new();
    let mut station = request(raw);
    station.receive_graph_length = 0;
    station.transmit_graph_length = 0;
    configure(&mut station);
    let args = crate::preparation::UrpTypedPreparation {
        struct_size: size_of::<crate::preparation::UrpTypedPreparation>() as u32,
        abi_version: 1,
        station: &station,
        settings: dto.as_ptr(),
        settings_length: dto.len() as u32,
    };
    let mut owner = ptr::null_mut();
    // SAFETY: the readable template and all borrowed spans stay live until return.
    let status = unsafe {
        ((*descriptor).prepare)(
            &args,
            Some(diagnostic),
            ptr::from_mut(&mut field).cast(),
            &mut owner,
        )
    };
    if status == 0 {
        assert!(!owner.is_null());
        Ok(Owner(owner))
    } else {
        assert!(owner.is_null());
        Err((status, field))
    }
}

fn standalone_radio() -> RawSessionConfig {
    let mut raw = radio();
    raw.receive.vad_external_delay = 1;
    raw
}

#[link(name = "rptadvradio")]
unsafe extern "C" {
    fn rptadv_radio_descriptor() -> *const c_void;
}

#[test]
fn prepared_station_keeps_the_configured_tx_settle_grace() {
    let mut raw = standalone_radio();
    raw.transmit.tx_settle_time_ms = 500;
    let default = prepare(&raw, b"{}", |_| {}).unwrap();
    for grace_ms in [0, 7_500] {
        raw.tx_settle_grace_ms = grace_ms;
        let custom = prepare(&raw, b"{}", |_| {}).unwrap();
        assert!(!default.same(&custom));
        // SAFETY: the live preparation owns the typed request until `custom` is dropped.
        let prepared = unsafe { crate::native_configuration::prepared(custom.0) }.unwrap();
        assert_eq!(prepared.radio.tx_settle_grace_ms, grace_ms);
        let rebuilt =
            usbradioplus_station::native_radio_session_config(&prepared.configuration, 2, 960)
                .unwrap();
        assert_eq!(rebuilt.tx_settle_grace_ms, grace_ms);
    }
}

#[test]
fn inactive_vox_controls_are_canonical_before_real_software_radio_admission() {
    let raw = standalone_radio();
    let plain = prepare(&raw, b"{}", |_| {}).unwrap();
    let mut legacy = raw;
    legacy.receive.vox_threshold = i32::MAX;
    legacy.receive.vox_hang_ms = -1;
    let candidate = prepare(&legacy, b"{}", |_| {}).unwrap();
    assert!(plain.same(&candidate));
    // SAFETY: the test retains the candidate and the linked immutable provider throughout preparation.
    let (radio, provider) = unsafe {
        (
            &crate::native_configuration::prepared(candidate.0)
                .unwrap()
                .radio,
            usbradioplus_radio::RadioProvider::from_raw_descriptor(rptadv_radio_descriptor())
                .unwrap(),
        )
    };
    provider
        .prepare(radio, usbradioplus_radio::SessionPorts::default())
        .unwrap();
}

#[test]
fn native_delay_and_retired_cpu_overrides_never_reach_radio_owner() {
    for (external, frames, rx_cpu, tx_cpu, controller) in [
        (1, 1, 0, 0, 1),
        (0, 48000, 0, 0, 1),
        (0, 0, 0, 0, 1),
        (1, 0, 1, 0, 1),
        (1, 0, 0, 1, 1),
        (1, 0, 0, 0, 0),
    ] {
        let mut raw = standalone_radio();
        raw.qualification.advanced_transport = controller;
        raw.receive.vad_external_delay = external;
        raw.receive.native_squelch_delay_frames = frames;
        raw.receive.cpu_saver_enabled = rx_cpu;
        raw.transmit.cpu_saver_enabled = tx_cpu;
        assert!(
            prepare(&raw, b"{}", |_| {}).is_err(),
            "{external}/{frames}/{rx_cpu}/{tx_cpu}"
        );
    }
}
#[test]
fn explicit_local_profile_overrides_fallback_gain_in_equality() {
    for (dto, equal) in [
        (br#"{"local":{"output_gain_db":-2}}"#.as_slice(), true),
        (b"{}".as_slice(), false),
    ] {
        let raw = standalone_radio();
        let a = prepare(&raw, dto, |r| r.receive_output_gain_db = 0).unwrap();
        let b = prepare(&raw, dto, |r| r.receive_output_gain_db = -10).unwrap();
        assert_eq!(a.same(&b), equal);
    }
}
#[test]
fn exact_selector_uses_the_resolved_topology_identity() {
    let raw = standalone_radio();
    let dto = br#"{"station":{"gpio_usb_port_path":"1-5"}}"#;
    let topology = prepare(&raw, dto, |r| r.device_selection = 0).unwrap();
    let named = prepare(&raw, dto, |r| {
        r.device_selection = 0;
        r.device_identifier = b"1-5".as_ptr();
        r.device_identifier_length = 3;
    })
    .unwrap();
    assert!(topology.same(&named));
    assert!(prepare(&raw, b"{}", |r| r.device_selection = 0).is_err());
}
#[test]
fn present_role_scalars_and_groups_reject_null() {
    let raw = standalone_radio();
    for dto in [
        br#"{"local":{"enabled":null}}"#.as_slice(),
        br#"{"local":{"input_gain_db":null}}"#,
        br#"{"link":{"receive":{"bandpass_enabled":null}}}"#,
        br#"{"voice_telemetry":{"compressor":null}}"#,
        br#"{"station":{"channel_enabled":null}}"#,
    ] {
        assert!(
            prepare(&raw, dto, |_| {}).is_err(),
            "{}",
            std::str::from_utf8(dto).unwrap()
        );
    }
    prepare(
        &raw,
        br#"{"local":{},"station":{"parallel_port":{"input_assignments":[null,null,null,null]}}}"#,
        |_| {},
    )
    .unwrap();
}

#[path = "physical_inputs.rs"]
mod physical_inputs;
#[path = "radio_bounds.rs"]
mod radio_bounds;
#[path = "settings_bounds.rs"]
mod settings_bounds;

#[test]
fn physical_preparation_keeps_legacy_api_and_operating_policy_independent() {
    let raw = standalone_radio();
    let table = crate::usbradioplus_physical_preparation_descriptor();
    let configure = |station: &mut UrpNativeStationConfig| {
        station.device_selection = 0;
        station.device_identifier = b"hw:3,0".as_ptr();
        station.device_identifier_length = 6;
    };
    let settings = br#"{"physical":{"ordinary":{"audio_source":"alsa","ptt_source":"parallel"},"parallel_carrier_inverted":false,"parallel_ctcss_inverted":false},"station":{"parallel_port":{"output_assignments":["push_to_talk",null,null,null,null,null,null,null]}}}"#;
    assert!(prepare(&raw, settings, configure).is_err());
    assert!(prepare_with(table, &raw, b"{}", configure).is_err());
    let owner = prepare_with(table, &raw, settings, configure).unwrap();
    // SAFETY: this unique immutable owner stays alive through the borrow.
    let request = unsafe { crate::native_configuration::prepared(owner.0).unwrap() };
    assert!(request.remote.is_none());
    assert!(request.hardware.cm119.is_none());
    assert_eq!(
        request.hardware.ordinary_ptt,
        usbradioplus_station::OrdinaryPtt::Parallel
    );
    assert!(prepare_with(table, &raw, settings, |_| {}).is_err());
    assert!(
        prepare_with(table, &raw, settings, |s| {
            configure(s);
            s.hardware_gain_mask = 1;
        })
        .is_err()
    );
    for name in [
        "hw:7",
        "hw:07,0",
        "default",
        "plughw:7,0",
        "hw:+7,0",
        "hw:7,",
        "hw:4294967296",
    ] {
        let candidate = prepare_with(table, &raw, settings, |s| {
            configure(s);
            s.device_identifier = name.as_ptr();
            s.device_identifier_length = name.len() as u32;
        });
        assert_eq!(
            candidate.is_ok(),
            matches!(name, "hw:7" | "hw:07,0"),
            "{name}"
        );
    }
    let mut conflicting = raw;
    conflicting.qualification.carrier_source = 4;
    assert!(prepare_with(table, &conflicting, settings, configure).is_err());
}

#[test]
fn physical_descriptor_checks_request_size_version_and_initializes_failures() {
    let table = crate::usbradioplus_physical_preparation_descriptor();
    for (size, version) in [(0, 1), (size_of::<crate::UrpTypedPreparation>() as u32, 2)] {
        let args = crate::UrpTypedPreparation {
            struct_size: size,
            abi_version: version,
            station: ptr::null(),
            settings: ptr::null(),
            settings_length: 0,
        };
        let mut output = ptr::dangling_mut::<c_void>();
        // SAFETY: a readable header and exclusive output are supplied; the rejected record has no spans.
        let status = unsafe { ((*table).prepare)(&args, None, ptr::null_mut(), &mut output) };
        assert_ne!(status, 0);
        assert!(output.is_null());
    }
}

#[test]
fn physical_chip_polarity_updates_on_one_stream_and_requires_fresh_input() {
    use std::time::{Duration, Instant};
    use usbradioplus_station::HardwareInputs;

    struct Running(*mut c_void);
    impl Drop for Running {
        fn drop(&mut self) {
            // SAFETY: this fixture owns the station until its callbacks have stopped.
            unsafe { crate::native::destroy(self.0) };
            fixture::periodic_audio(false);
            fixture::exclusive_audio(false);
        }
    }
    let _guard = PROVIDER_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    fixture::clear_failure();
    let settings = br#"{"physical":{"ordinary":{"audio_source":"cm119","ptt_source":"usb"},"parallel_carrier_inverted":false,"parallel_ctcss_inverted":false}}"#;
    let descriptor = crate::usbradioplus_physical_preparation_descriptor();
    for (normal, inverted) in [((3, 0), (4, 0)), ((8, 1), (8, 2))] {
        let prepare = |(carrier, tone)| {
            let mut raw = standalone_radio();
            raw.qualification.carrier_source = carrier;
            raw.qualification.subaudible_source = tone;
            prepare_with(descriptor, &raw, settings, |_| {}).unwrap()
        };
        let saved = prepare(normal);
        let alternate = prepare(inverted);
        let callbacks = direct_callbacks();
        let providers = UrpAstProviderManifest {
            // SAFETY: the linked radio DSO retains its immutable descriptor for the process lifetime.
            radio: unsafe { rptadv_radio_descriptor() },
            ..fixture::manifest()
        };
        let mut args = UrpNativeCreateArgs {
            struct_size: size_of::<UrpNativeCreateArgs>() as u32,
            abi_version: 1,
            config: ptr::null(),
            providers: &providers,
            callbacks: &callbacks,
            generation_id: 1,
            maximum_frames: 960,
        };
        let mut handle = ptr::null_mut();
        fixture::exclusive_audio(true);
        fixture::periodic_audio(true);
        // SAFETY: this fixture owns all physical preparations, callbacks and native handle.
        let (running, state) = unsafe {
            assert_eq!(((*descriptor).create)(saved.0, &args, &mut handle), 0);
            let running = Running(handle);
            // Isolate acquisition timing from the device-control thread.
            (running, crate::native::start_fixture_audio(handle))
        };
        let check = |expected: bool, phase| {
            let initial = state.callback_statistics().receive_calls;
            let deadline = Instant::now() + Duration::from_secs(2);
            while state.callback_statistics().receive_calls < initial + 2 {
                assert!(Instant::now() < deadline, "RX callback missing at {phase}");
                std::thread::yield_now();
            }
            assert_eq!(
                state.remote_activity().local_receiving,
                expected,
                "{normal:?}: {phase}"
            );
        };
        let publish = |level, online| {
            let pins = HardwareInputs {
                carrier: level,
                subaudible: level,
                ..Default::default()
            };
            state.publish_sampled_banks(pins, Instant::now(), online, true);
        };
        let mut update = |owner: &Owner| {
            let mut token = ptr::null_mut();
            args.generation_id += 1;
            // SAFETY: the station and matched preparations remain owned across all callbacks.
            unsafe {
                assert_eq!(
                    ((*descriptor).prepare_update)(running.0, owner.0, &args, &mut token),
                    0
                );
                assert_eq!(crate::native::begin_update(running.0, token), 0);
                crate::native::destroy_update(token);
                wait_for_native_update(|| crate::native::accept_update(running.0));
                wait_for_native_update(|| crate::native::finish_update(running.0, 1));
            }
        };
        check(false, "cold normal");
        update(&alternate);
        check(false, "cold inverted");
        publish(false, true);
        check(true, "fresh low inverted");
        std::thread::sleep(Duration::from_millis(125));
        check(false, "expired low inverted");
        publish(false, false);
        check(false, "chip offline, parallel online");
        publish(true, true);
        check(false, "fresh high inverted");
        update(&saved);
        publish(true, true);
        check(true, "fresh high restored normal");
        publish(false, true);
        check(false, "fresh low restored normal");
        if normal == (3, 0) {
            let dsp = prepare((1, 0));
            update(&dsp);
            update(&alternate);
            publish(true, true);
            check(false, "DSP to active-low USB on a high pin");
            update(&dsp);
            update(&saved);
            publish(true, true);
            check(true, "DSP to active-high USB on a high pin");
        }
        assert_eq!(fixture::audio_lifecycle(), (1, 0));
    }
}

#[test]
fn station_binding_copies_the_matched_owned_physical_request() {
    let raw = standalone_radio();
    let settings = br#"{"physical":{"ordinary":{"audio_source":"alsa","ptt_source":"parallel"},"parallel_carrier_inverted":false,"parallel_ctcss_inverted":false},"station":{"parallel_port":{"output_assignments":["push_to_talk",null,null,null,null,null,null,null]}}}"#;
    let original = prepare_with(
        crate::usbradioplus_physical_preparation_descriptor(),
        &raw,
        settings,
        |request| {
            request.device_selection = 0;
            request.device_identifier = b"hw:3,0".as_ptr();
            request.device_identifier_length = 6;
        },
    )
    .unwrap();
    let product = crate::usbradioplus_product_descriptor_v1();
    let get = crate::usbradioplus_station_ownership_descriptor();
    // SAFETY: the static getter retains its complete immutable descriptor for the process.
    let ops = unsafe { &*get };
    let ordinary = prepare_with(
        crate::usbradioplus_preparation_descriptor(),
        &raw,
        b"{}",
        |_| {},
    )
    .unwrap();
    assert!(ordinary.same(&ordinary));
    // SAFETY: the old getter returned this live owner from the same matched DSO.
    assert!(unsafe { crate::native_configuration::typed_request(ordinary.0) }.is_err());
    let mut copied = ptr::dangling_mut();
    assert_ne!(
        // SAFETY: ordinary is a live released preparation from exactly the same product.
        unsafe { (ops.copy_prepared)(product, ordinary.0, &mut copied) },
        0
    );
    assert!(copied.is_null());
    copied = ptr::dangling_mut();
    assert_ne!(
        // SAFETY: the original owner is live, while the null product identity must be rejected.
        unsafe { (ops.copy_prepared)(ptr::null(), original.0, &mut copied) },
        0
    );
    assert!(copied.is_null());
    assert_eq!(
        // SAFETY: the owner and the actual product descriptor are from the same loaded module.
        unsafe { (ops.copy_prepared)(product, original.0, &mut copied) },
        0
    );
    let copy = Owner(copied);
    // SAFETY: the successful physical clone is retained by its unique owner.
    assert!(unsafe { crate::native_configuration::typed_request(copy.0) }.is_ok());
    assert!(original.same(&copy));
    drop(original);
    assert!(copy.same(&copy));
}

#[test]
fn station_reservation_rejects_invalid_requests_without_claiming_the_port() {
    let _guard = PROVIDER_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    fixture::clear_failure();
    let raw = standalone_radio();
    let product = crate::usbradioplus_product_descriptor_v1();
    let settings = br#"{"physical":{"ordinary":{"audio_source":"alsa","ptt_source":"parallel"},"parallel_carrier_inverted":false,"parallel_ctcss_inverted":false},"station":{"parallel_port":{"output_assignments":["push_to_talk",null,null,null,null,null,null,null]}}}"#;
    let physical = prepare_with(
        crate::usbradioplus_physical_preparation_descriptor(),
        &raw,
        settings,
        speaker_card,
    )
    .unwrap();
    let generic = prepare(&raw, b"{}", |_| {}).unwrap();
    let call = RefCell::new(Calls::default());
    let driver = create_driver(&call, b"[usb]\n");
    let station = crate::station_ownership::UrpBoundStationRequest {
        struct_size: size_of::<crate::station_ownership::UrpBoundStationRequest>() as u32,
        abi_version: 1,
        port_uuid: [43; 16],
        candidate_identity: 12,
        product,
        prepared: physical.0,
    };
    let mut args = reserve_args(URP_AST_TRANSPORT_RPT_ADVANCED);
    let mut channel = ptr::null_mut();
    // SAFETY: only this test can mutate its driver, request owners and channel storage.
    unsafe {
        let ops = &*crate::usbradioplus_station_ownership_descriptor();
        let reserve = ops.channel_reserve;
        #[repr(align(8))]
        struct Short(u32);
        let short = Short(4);
        for (invalid, expected) in [
            (ptr::null(), URP_AST_INVALID_ARGUMENT),
            (ptr::without_provenance(1), URP_AST_INVALID_ARGUMENT),
            (ptr::from_ref(&short.0).cast(), URP_AST_INCOMPATIBLE_ABI),
        ] {
            assert_eq!(reserve(driver, invalid, &args, &mut channel), expected);
            assert!(channel.is_null());
        }
        for invalid in [
            crate::station_ownership::UrpBoundStationRequest {
                abi_version: 2,
                ..station
            },
            crate::station_ownership::UrpBoundStationRequest {
                product: ptr::null(),
                ..station
            },
            crate::station_ownership::UrpBoundStationRequest {
                candidate_identity: 0,
                ..station
            },
        ] {
            assert_eq!(
                reserve(driver, &invalid, &args, &mut channel),
                URP_AST_INCOMPATIBLE_ABI
            );
            assert!(channel.is_null());
        }
        let invalid = crate::station_ownership::UrpBoundStationRequest {
            prepared: generic.0,
            ..station
        };
        assert_ne!(reserve(driver, &invalid, &args, &mut channel), 0);
        assert!(channel.is_null());
        assert_eq!(
            reserve(driver, &station, &args, &mut channel),
            URP_AST_INVALID_ARGUMENT
        );
        args.channel_context = ptr::from_ref(&call).cast_mut().cast();
        args.transport = URP_AST_TRANSPORT_APP_RPT;
        assert_eq!(
            reserve(driver, &station, &args, &mut channel),
            URP_AST_INVALID_ARGUMENT
        );
        args.transport = URP_AST_TRANSPORT_RPT_ADVANCED;
        let generation = &crate::driver_ref(driver).unwrap().0.station_generation;
        generation.store(u64::MAX, Ordering::Relaxed);
        assert_eq!(
            reserve(driver, &station, &args, &mut channel),
            URP_AST_INTERNAL_FAILURE
        );
        assert!(channel.is_null());
        generation.store(1, Ordering::Relaxed);
        assert_eq!(reserve(driver, &station, &args, &mut channel), 0);
        channel_destroy(channel);
        driver_destroy(driver);
    }
}

#[test]
fn a_typed_station_retains_eeprom_tuning_when_the_next_preparation_is_cancelled() {
    struct GraphDelay;
    impl Drop for GraphDelay {
        fn drop(&mut self) {
            fixture::delay_graph_preparation(0);
        }
    }
    let _guard = PROVIDER_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    fixture::clear_failure();
    let settings = br#"{"physical":{"ordinary":{"audio_source":"cm119","ptt_source":"usb"},"parallel_carrier_inverted":false,"parallel_ctcss_inverted":false},"station":{"eeprom_enabled":true}}"#;
    let descriptor = crate::usbradioplus_physical_preparation_descriptor();
    let mut raw = standalone_radio();
    raw.qualification.carrier_source = 4;
    let initial = prepare_with(descriptor, &raw, settings, |_| {}).unwrap();
    let mut updated_radio = raw;
    updated_radio.receive.vad_mode = 2;
    let update = prepare_with(descriptor, &updated_radio, settings, |_| {}).unwrap();
    const EEPROM_SQUELCH: u16 = 654;
    const SQUELCH_OPEN_LEVEL: u32 = (999 - EEPROM_SQUELCH as u32) * 32767 / 1000;
    updated_radio.receive.squelch_open_level = SQUELCH_OPEN_LEVEL;
    let explicit_squelch = prepare_with(descriptor, &updated_radio, settings, |_| {}).unwrap();
    let station = crate::station_ownership::UrpBoundStationRequest {
        struct_size: size_of::<crate::station_ownership::UrpBoundStationRequest>() as u32,
        abi_version: 1,
        port_uuid: [87; 16],
        candidate_identity: 1,
        product: crate::usbradioplus_product_descriptor_v1(),
        prepared: initial.0,
    };
    let call = RefCell::new(Calls::default());
    let mut args = reserve_args(URP_AST_TRANSPORT_RPT_ADVANCED);
    args.channel_context = ptr::from_ref(&call).cast_mut().cast();
    let driver = create_driver(&call, b"[usb]\n");
    let mut channel = ptr::null_mut();
    // SAFETY: this test is the sole taskprocessor and retains each owner until destruction.
    unsafe {
        let ops = &*crate::usbradioplus_station_ownership_descriptor();
        assert_eq!(
            (ops.channel_reserve)(driver, &station, &args, &mut channel),
            0
        );
        let (_, control) = crate::channel_control(channel).unwrap();
        let plan = &control.media.as_ref().unwrap().plan;
        assert_eq!(
            plan.configuration().station.receive.squelch_level,
            EEPROM_SQUELCH
        );
        assert_eq!(plan.radio().receive.squelch_open_level, SQUELCH_OPEN_LEVEL);
        assert_eq!(channel_start(channel), 0);

        let foreign = crate::station_ownership::UrpBoundStationRequest {
            port_uuid: [88; 16],
            ..station
        };
        assert_eq!(
            (ops.channel_stage)(channel, &foreign),
            URP_AST_INVALID_ARGUMENT
        );

        fixture::delay_graph_preparation(200);
        let _delay = GraphDelay;
        for (identity, candidate) in [(2, &update), (3, &explicit_squelch)] {
            let next = crate::station_ownership::UrpBoundStationRequest {
                candidate_identity: identity,
                prepared: candidate.0,
                ..station
            };
            assert_eq!((ops.channel_stage)(channel, &next), 2);
            assert_eq!((ops.channel_stage)(channel, &next), 2);
            assert_eq!((ops.channel_finish)(channel, 0), 2);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            loop {
                let status = (ops.channel_finish)(channel, 0);
                if status != 2 {
                    assert_eq!(status, 0);
                    break;
                }
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
        let (_, control) = crate::channel_control(channel).unwrap();
        let hardware = control.hardware.as_ref().unwrap();
        assert_eq!(
            hardware.configuration().station.receive.squelch_level,
            EEPROM_SQUELCH
        );
        assert_eq!(channel_stop(channel), 0);
        channel_destroy(channel);
        driver_destroy(driver);
    }
}

#[test]
fn raw_alsa_typed_native_vad_update_and_reverse_preserve_audio_without_mixer_access() {
    let _guard = PROVIDER_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    fixture::clear_failure();
    fixture::exclusive_audio(true);
    fixture::periodic_audio(true);
    let settings = br#"{"physical":{"ordinary":{"audio_source":"alsa","ptt_source":"parallel"},"parallel_carrier_inverted":false,"parallel_ctcss_inverted":false},"station":{"parallel_port":{"output_assignments":["push_to_talk",null,null,null,null,null,null,null]}}}"#;
    let descriptor = crate::usbradioplus_physical_preparation_descriptor();
    let prepare = |mode| {
        let mut raw = standalone_radio();
        raw.receive.vad_mode = mode;
        raw.qualification.carrier_source = 5;
        prepare_with(descriptor, &raw, settings, |station| {
            station.device_selection = 0;
            station.device_identifier = b"hw:3,0".as_ptr();
            station.device_identifier_length = 6;
        })
        .unwrap()
    };
    let initial = prepare(0);
    let next = prepare(2);
    let providers = fixture::manifest();
    let callbacks = direct_callbacks();
    let mut args = UrpNativeCreateArgs {
        struct_size: size_of::<UrpNativeCreateArgs>() as u32,
        abi_version: 1,
        config: ptr::null(),
        providers: &providers,
        callbacks: &callbacks,
        generation_id: 2,
        maximum_frames: 960,
    };
    let mixer_count = fixture::mixer_discoveries();
    let mut handle = ptr::null_mut();
    let poll = |op: &mut dyn FnMut() -> i32| {
        let limit = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            let code = op();
            if code != 1 {
                return code;
            }
            assert!(std::time::Instant::now() < limit);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    };
    // SAFETY: this test serializes the matched owner and retains fake providers, callbacks and physical preparations.
    unsafe {
        let physical = &*descriptor;
        assert_eq!((physical.create)(initial.0, &args, &mut handle), 0);
        assert_eq!(crate::native::start(handle), 0);
        let streams = fixture::audio_lifecycle();
        assert_eq!(streams, (1, 0));
        for owner in [&next, &initial] {
            args.generation_id += 1;
            let mut update = ptr::null_mut();
            assert_eq!(
                (physical.prepare_update)(handle, owner.0, &args, &mut update),
                0
            );
            assert_eq!(crate::native::begin_update(handle, update), 0);
            assert_eq!(poll(&mut || crate::native::accept_update(handle)), 0);
            assert_eq!(poll(&mut || crate::native::finish_update(handle, 1)), 0);
            crate::native::destroy_update(update);
        }
        assert_eq!(fixture::audio_lifecycle(), streams);
        assert_eq!(fixture::mixer_discoveries(), mixer_count);
        assert_eq!(crate::native::stop(handle), 0);
        crate::native::destroy(handle);
    }
    fixture::periodic_audio(false);
    fixture::exclusive_audio(false);
}

// Keep these inputs on the same physical preparation entry point as the controller.
fn speaker_card(station: &mut UrpNativeStationConfig) {
    station.device_selection = 0;
    station.device_identifier = b"hw:3,0".as_ptr();
    station.device_identifier_length = 6;
}

#[test]
fn keyboard_carrier_is_accepted_but_an_independent_keyboard_transmit_request_is_rejected() {
    let mut raw = standalone_radio();
    raw.qualification.carrier_source = 7;
    let descriptor = crate::usbradioplus_physical_preparation_descriptor();
    let settings = |with_manual| {
        let mut keyboard = serde_json::json!({"device":"/fixture/keys","carrier":42});
        if with_manual {
            keyboard["manual"] = serde_json::json!(57);
        }
        serde_json::to_vec(&serde_json::json!({"physical":{
            "ordinary":{"audio_source":"cm119","ptt_source":"usb"},
            "keyboard":keyboard,"parallel_carrier_inverted":false,"parallel_ctcss_inverted":false
        }}))
        .unwrap()
    };
    let carrier = prepare_with(descriptor, &raw, &settings(false), |_| {}).unwrap();
    // SAFETY: the immutable prepared owner outlives this borrow.
    let request = unsafe { crate::native_configuration::prepared(carrier.0).unwrap() };
    assert_eq!(
        request.hardware.ordinary_ptt,
        usbradioplus_station::OrdinaryPtt::Usb
    );
    assert!(
        prepare_with(descriptor, &raw, &settings(true), |_| {}).is_err(),
        "a physical keyboard may supply carrier but cannot request transmit"
    );
}

#[test]
fn actuator_free_keyboard_and_gpio_microphones_supply_only_qualified_carrier() {
    use usbradioplus_radio::{RadioProvider, SessionPorts};
    use usbradioplus_station::{HardwareInputs, SharedHardwareState};
    let descriptor = crate::usbradioplus_physical_preparation_descriptor();
    for keyboard in [true, false] {
        let mut raw = standalone_radio();
        raw.qualification.carrier_source = if keyboard { 7 } else { 4 };
        // A held switch must still satisfy a separately configured subaudible input.
        raw.qualification.subaudible_source = 4;
        let mut settings = serde_json::json!({"physical":{
            "ordinary":{"audio_source":if keyboard { "alsa" } else { "cm119" }},
            "parallel_carrier_inverted":false,"parallel_ctcss_inverted":false
        },"station":{"parallel_port":{"input_assignments":["ctcss",null,null,null]}}});
        if keyboard {
            settings["physical"]["keyboard"] =
                serde_json::json!({"device":"/fixture/keys","carrier":42});
        }
        let owner = prepare_with(
            descriptor,
            &raw,
            &serde_json::to_vec(&settings).unwrap(),
            |station| {
                if keyboard {
                    speaker_card(station);
                }
            },
        )
        .expect("an RX switch must not require a physical transmitter");
        // SAFETY: both the owner and linked radio descriptor outlive these synchronous calls.
        let (request, provider) = unsafe {
            (
                crate::native_configuration::prepared(owner.0).unwrap(),
                RadioProvider::from_raw_descriptor(rptadv_radio_descriptor()).unwrap(),
            )
        };
        assert_eq!(request.hardware.cm119.is_some(), !keyboard);
        if !keyboard {
            let selected = usbradioplus_audio::SelectedDevice {
                interface_path: Some("3-1:1.0".into()),
                serial: None,
                alsa_card_index: 3,
                input_device_index: 0,
                output_device_index: 0,
                input_channels: usbradioplus_audio::ChannelCount::Stereo,
                output_channels: usbradioplus_audio::ChannelCount::Stereo,
            };
            let plan = request.hardware.select(&selected, 960).unwrap();
            assert!(
                plan.cm119.unwrap().disable_ptt,
                "GPIO remains an input on the speaker station"
            );
        }
        let (mut rx, _, _) = provider
            .prepare(&request.radio, SessionPorts::default())
            .unwrap()
            .split();
        let state = SharedHardwareState::default();
        for (held, tone, expected) in [
            (false, true, false),
            (true, false, false),
            (true, true, true),
            (false, true, false),
        ] {
            let mut inputs = HardwareInputs {
                parallel_subaudible: tone,
                ..Default::default()
            };
            if keyboard {
                inputs.keyboard_carrier = Some(held);
            } else {
                inputs.carrier = !held;
            }
            state.publish_sampled_inputs(inputs, std::time::Instant::now());
            let result = rx
                .process(&[0.25; 1920], &mut [0.; 960], state.receive_controls())
                .unwrap();
            assert_eq!(
                result.receiver_keyed, expected,
                "keyboard={keyboard} held={held} tone={tone}"
            );
            assert!(!state.inputs().physical_ptt);
        }
    }
}

#[test]
fn always_on_speaker_renders_selected_programme_with_the_rf_key_idle() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static PROGRAMME: AtomicBool = AtomicBool::new(false);
    unsafe extern "C" fn selected_programme(
        _: *mut c_void,
        mono: *mut f32,
        frames: u32,
        keyed: *mut u32,
        ctcss: *mut u32,
    ) -> c_int {
        // SAFETY: the native direct callback lends a writable mono frame and both output flags.
        unsafe {
            *keyed = 0;
            *ctcss = 0;
            for (i, sample) in std::slice::from_raw_parts_mut(mono, frames as usize)
                .iter_mut()
                .enumerate()
            {
                *sample = if !PROGRAMME.load(Ordering::Relaxed) {
                    0.0
                } else if i % 48 < 24 {
                    0.25
                } else {
                    -0.25
                };
            }
        }
        0
    }
    let _guard = PROVIDER_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut raw = standalone_radio();
    raw.transmit.tx_settle_time_ms = 500;
    let descriptor = crate::usbradioplus_physical_preparation_descriptor();
    let settings = br#"{"physical":{"ordinary":{"audio_source":"alsa"},"parallel_carrier_inverted":false,"parallel_ctcss_inverted":false}}"#;
    let owner = prepare_with(descriptor, &raw, settings, speaker_card)
        .expect("an exact ALSA speaker must prepare without an RF actuator");
    // SAFETY: the immutable typed owner retains the request.
    let request = unsafe { crate::native_configuration::prepared(owner.0).unwrap() };
    assert!(
        request.hardware.cm119.is_none()
            && request.hardware.serial.is_none()
            && request.hardware.hamlib_ptt.is_none()
    );
    assert_eq!(request.radio.transmit.settle_time_milliseconds, 0);
    fixture::clear_failure();
    fixture::exclusive_audio(true);
    fixture::periodic_audio(true);
    fixture::reset_ptt_drops();
    PROGRAMME.store(true, Ordering::Release);
    let mut providers = fixture::manifest();
    // SAFETY: this is the linked radio descriptor, retained for the entire test.
    providers.radio = unsafe { rptadv_radio_descriptor() };
    let mut callbacks = direct_callbacks();
    callbacks.transmit = Some(selected_programme);
    let args = UrpNativeCreateArgs {
        struct_size: size_of::<UrpNativeCreateArgs>() as u32,
        abi_version: 1,
        config: ptr::null(),
        providers: &providers,
        callbacks: &callbacks,
        generation_id: 1,
        maximum_frames: 960,
    };
    let mut handle = ptr::null_mut();
    let mut started = -1;
    let mut stopped = -1;
    let mut audible = false;
    let mut quiet = false;
    let wait = |sound: bool| {
        let mut previous = fixture::rendered_audio_block().0;
        let limit = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut consecutive = 0;
        while std::time::Instant::now() < limit {
            let (block, pcm) = fixture::rendered_audio_block();
            if block != previous {
                previous = block;
                consecutive = if pcm == sound { consecutive + 1 } else { 0 };
                if consecutive == 3 {
                    return true;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        false
    };
    // SAFETY: descriptors are retained through stop and destruction; the callbacks use static storage.
    let created = unsafe { ((*descriptor).create)(owner.0, &args, &mut handle) };
    if created == 0 {
        // SAFETY: the successfully created handle is uniquely controlled on this thread.
        started = unsafe { crate::native::start(handle) };
        if started == 0 {
            audible = wait(true);
            PROGRAMME.store(false, Ordering::Release);
            quiet = wait(false);
        }
        // SAFETY: stop joins the fake DAC worker before the handle and descriptors go out of scope.
        unsafe {
            stopped = crate::native::stop(handle);
            crate::native::destroy(handle);
        }
    }
    PROGRAMME.store(false, Ordering::Release);
    fixture::periodic_audio(false);
    fixture::exclusive_audio(false);
    assert_eq!((created, started, stopped), (0, 0, 0));
    assert_eq!(fixture::audio_lifecycle(), (1, 1));
    assert_eq!(fixture::ptt_state(), (false, 0));
    assert!(
        audible,
        "selected PCM must reach the speaker with RF key idle"
    );
    assert!(
        quiet,
        "the speaker must return to silence when its selected programme goes quiet"
    );
}
