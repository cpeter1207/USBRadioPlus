//! Device-identity and endpoint admission on the control plane.
use super::*;

static CLAIM_TEST: Mutex<()> = Mutex::new(());
#[test]
fn physical_implicit_cat_excludes_other_unresolved_or_explicit_local_cat() {
    let _lock = CLAIM_TEST.lock().unwrap();
    let unspecified = BTreeMap::new();
    let local = BTreeMap::from([("rig_pathname".into(), "/dev/zero".into())]);
    let implicit = Some(("RIG_MODEL_IC7300", &unspecified));
    let explicit = Some(("RIG_MODEL_IC7300", &local));
    for (first, second) in [
        (implicit, implicit),
        (implicit, explicit),
        (explicit, implicit),
    ] {
        let held = TransportClaim::acquire(None, first).unwrap();
        assert!(
            TransportClaim::acquire(None, second).is_err(),
            "uncertain local CAT ownership overlapped"
        );
        drop(held);
        assert!(TransportClaim::acquire(None, second).is_ok());
    }
}

#[test]
fn physical_alias_claim_blocks_both_cat_orders_without_opening_a_tty() {
    let _lock = CLAIM_TEST.lock().unwrap();
    let target = "/dev/null";
    let alias = std::env::temp_dir().join(format!("urp-modem-alias-{}", std::process::id()));
    std::os::unix::fs::symlink(target, &alias).unwrap();
    let options = BTreeMap::from([("rig_pathname".into(), alias.to_str().unwrap().into())]);
    let cat = Some(("RIG_MODEL_DUMMY", &options));
    assert!(TransportClaim::acquire(Some(target), cat).is_err());
    let owner = TransportClaim::acquire(None, cat).unwrap();
    assert!(TransportClaim::acquire(Some(target), None).is_err());
    drop(owner);
    let owner = TransportClaim::acquire(Some(target), None).unwrap();
    assert!(TransportClaim::acquire(None, cat).is_err());
    drop(owner);
    let owner = TransportClaim::acquire(None, cat).unwrap();
    let pinned = owner
        .cat_options(&options)
        .unwrap()
        .remove("rig_pathname")
        .unwrap();
    std::fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink("/dev/zero", &alias).unwrap();
    assert_eq!(
        std::fs::metadata(&pinned).unwrap().rdev(),
        std::fs::metadata(target).unwrap().rdev()
    );
    assert_ne!(
        std::fs::metadata(&alias).unwrap().rdev(),
        std::fs::metadata(&pinned).unwrap().rdev()
    );
    std::fs::remove_file(alias).unwrap();
}

#[test]
fn explicit_and_implicit_owners_exclude_only_conflicting_local_resources() {
    let _lock = CLAIM_TEST.lock().unwrap();
    let empty = BTreeMap::new();
    let null = BTreeMap::from([("rig_pathname".into(), "/dev/null".into())]);
    let zero = BTreeMap::from([("rig_pathname".into(), "/dev/zero".into())]);
    let network = BTreeMap::from([("rig_pathname".into(), "fixture.invalid:4532".into())]);
    let cases = [
        (None, None),
        (Some("/dev/null"), None),
        (Some("/dev/zero"), None),
        (None, Some(("RIG_MODEL_DUMMY", &null))),
        (None, Some(("RIG_MODEL_DUMMY", &zero))),
        (None, Some(("RIG_MODEL_OTHER", &empty))),
        (None, Some(("RIG_MODEL_OTHER", &network))),
    ];
    // Local serial and CAT both claim the character-device identity. A CAT rig
    // without a known local identity excludes every physical transport.
    let masks = [0, 1, 2, 1, 2, 3, 0];
    for (i, (serial, cat)) in cases.iter().copied().enumerate() {
        let held = TransportClaim::acquire(serial, cat).unwrap();
        for (j, (other_serial, other_cat)) in cases.iter().copied().enumerate() {
            let next = TransportClaim::acquire(other_serial, other_cat);
            assert_eq!(next.is_ok(), masks[i] & masks[j] == 0, "owners {i} and {j}");
        }
        drop(held);
    }
}

#[test]
fn unresolved_local_cat_is_fenced_and_network_endpoints_stay_unpinned() {
    let _lock = CLAIM_TEST.lock().unwrap();
    let missing = std::env::temp_dir().join(format!("urp-no-tty-{}", std::process::id()));
    let missing = missing.to_str().unwrap();
    assert!(TransportClaim::acquire(Some(missing), None).is_err());
    assert!(TransportClaim::acquire(Some("/proc/version"), None).is_err());
    for (path, can_share) in [
        (missing, false),
        (":4532", false),
        ("bad/path:4532", false),
        ("host:0", false),
        ("host:port", false),
        ("host:4532", true),
        ("/proc/version", true),
    ] {
        let options = BTreeMap::from([("rig_pathname".into(), path.into())]);
        let held = TransportClaim::acquire(None, Some(("RIG_MODEL_OTHER", &options))).unwrap();
        assert!(held.cat_options(&options).is_none());
        assert_eq!(
            TransportClaim::acquire(Some("/dev/null"), None).is_ok(),
            can_share,
            "{path}"
        );
    }
    let options = BTreeMap::from([
        ("rig_pathname".into(), "/dev/null".into()),
        ("ptt_pathname".into(), "fixture.invalid:4532".into()),
        ("dcd_pathname".into(), "/dev/zero".into()),
    ]);
    let held = TransportClaim::acquire(None, Some(("RIG_MODEL_OTHER", &options))).unwrap();
    let rewritten = held.cat_options(&options).unwrap();
    assert_eq!(rewritten["ptt_pathname"], options["ptt_pathname"]);
    for key in ["rig_pathname", "dcd_pathname"] {
        assert!(rewritten[key].starts_with("/proc/self/fd/"));
        assert_eq!(
            std::fs::metadata(&rewritten[key]).unwrap().rdev(),
            std::fs::metadata(&options[key]).unwrap().rdev()
        );
    }
}
