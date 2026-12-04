//! Physical selector checks at the public preparation boundary; no hardware is opened.
use super::*;
use serde_json::{Value, json};

fn serial_settings() -> Value {
    json!({"physical":{
        "ordinary":{"audio_source":"alsa","ptt_source":"serial"},
        "parallel_carrier_inverted":false,"parallel_ctcss_inverted":false,
        "serial":{"path":"/dev/fixture","baud":9600,"data_bits":8,"parity":0,
            "stop_half_bits":2,"outputs":1,"idle":0,"carrier":0,"tone":0,
            "carrier_inverted":false,"tone_inverted":false}
    }})
}
fn resolve(settings: &Value, carrier: u32, tone: u32) -> Result<Owner, String> {
    resolve_with(settings, carrier, tone, |_| {})
}

fn resolve_with(
    settings: &Value,
    carrier: u32,
    tone: u32,
    configure: impl FnOnce(&mut UrpNativeStationConfig),
) -> Result<Owner, String> {
    let mut raw = standalone_radio();
    raw.qualification.carrier_source = carrier;
    raw.qualification.subaudible_source = tone;
    prepare_with(
        crate::usbradioplus_physical_preparation_descriptor(),
        &raw,
        &serde_json::to_vec(settings).unwrap(),
        |s| {
            s.device_selection = 0;
            s.device_identifier = b"hw:3,0".as_ptr();
            s.device_identifier_length = 6;
            configure(s);
        },
    )
    .map_err(|(_, field)| field)
}

#[test]
fn serial_request_preserves_line_roles_and_rejects_incompatible_port_settings() {
    let mut settings = serial_settings();
    for (key, value) in [
        ("carrier", json!(1)),
        ("tone", json!(2)),
        ("carrier_inverted", json!(true)),
        ("tone_inverted", json!(true)),
    ] {
        settings["physical"]["serial"][key] = value;
    }
    let candidate = resolve(&settings, 7, 6).unwrap();
    // SAFETY: the successfully returned immutable owner is retained throughout the borrow.
    let request = unsafe { crate::native_configuration::prepared(candidate.0) }.unwrap();
    let plan = request.hardware.serial.as_ref().unwrap();
    assert_eq!((plan.carrier, plan.tone, plan.ptt), (1, 2, 1));
    assert!(plan.carrier_inverted && plan.tone_inverted);
    assert_eq!(
        request.hardware.ordinary_ptt,
        usbradioplus_station::OrdinaryPtt::Serial
    );
    for (name, value) in [
        ("path", json!("")),
        ("path", json!("bad\0port")),
        ("path", json!("x".repeat(256))),
        ("baud", json!(0)),
        ("data_bits", json!(9)),
        ("parity", json!(5)),
        ("stop_half_bits", json!(3)),
        ("outputs", json!(4)),
        ("encoder", json!(2)),
        ("idle", json!(2)),
        ("idle", json!(1)),
        ("carrier", json!(16)),
        ("tone", json!(16)),
        ("tone", json!(0)),
        ("carrier", json!(0)),
    ] {
        let mut invalid = settings.clone();
        invalid["physical"]["serial"][name] = value;
        assert_eq!(
            resolve(&invalid, 7, 6).err().as_deref(),
            Some("serial"),
            "{name}: {invalid}"
        );
    }
    assert_eq!(resolve(&settings, 0, 6).err().as_deref(), Some("serial"));
    assert_eq!(resolve(&settings, 7, 0).err().as_deref(), Some("serial"));
    for (bits, half) in [(5, 3), (6, 4), (8, 2)] {
        let mut variant = serial_settings();
        variant["physical"]["serial"]["data_bits"] = json!(bits);
        variant["physical"]["serial"]["stop_half_bits"] = json!(half);
        assert!(resolve(&variant, 0, 0).is_ok());
    }
}

#[test]
fn keyboard_carrier_is_independent_of_serial_ptt_and_rejects_ambiguous_carrier() {
    let mut settings = serial_settings();
    settings["physical"]["keyboard"] =
        json!({"device":"/dev/fixture-key","carrier":42,"carrier_inverted":true});
    assert!(resolve(&settings, 7, 0).is_ok());
    assert_eq!(resolve(&settings, 0, 0).err().as_deref(), Some("keyboard"));
    for (name, value) in [
        ("device", json!("")),
        ("device", json!("bad\0key")),
        ("device", json!("x".repeat(256))),
        ("carrier", json!(0)),
        ("carrier", json!(0x300)),
    ] {
        let mut invalid = settings.clone();
        invalid["physical"]["keyboard"][name] = value;
        assert_eq!(resolve(&invalid, 7, 0).err().as_deref(), Some("keyboard"));
    }
    settings["physical"]["serial"]["carrier"] = json!(1);
    assert_eq!(resolve(&settings, 7, 0).err().as_deref(), Some("serial"));
}

fn cm119_settings() -> Value {
    json!({"physical":{"ordinary":{"audio_source":"cm119","ptt_source":"usb"},
        "parallel_carrier_inverted":false,"parallel_ctcss_inverted":false}})
}

#[test]
fn encoder_uses_an_assigned_output_with_matching_idle_polarity() {
    for inverted in [false, true] {
        let polarity = u32::from(inverted);
        let mut usb = cm119_settings();
        usb["physical"]["ordinary"]["external_encode_output"] = json!({"usb":1});
        usb["physical"]["ordinary"]["external_encode_inverted"] = json!(inverted);
        for (enabled, initial, clip, valid) in [
            (1, polarity, 0, true),
            (1, 1 - polarity, 0, false),
            (0, 0, 0, false),
            (1, polarity, 1, false),
        ] {
            let result = resolve_with(&usb, 0, 0, |s| {
                s.gpio_output_enable_mask = enabled;
                s.gpio_output_initial_mask = initial;
                s.clip_led_mask = clip;
            });
            assert_eq!(
                result.err().as_deref(),
                (!valid).then_some("external_encode_output")
            );
        }

        let mut parallel = cm119_settings();
        parallel["physical"]["ordinary"]["external_encode_output"] = json!({"parallel":3});
        parallel["physical"]["ordinary"]["external_encode_inverted"] = json!(inverted);
        for (assignment, valid) in [
            (Some("low"), !inverted),
            (Some("high"), inverted),
            (Some("push_to_talk"), false),
            (None, false),
        ] {
            parallel["station"] = json!({"parallel_port":{
                "output_assignments":["push_to_talk",assignment,null,null,null,null,null,null]}});
            assert_eq!(
                resolve(&parallel, 0, 0).err().as_deref(),
                (!valid).then_some("external_encode_output")
            );
        }

        let mut serial = serial_settings();
        serial["physical"]["serial"]["outputs"] = json!(3);
        serial["physical"]["serial"]["encoder"] = json!(2);
        serial["physical"]["serial"]["idle"] = json!(2 * polarity);
        serial["physical"]["ordinary"]["external_encode_inverted"] = json!(inverted);
        for (mask, valid) in [(2, true), (1, false), (0, false)] {
            serial["physical"]["ordinary"]["external_encode_output"] = json!({"serial":mask});
            assert_eq!(
                resolve(&serial, 0, 0).err().as_deref(),
                (!valid).then_some("external_encode_output")
            );
        }
    }
}

#[test]
fn hamlib_ptt_validates_the_model_and_polling_limits_without_opening_a_rig() {
    let mut settings = cm119_settings();
    settings["physical"]["ordinary"] = json!({"audio_source":"alsa","ptt_source":"hamlib"});
    settings["physical"]["hamlib"] = json!({"model":"RIG_MODEL_DUMMY","options":{},
        "timeout_ms":100,"retries":10,"timeout_retries":100,"poll_interval_ms":40});
    let owner = resolve(&settings, 0, 0).unwrap();
    // SAFETY: this immutable native preparation remains borrowed only while its owner is live.
    let request = unsafe { crate::native_configuration::prepared(owner.0) }.unwrap();
    assert_eq!(
        request.hardware.ordinary_ptt,
        usbradioplus_station::OrdinaryPtt::Hamlib
    );
    assert_eq!(
        request.hardware.hamlib_ptt.as_ref().unwrap().model,
        "RIG_MODEL_DUMMY"
    );
    for (field, value) in [
        ("model", json!("RIG_MODEL_MISSING")),
        ("poll_interval_ms", json!(0)),
        ("timeout_ms", json!(0)),
        ("timeout_ms", json!(10001)),
        ("retries", json!(11)),
        ("timeout_retries", json!(101)),
    ] {
        let mut invalid = settings.clone();
        invalid["physical"]["hamlib"][field] = value;
        assert_eq!(resolve(&invalid, 0, 0).err().as_deref(), Some("hamlib_ptt"));
    }
    assert_eq!(
        resolve_with(&settings, 0, 0, |station| station.ptt_inverted = 1)
            .err()
            .as_deref(),
        Some("hamlib_ptt")
    );
    settings["physical"]["ordinary"] = json!({"audio_source":"cm119","ptt_source":"usb"});
    assert_eq!(resolve(&settings, 0, 0).err().as_deref(), Some("physical"));
}

#[test]
fn inverted_parallel_inputs_require_both_the_selected_source_and_the_assigned_pin() {
    let mut settings = cm119_settings();
    settings["physical"]["parallel_carrier_inverted"] = json!(true);
    settings["physical"]["parallel_ctcss_inverted"] = json!(true);
    for (carrier, tone, carrier_pin, tone_pin, valid) in [
        (5, 4, Some("carrier"), Some("ctcss"), true),
        (5, 0, Some("carrier"), Some("ctcss"), false),
        (0, 4, Some("carrier"), Some("ctcss"), false),
        (5, 4, None, Some("ctcss"), false),
        (5, 4, Some("carrier"), None, false),
        (5, 4, None, None, false),
    ] {
        settings["station"] =
            json!({"parallel_port":{"input_assignments":[carrier_pin,tone_pin,null,null]}});
        assert_eq!(
            resolve(&settings, carrier, tone).err().as_deref(),
            (!valid).then_some("parallel_input")
        );
    }
}

#[test]
fn physical_plan_requires_one_kind_of_station() {
    let mut neither = cm119_settings();
    neither["physical"]
        .as_object_mut()
        .unwrap()
        .remove("ordinary");
    assert_eq!(resolve(&neither, 0, 0).err().as_deref(), Some("physical"));

    let mut both = cm119_settings();
    let remote: Value = serde_json::from_str(include_str!("remote.json")).unwrap();
    both["remote"] = remote["remote"].clone();
    assert_eq!(resolve(&both, 0, 0).err().as_deref(), Some("physical"));
}

#[test]
fn ordinary_alsa_rejects_usb_controls_that_cannot_apply_to_raw_audio() {
    let mut settings = cm119_settings();
    settings["physical"]["ordinary"] = json!({"audio_source":"alsa"});
    assert!(resolve(&settings, 0, 0).is_ok());

    let error = resolve_with(&settings, 0, 0, |station| station.device_selection = 1).err();
    assert_eq!(error.as_deref(), Some("audio_backend"));

    for name in [b"default".as_slice(), b"hw:4294967296,0"] {
        let error = resolve_with(&settings, 0, 0, |station| {
            station.device_identifier = name.as_ptr();
            station.device_identifier_length = name.len() as u32;
        })
        .err();
        assert_eq!(error.as_deref(), Some("audio_backend"));
    }
    assert_eq!(
        resolve(&settings, 3, 0).err().as_deref(),
        Some("audio_backend")
    );
    assert_eq!(
        resolve(&settings, 0, 2).err().as_deref(),
        Some("audio_backend")
    );
    let gpio = resolve_with(&settings, 0, 0, |station| {
        station.gpio_output_enable_mask = 1;
    })
    .err();
    assert_eq!(gpio.as_deref(), Some("audio_backend"));

    let error = resolve_with(&settings, 0, 0, |station| {
        station.usb_serial = b"usb".as_ptr();
        station.usb_serial_length = 3;
    })
    .err();
    assert_eq!(error.as_deref(), Some("audio_backend"));

    let error = resolve_with(&settings, 0, 0, |station| {
        station.hardware_gain_mask = crate::native::URP_NATIVE_HARDWARE_GAIN_INPUT;
        station.hardware_input_gain_db = 1.0;
    })
    .err();
    assert_eq!(error.as_deref(), Some("audio_backend"));

    settings["station"]["eeprom_enabled"] = json!(true);
    assert_eq!(
        resolve(&settings, 0, 0).err().as_deref(),
        Some("audio_backend")
    );
}

#[test]
fn ordinary_ptt_rejects_missing_actuators_and_unkeyed_external_encoders() {
    let mut usb = cm119_settings();
    usb["physical"]["ordinary"]["audio_source"] = json!("alsa");
    assert_eq!(resolve(&usb, 0, 0).err().as_deref(), Some("ptt_source"));

    let mut parallel = cm119_settings();
    parallel["physical"]["ordinary"]["ptt_source"] = json!("parallel");
    parallel["station"] = json!({"parallel_port":{
        "output_assignments":["high",null,null,null,null,null,null,null]}});
    assert_eq!(
        resolve(&parallel, 0, 0).err().as_deref(),
        Some("ptt_source")
    );

    let mut serial = serial_settings();
    serial["physical"]["serial"]["carrier"] = json!(1);
    serial["physical"]["serial"]["outputs"] = json!(0);
    assert_eq!(resolve(&serial, 7, 0).err().as_deref(), Some("ptt_source"));

    let mut hamlib = cm119_settings();
    hamlib["physical"]["ordinary"]["ptt_source"] = json!("hamlib");
    assert_eq!(resolve(&hamlib, 0, 0).err().as_deref(), Some("ptt_source"));

    let mut encoder = cm119_settings();
    let ordinary = encoder["physical"]["ordinary"].as_object_mut().unwrap();
    ordinary.remove("ptt_source");
    ordinary.insert("external_encode_output".into(), json!({"usb":1}));
    let error = resolve_with(&encoder, 0, 0, |station| {
        station.gpio_output_enable_mask = 1;
    })
    .err();
    assert_eq!(error.as_deref(), Some("ptt_source"));

    let mut inverted = cm119_settings();
    inverted["physical"]["ordinary"]["external_encode_inverted"] = json!(true);
    assert_eq!(
        resolve(&inverted, 0, 0).err().as_deref(),
        Some("external_encode_output")
    );
}

#[test]
fn input_roles_and_serial_outputs_must_match_the_selected_wiring() {
    let ordinary = cm119_settings();
    assert_eq!(
        resolve(&ordinary, 7, 0).err().as_deref(),
        Some("carrier_source")
    );
    assert_eq!(resolve(&ordinary, 0, 6).err().as_deref(), Some("physical"));

    let mut serial = serial_settings();
    serial["physical"]["ordinary"] = ordinary["physical"]["ordinary"].clone();
    assert_eq!(resolve(&serial, 0, 0).err().as_deref(), Some("physical"));

    let mut serial = serial_settings();
    serial["physical"]["serial"]["tone_inverted"] = json!(true);
    assert_eq!(resolve(&serial, 0, 0).err().as_deref(), Some("serial"));
    serial["physical"]["serial"]["tone_inverted"] = json!(false);
    serial["physical"]["serial"]["outputs"] = json!(0);
    assert_eq!(resolve(&serial, 0, 0).err().as_deref(), Some("serial"));
}

#[test]
fn remote_serial_and_keyboard_roles_require_the_matching_physical_plan() {
    let remote: Value = serde_json::from_str(include_str!("remote.json")).unwrap();
    let empty_physical = json!({"parallel_carrier_inverted":false,"parallel_ctcss_inverted":false});
    for (role, value, expected) in [
        ("ptt_source", "serial", "physical"),
        ("cor_source", "serial", "serial"),
        ("cor_source", "key_down", "keyboard"),
    ] {
        let mut settings = remote.clone();
        settings["remote"][role] = json!(value);
        let missing_physical =
            prepare(&standalone_radio(), settings.to_string().as_bytes(), |_| {})
                .err()
                .unwrap();
        assert_eq!(missing_physical.1, "physical", "{role}: {value}");
        settings["physical"] = empty_physical.clone();
        assert_eq!(resolve(&settings, 0, 0).err().as_deref(), Some(expected));
    }
    let mut raw = standalone_radio();
    raw.qualification.subaudible_source = 6;
    assert_eq!(prepare(&raw, b"{}", |_| {}).err().unwrap().1, "physical");

    let mut invalid_encoder = remote;
    invalid_encoder["physical"] = empty_physical;
    invalid_encoder["remote"]["external_encode_output"] = json!({"serial":0});
    assert_eq!(
        resolve(&invalid_encoder, 0, 0).err().as_deref(),
        Some("external_encode_output")
    );
    invalid_encoder["remote"]["external_encode_output"] = json!({"serial":1});
    assert_eq!(
        resolve(&invalid_encoder, 0, 0).err().as_deref(),
        Some("serial")
    );
}

#[test]
fn active_low_serial_ptt_requires_the_matching_safe_idle_output() {
    let mut settings = serial_settings();
    let active_low = |station: &mut UrpNativeStationConfig| station.ptt_inverted = 1;
    assert_eq!(
        resolve_with(&settings, 0, 0, active_low).err().as_deref(),
        Some("serial")
    );
    settings["physical"]["serial"]["idle"] = json!(1);
    let owner = resolve_with(&settings, 0, 0, active_low).unwrap();
    // SAFETY: the station owner stays live while inspecting its serial output plan.
    let request = unsafe { crate::native_configuration::prepared(owner.0) }.unwrap();
    let serial = request.hardware.serial.as_ref().unwrap();
    assert_eq!(serial.ptt, serial.port.idle);
    assert!(request.hardware.ptt_inverted);
}

#[test]
fn parallel_polarity_can_be_set_for_only_one_input() {
    for (carrier, tone, assignments, flag) in [
        (
            5,
            0,
            json!(["carrier", null, null, null]),
            "parallel_carrier_inverted",
        ),
        (
            0,
            4,
            json!(["ctcss", null, null, null]),
            "parallel_ctcss_inverted",
        ),
    ] {
        let mut settings = cm119_settings();
        settings["physical"][flag] = json!(true);
        assert_eq!(
            resolve(&settings, carrier, tone).err().as_deref(),
            Some("parallel_input")
        );
        settings["station"]["parallel_port"]["input_assignments"] = assignments;
        let owner = resolve(&settings, carrier, tone).unwrap();
        // SAFETY: the typed preparation remains live through the immutable borrow.
        let request = unsafe { crate::native_configuration::prepared(owner.0) }.unwrap();
        let parallel = request.hardware.parallel.as_ref().unwrap();
        assert_ne!(parallel.inverted_input_mask, 0);
        assert_eq!(
            parallel.inverted_input_mask,
            parallel.carrier_mask | parallel.ctcss_mask
        );
    }
}

#[test]
fn native_creation_refuses_absent_physical_provider_capabilities() {
    #[link(name = "rptadv_gpio_adapter")]
    unsafe extern "C" {
        fn rptadv_gpio_adapter_descriptor() -> *const c_void;
    }

    let _guard = PROVIDER_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    fixture::clear_failure();

    let mut keyboard = cm119_settings();
    keyboard["physical"]["keyboard"] = json!({"device":"/dev/fixture-key","carrier":42});
    let keyboard = resolve(&keyboard, 7, 0).unwrap();

    let serial = resolve(&serial_settings(), 0, 0).unwrap();
    let mut tone = serial_settings();
    tone["physical"]["serial"]["tone"] = json!(2);
    let tone = resolve(&tone, 0, 6).unwrap();

    let mut speaker = cm119_settings();
    speaker["physical"]["ordinary"]
        .as_object_mut()
        .unwrap()
        .remove("ptt_source");
    let speaker = resolve(&speaker, 3, 0).unwrap();

    let descriptor = crate::usbradioplus_physical_preparation_descriptor();
    let callbacks = direct_callbacks();
    let original = fixture::audio_lifecycle();
    // SAFETY: the linked GPIO SDK returns the same immutable descriptor as the installed adapter.
    let gpio = unsafe { rptadv_gpio_adapter_descriptor() };
    let actual_gpio = UrpAstProviderManifest {
        gpio,
        ..fixture::manifest()
    };
    let old_radio = UrpAstProviderManifest {
        gpio,
        ..fixture::manifest_without_external_tone()
    };
    let create = |owner: &Owner, providers: &UrpAstProviderManifest| {
        let args = UrpNativeCreateArgs {
            struct_size: size_of::<UrpNativeCreateArgs>() as u32,
            abi_version: 1,
            config: ptr::null(),
            providers,
            callbacks: &callbacks,
            generation_id: 1,
            maximum_frames: 960,
        };
        let mut output = ptr::dangling_mut();
        // SAFETY: all sized inputs and output storage remain live through validation.
        let result = unsafe { ((*descriptor).create)(owner.0, &args, &mut output) };
        assert!(output.is_null());
        result
    };
    for (owner, providers, missing) in [
        (&keyboard, fixture::manifest(), "keyboard"),
        (&serial, fixture::manifest(), "serial"),
        (
            &speaker,
            fixture::manifest_without_input_only_gpio(),
            "input-only USB",
        ),
        (&tone, old_radio, "external tone"),
    ] {
        assert_eq!(
            create(owner, &providers),
            URP_AST_INCOMPATIBLE_ABI,
            "{missing}"
        );
    }
    fixture::set_failure(fixture::FAIL_PREFLIGHT);
    let result = [
        create(&keyboard, &actual_gpio),
        create(&serial, &actual_gpio),
        create(&speaker, &fixture::manifest()),
        create(&tone, &actual_gpio),
    ];
    fixture::clear_failure();
    assert_eq!(result, [URP_AST_SETUP_FAILED; 4]);
    assert_eq!(fixture::audio_lifecycle(), original);
}
