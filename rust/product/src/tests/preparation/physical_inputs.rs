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
