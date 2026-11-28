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
