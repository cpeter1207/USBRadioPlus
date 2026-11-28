use super::*;
use std::cell::Cell;

thread_local! {
    static TABLE: Cell<Api> = const { Cell::new(GOOD) };
    static RETURNED: Cell<*const c_void> = const { Cell::new(ptr::null()) };
    static SAMPLE: Cell<(u32, u32, i32)> = const { Cell::new((0, 3, 0)) };
    static CLOSED: Cell<u32> = const { Cell::new(0) };
}
unsafe extern "C" fn getter() -> *const c_void {
    RETURNED.get()
}
unsafe extern "C" fn open(
    path: *const c_char,
    keys: *const u32,
    count: u32,
    out: *mut *mut c_void,
) -> c_int {
    // SAFETY: the wrapper supplies a terminated path, a count-sized slice, and writable output.
    let (path, keys, out) = unsafe {
        (
            CStr::from_ptr(path),
            std::slice::from_raw_parts(keys, count as usize),
            &mut *out,
        )
    };
    assert!(matches!(keys, [42] | [42, 54]));
    if path == c"denied" {
        return -5;
    }
    if path == c"evdev" {
        *out = ptr::dangling_mut();
    }
    0
}
unsafe extern "C" fn sample(_: *mut c_void, _: *mut u32) -> c_int {
    -4
}
unsafe extern "C" fn valid(_: *mut c_void, down: *mut u32, mask: *mut u32) -> c_int {
    let (d, m, rc) = SAMPLE.get();
    // SAFETY: the wrapper supplied both writable output words.
    unsafe {
        *down = d;
        *mask = m;
    }
    rc
}
unsafe extern "C" fn close(_: *mut c_void) {
    CLOSED.set(CLOSED.get() + 1);
}
const GOOD: Api = Api {
    size: size_of::<Api>() as u32,
    version: 1,
    name: c"rptadv.evdev-held-key1".as_ptr(),
    open: Some(open),
    sample: Some(sample),
    close: Some(close),
    sample_valid: Some(valid),
};
#[test]
fn checks_keyboard_capability_and_each_selected_key_before_reporting_input() {
    let mut adapter = crate::tests::adapter(&crate::tests::descriptor());
    assert!(!adapter.has_keyboard());
    adapter.keyboard = Some(getter);
    for p in [ptr::null(), ptr::without_provenance(1)] {
        RETURNED.set(p);
        assert!(!adapter.has_keyboard());
    }
    TABLE.with(|t| RETURNED.set(t.as_ptr().cast()));
    for invalid in [
        Api { size: 7, ..GOOD },
        Api { version: 2, ..GOOD },
        Api {
            name: ptr::null(),
            ..GOOD
        },
        Api {
            name: c"other".as_ptr(),
            ..GOOD
        },
        Api { open: None, ..GOOD },
        Api {
            sample: None,
            ..GOOD
        },
        Api {
            close: None,
            ..GOOD
        },
        Api {
            sample_valid: None,
            ..GOOD
        },
    ] {
        TABLE.set(invalid);
        assert!(!adapter.has_keyboard());
    }
    TABLE.set(GOOD);
    assert!(adapter.has_keyboard());
    for invalid in [&[][..], &[42, 54, 64][..]] {
        assert_eq!(
            adapter.open_keyboard("evdev", invalid).err(),
            Some(GpioError::InvalidArgument)
        );
    }
    let one = adapter.open_keyboard("evdev", &[42]).unwrap();
    drop(one);
    let keys = [42, 54];
    for (path, error) in [
        ("bad\0path", GpioError::InvalidArgument),
        ("denied", GpioError::Io),
        ("no-handle", GpioError::AdapterFailure),
    ] {
        assert_eq!(adapter.open_keyboard(path, &keys).err(), Some(error));
    }
    let mut owner = adapter.open_keyboard("evdev", &keys).unwrap();
    for (down, mask, expected) in [
        (2, 3, Ok(2)),
        (1, 1, Err(GpioError::Unsupported)),
        (0, 4, Err(GpioError::AdapterFailure)),
        (2, 1, Err(GpioError::AdapterFailure)),
    ] {
        SAMPLE.set((down, mask, 0));
        assert_eq!(owner.sample(), expected);
    }
    SAMPLE.set((0, 0, -5));
    assert_eq!(owner.sample_valid(), Err(GpioError::Io));
    drop(owner);
    assert_eq!(CLOSED.get(), 2);
}
