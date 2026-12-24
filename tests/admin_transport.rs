// SPDX-License-Identifier: GPL-2.0-only
#![cfg(target_os = "linux")]

use std::{fs, os::unix::fs::PermissionsExt, process::Command};

use anyhow::{Result, ensure};

#[test]
fn administration_client_distinguishes_denial_disconnect_and_unexpected_reply() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let ssh = fixture.path().join("ssh");
    let hello = fixture.path().join("hello");
    let reply = fixture.path().join("reply");
    let commands = fixture.path().join("commands");
    fs::write(
        &ssh,
        r#"#!/bin/sh
set -eu
# Check that the CLI has left the OpenSSH arguments and their boundaries intact.
shift 4
test "$#" -eq 6
test "$1" = -p
test "$2" = 22223
test "$3" = -o
test "$4" = 'UserKnownHostsFile=fixture file'
test "$5" = fixture
test "$6" = sftp
# Consume the version request before replying.
/bin/dd bs=1 count=9 of=/dev/null 2>/dev/null
/bin/cat "$MSS_ADMIN_TEST_HELLO"
if [ -f "$MSS_ADMIN_TEST_REPLY" ]; then
    # The fixture sends a server-status request with no payload.
    /bin/dd bs=1 count=5 of=/dev/null 2>/dev/null
    /bin/cat "$MSS_ADMIN_TEST_REPLY"
fi
exit "$MSS_ADMIN_TEST_EXIT"
"#,
    )?;
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o700))?;

    for (version, response, exit, command, expected) in [
        (
            3_u32,
            None,
            "0",
            "quit",
            "remote server denied administration",
        ),
        (
            255,
            Some(&[][..]),
            "0",
            "server",
            "remote server closed the session",
        ),
        (
            255,
            Some(&[0, 0, 0, 1, 2][..]),
            "0",
            "server",
            "unexpected administration reply 2",
        ),
        (
            254,
            None,
            "1",
            "quit",
            "OpenSSH client ended unsuccessfully",
        ),
    ] {
        let mut frame = vec![0, 0, 0, 5, 2];
        frame.extend(version.to_be_bytes());
        fs::write(&hello, frame)?;
        if let Some(response) = response {
            fs::write(&reply, response)?;
        } else if reply.exists() {
            fs::remove_file(&reply)?;
        }
        fs::write(&commands, format!("{command}\n"))?;
        let result = Command::new(env!("CARGO_BIN_EXE_sftp-admin"))
            .args([
                "-p",
                "22223",
                "-o",
                "UserKnownHostsFile=fixture file",
                "fixture",
            ])
            .env("PATH", fixture.path())
            .env("MSS_ADMIN_TEST_HELLO", &hello)
            .env("MSS_ADMIN_TEST_REPLY", &reply)
            .env("MSS_ADMIN_TEST_EXIT", exit)
            .stdin(fs::File::open(&commands)?)
            .output()?;
        let error = String::from_utf8_lossy(&result.stderr);
        ensure!(
            !result.status.success() && error.contains(expected),
            "expected {expected:?}, got {} with {error:?}",
            result.status
        );
    }
    Ok(())
}
