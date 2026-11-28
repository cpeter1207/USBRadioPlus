use super::*;
use std::cell::Cell;

thread_local! {
    static TABLE: Cell<SerialDescriptor> = const { Cell::new(GOOD) };
    static RETURNED: Cell<*const c_void> = const { Cell::new(ptr::null()) };
    static SAMPLE: Cell<(u32,u32,i32)> = const { Cell::new((3,0,0)) };
    static CLOSE_RESULT: Cell<i32> = const { Cell::new(0) };
    static CLOSED: Cell<u32> = const { Cell::new(0) };
    static QUARANTINED: Cell<u32> = const { Cell::new(0) };
}
unsafe extern "C" fn getter() -> *const c_void {
    RETURNED.get()
}
unsafe extern "C" fn open(cfg: *const RawConfig, out: *mut *mut c_void) -> c_int {
    // SAFETY: open_serial_retiring borrows a complete native config and writable owner slot.
    let (cfg, out) = unsafe { (&*cfg, &mut *out) };
    // SAFETY: the wrapper retains its terminated path through open.
    let path = unsafe { CStr::from_ptr(cfg.path) };
    assert_eq!((cfg.baud, cfg.outputs, cfg.idle), (9600, 3, 1));
    if path == c"missing" {
        return 0;
    }
    if path == c"denied" {
        return -5;
    }
    *out = ptr::dangling_mut();
    if path == c"partial" { -5 } else { 0 }
}
unsafe extern "C" fn service(
    _: *mut c_void,
    active: u32,
    inputs: *mut u32,
    outputs: *mut u32,
) -> c_int {
    assert_eq!(active, 2);
    let (i, o, rc) = SAMPLE.get();
    // SAFETY: the exclusive wrapper supplies two distinct writable words.
    unsafe {
        *inputs = i;
        *outputs = o;
    }
    rc
}
unsafe extern "C" fn close(_: *mut c_void) -> c_int {
    CLOSED.set(CLOSED.get() + 1);
    CLOSE_RESULT.get()
}
unsafe extern "C" fn quarantine(_: *mut c_void) {
    QUARANTINED.set(QUARANTINED.get() + 1);
}
const GOOD: SerialDescriptor = SerialDescriptor {
    size: size_of::<SerialDescriptor>() as u32,
    version: 1,
    name: c"rptadv.serial-modem1".as_ptr(),
    open: Some(open),
    service: Some(service),
    close: Some(close),
    service_outputs: Some(service),
    open_retiring: Some(open),
    quarantine: Some(quarantine),
};
#[test]
fn validates_serial_table_and_preserves_failed_owner_for_retry_or_quarantine() {
    let mut adapter = crate::tests::adapter(&crate::tests::descriptor());
    assert!(!adapter.has_serial());
    adapter.serial = Some(getter);
    for p in [ptr::null(), ptr::without_provenance(1)] {
        RETURNED.set(p);
        assert!(!adapter.has_serial());
    }
    TABLE.with(|t| RETURNED.set(t.as_ptr().cast()));
    for invalid in [
        SerialDescriptor { size: 7, ..GOOD },
        SerialDescriptor { version: 2, ..GOOD },
        SerialDescriptor {
            name: ptr::null(),
            ..GOOD
        },
        SerialDescriptor {
            name: c"other".as_ptr(),
            ..GOOD
        },
        SerialDescriptor { open: None, ..GOOD },
        SerialDescriptor {
            service: None,
            ..GOOD
        },
        SerialDescriptor {
            close: None,
            ..GOOD
        },
        SerialDescriptor {
            service_outputs: None,
            ..GOOD
        },
        SerialDescriptor {
            open_retiring: None,
            ..GOOD
        },
        SerialDescriptor {
            quarantine: None,
            ..GOOD
        },
    ] {
        TABLE.set(invalid);
        assert!(!adapter.has_serial());
    }
    TABLE.set(GOOD);
    assert!(adapter.has_serial());
    let config = |path: &str| SerialConfig {
        path: path.into(),
        baud: 9600,
        data_bits: 8,
        parity: 0,
        stop_half_bits: 2,
        outputs: 3,
        idle: 1,
    };
    for (path, error) in [
        ("bad\0path", GpioError::InvalidArgument),
        ("missing", GpioError::AdapterFailure),
        ("denied", GpioError::Io),
        ("partial", GpioError::Io),
    ] {
        assert_eq!(adapter.open_serial(&config(path)).err(), Some(error));
    }
    assert_eq!(CLOSED.get(), 1);
    let mut owner = adapter.open_serial(&config("modem")).unwrap();
    for (inputs, outputs, rc, expected) in [
        (15, 3, 0, Ok((15, 3))),
        (16, 0, 0, Err(GpioError::AdapterFailure)),
        (0, 4, 0, Err(GpioError::AdapterFailure)),
        (0, 0, -5, Err(GpioError::Io)),
    ] {
        SAMPLE.set((inputs, outputs, rc));
        assert_eq!(owner.service_outputs(2), expected);
    }
    CLOSE_RESULT.set(-5);
    assert_eq!(owner.close(), Err(GpioError::Io));
    CLOSE_RESULT.set(0);
    owner.close().unwrap();
    owner.close().unwrap();
    assert_eq!(owner.service_outputs(2), Err(GpioError::InvalidArgument));
    drop(owner);
    let partial = adapter.open_serial_retiring(&config("partial")).unwrap();
    assert_eq!(partial.startup(), Err(GpioError::Io));
    CLOSE_RESULT.set(-5);
    drop(partial);
    assert_eq!(QUARANTINED.get(), 1);
}
