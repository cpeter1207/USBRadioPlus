use super::*;
use std::ffi::CStr;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        let directory = std::env::temp_dir().join(format!(
            "urp-station-{}-{}",
            std::process::id(),
            time.as_nanos()
        ));
        std::fs::create_dir(&directory).unwrap();
        Self(directory)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct FixtureDso(*mut c_void);
impl FixtureDso {
    fn open(directory: &Path, name: &str, options: &[&str]) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let library = directory.join(format!("{name}.so"));
        let result = Command::new(std::env::var_os("CC").unwrap_or_else(|| "cc".into()))
            .args([
                "-std=c11", "-Wall", "-Wextra", "-Werror", "-shared", "-fPIC",
            ])
            .args(options)
            .arg("-I")
            .arg(root.join("../product/include"))
            .arg(root.join("src/host/tests/station_dso.c"))
            .arg("-o")
            .arg(&library)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let library = CString::new(library.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: the path is terminated and the test retains the handle until the check ends.
        let handle = unsafe { libc::dlopen(library.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        assert!(!handle.is_null());
        Self(handle)
    }

    fn symbol(&self, name: &CStr) -> *mut c_void {
        // SAFETY: the fixture owns a live library handle and the name is terminated.
        let symbol = unsafe { libc::dlsym(self.0, name.as_ptr()) };
        assert!(!symbol.is_null(), "missing fixture symbol {name:?}");
        symbol
    }

    fn product(&self, getter: &CStr) -> *const UrpAstDescriptor {
        // SAFETY: both fixture address getters have this exact C signature.
        let getter: unsafe extern "C" fn() -> *const UrpAstDescriptor =
            unsafe { std::mem::transmute(self.symbol(getter)) };
        // SAFETY: the fixture retains its immutable product table.
        unsafe { getter() }
    }

    fn select_variant(&self, variant: u32) {
        // SAFETY: the setter takes one u32 and this test owns the fixture DSO exclusively.
        let select: unsafe extern "C" fn(u32) =
            unsafe { std::mem::transmute(self.symbol(c"urp_fixture_variant")) };
        // SAFETY: the fixture requires only that the variant be selected before lookup.
        unsafe { select(variant) };
    }
}

impl Drop for FixtureDso {
    fn drop(&mut self) {
        // SAFETY: the fixture owns one loader reference, released once here.
        unsafe { libc::dlclose(self.0) };
    }
}

#[test]
fn ownership_lookup_rejects_a_different_product_or_an_incomplete_dso() {
    static EXECUTABLE_ADDRESS: u32 = 0;
    // SAFETY: dladdr uses these arguments as addresses only. Without the matching
    // getter pair the descriptor is never read.
    unsafe {
        assert!(operations(ptr::null()).is_none());
        assert!(operations(ptr::from_ref(&EXECUTABLE_ADDRESS).cast()).is_none());
    }

    let tmp = Scratch::new();
    for (name, options) in [
        ("no-product", ["-DOMIT_PRODUCT"]),
        ("no-ownership", ["-DOMIT_OWNERSHIP"]),
    ] {
        let dso = FixtureDso::open(&tmp.0, name, &options);
        let product = dso.product(c"urp_fixture_product");
        // SAFETY: the fixture retains the product allocation and module for this lookup.
        assert!(unsafe { operations(product) }.is_none(), "{name}");
    }

    let dso = FixtureDso::open(&tmp.0, "matched", &[]);
    let product = dso.product(c"urp_fixture_product");
    let other = dso.product(c"urp_fixture_other_product");
    // SAFETY: these two complete descriptors both stay in the fixture DSO.
    unsafe {
        assert!(operations(product).is_some());
        assert!(operations(other).is_none());
    }
    for (variant, reason) in [
        (1, "null table"),
        (2, "misaligned table"),
        (3, "short table"),
        (4, "unsupported ABI"),
        (5, "missing capability"),
        (6, "wrong capability"),
        (7, "missing copy"),
        (8, "missing reserve"),
        (9, "missing stage"),
        (10, "missing finish"),
    ] {
        dso.select_variant(variant);
        // SAFETY: only this test owns this unique fixture DSO and uses each result synchronously.
        assert!(unsafe { operations(product) }.is_none(), "{reason}");
    }
}

#[test]
fn station_plan_preserves_provider_failures_and_pins_successful_transfers() {
    use crate::host::support::{Fixture, with_state};

    struct RegisteredFixture;
    impl Drop for RegisteredFixture {
        fn drop(&mut self) {
            let _ = host().lock().unwrap().take();
        }
    }
    let _fixture = Fixture::new();
    let temporary = Scratch::new();
    let dso = FixtureDso::open(&temporary.0, "transfer", &[]);
    let product = dso.product(c"urp_fixture_product");
    assert!(host().lock().unwrap().is_none());
    *host().lock().unwrap() = Some(HostState {
        descriptor: product as usize,
        driver: 0,
        module: 0,
        app_technology: 0,
        advanced_technology: 0,
        app_format: 0,
        advanced_format: 0,
    });
    let _registered = RegisteredFixture;
    let request = UrpBoundStationRequest {
        struct_size: size_of::<UrpBoundStationRequest>() as u32,
        abi_version: 1,
        port_uuid: [64; 16],
        candidate_identity: 31,
        product,
        prepared: ptr::from_ref(&temporary).cast(),
    };
    for (variant, expected) in [(1, -2), (0, -2), (11, -9), (12, -1)] {
        dso.select_variant(variant);
        let mut plan = ptr::dangling_mut();
        assert_eq!(
            // SAFETY: the loader and variant-specific descriptor outlive this synchronous call.
            unsafe { prepare(&request, &mut plan) },
            expected
        );
        assert!(plan.is_null());
        assert_eq!(with_state(|state| state.module_references), 0);
    }
    dso.select_variant(13);
    let mut raw = ptr::null_mut();
    assert_eq!(
        // SAFETY: the matched fixture lends its process-backed plan until release.
        unsafe { prepare(&request, &mut raw) },
        0
    );
    assert_eq!(with_state(|state| state.module_references), 1);
    // SAFETY: successful preparation created this live Arc wrapper from this exact adapter.
    let plan = unsafe { &*raw.cast::<Arc<Plan>>() };
    let address = c"\x1frpt-station/test-owner";
    REQUEST.with_borrow_mut(|slot| *slot = Some((address.to_owned(), plan.clone())));
    let contract = technology_contract(ADVANCED_TECHNOLOGY).unwrap();
    for foreign in [
        HostSnapshot {
            driver: ptr::dangling_mut(),
            ..plan.host
        },
        HostSnapshot {
            technology: ptr::dangling_mut(),
            ..plan.host
        },
        HostSnapshot {
            descriptor: ptr::dangling(),
            ..plan.host
        },
    ] {
        assert!(claim(address.to_bytes(), &foreign, contract).is_err());
    }
    assert!(
        claim(address.to_bytes(), &plan.host, contract)
            .unwrap()
            .is_some()
    );
    unsafe extern "C" fn unreachable_callback(_: *mut c_void, _: *const c_char) -> c_int {
        -8
    }
    let previous_address = NEXT_ADDRESS.swap(u64::MAX, Ordering::Relaxed);
    // SAFETY: raw retains a live plan; the exhausted sequence stops before lending a callback.
    let status = unsafe { with_request(raw, ptr::null_mut(), Some(unreachable_callback)) };
    NEXT_ADDRESS.store(previous_address, Ordering::Relaxed);
    assert_eq!(status, -1);
    // SAFETY: the fixture hands back the unique wrapper returned by prepare above.
    unsafe { release(raw) };
    assert_eq!(with_state(|state| state.module_references), 0);
}
