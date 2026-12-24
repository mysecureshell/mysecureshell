// SPDX-License-Identifier: GPL-2.0-only

use super::*;
use std::process::Command;

#[test]
fn disconnection_refuses_a_process_other_than_mysecureshell() {
    let mut child = Command::new("/usr/bin/sleep").arg("30").spawn().unwrap();
    let pid = i32::try_from(child.id()).unwrap();
    let session = Session {
        pid,
        uid: getuid().as_raw(),
        user: "fixture".into(),
        peer: None,
        home: PathBuf::from("/"),
        connected: 0,
        start_ticks: start_ticks(pid).unwrap(),
        phase: Phase::Idle,
        path: None,
        uploaded: 0,
        downloaded: 0,
    };
    assert!(matches_process(&session));
    let outcome = disconnect(&session);
    let running = child.try_wait().unwrap().is_none();
    let _ = child.kill();
    child.wait().unwrap();
    assert!(running);
    assert!(
        outcome
            .unwrap_err()
            .to_string()
            .contains("PID no longer identifies")
    );
    assert!(!matches_process(&session));
}

#[test]
fn stop_marker_lookup_distinguishes_absence_from_an_invalid_parent() {
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join("marker");
    assert!(!marker_exists(path.to_str().unwrap()).unwrap());

    fs::write(&path, []).unwrap();
    let unreadable = path.join("child");
    let error = marker_exists(unreadable.to_str().unwrap()).unwrap_err();
    assert_eq!(error.to_string(), "inspect administrative stop marker");
}

#[test]
fn owner_fallback_requires_a_live_unprivileged_account() {
    let pid = i32::try_from(std::process::id()).unwrap();
    assert!(!unprivileged_owner(pid, 0));
    assert!(!unprivileged_owner(-1, 1000));
    let uid = getuid().as_raw();
    assert_eq!(unprivileged_owner(pid, uid), uid != 0);
}
