// SPDX-License-Identifier: GPL-2.0-only

use super::sftp_command;
use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

#[test]
fn recognizes_only_supported_subsystem_commands() {
    for command in [
        "sftp-server",
        " /usr/lib/openssh/sftp-server ",
        "/usr/bin/mysecureshell -c sftp-server",
        "internal-sftp",
    ] {
        assert!(sftp_command(OsStr::new(command)), "{command:?}");
    }
    for command in ["", " \t", "sftp-server extra", "mysecureshell -c echo"] {
        assert!(!sftp_command(OsStr::new(command)), "{command:?}");
    }
    assert!(!sftp_command(OsStr::from_bytes(b"\xff")));
}
