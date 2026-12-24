// SPDX-License-Identifier: GPL-2.0-only

use super::{Arguments, join_command, sftp_command};
use clap::Parser;
use std::{
    ffi::{OsStr, OsString},
    os::unix::ffi::OsStrExt,
};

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

#[test]
fn shell_command_consumes_the_remaining_arguments_verbatim() {
    let args = Arguments::try_parse_from([
        "mysecureshell",
        "--config",
        "/etc/ssh/sftp_config",
        "-c",
        "printf",
        "--",
        "--configtest",
    ])
    .unwrap();
    assert!(!args.check);
    assert_eq!(
        join_command(&args.command.unwrap()).unwrap(),
        "printf -- --configtest"
    );

    let args = Arguments::try_parse_from([
        OsStr::new("mysecureshell"),
        OsStr::new("-c"),
        OsStr::from_bytes(b"printf '\xff'"),
    ])
    .unwrap();
    assert_eq!(
        join_command(&args.command.unwrap()).unwrap().as_bytes(),
        b"printf '\xff'"
    );
    assert!(join_command(&[OsString::new()]).is_err());
}

#[test]
fn conversion_accepts_one_source_destination_pair() {
    let base = ["mysecureshell", "--convert-config", "legacy", "policy.yaml"];
    let args = Arguments::try_parse_from(base).unwrap();
    let paths = args.convert_config.unwrap();
    assert_eq!(paths[0], std::path::Path::new("legacy"));
    assert_eq!(paths[1], std::path::Path::new("policy.yaml"));
    assert!(
        Arguments::try_parse_from(base.into_iter().chain([
            "--convert-config",
            "another",
            "another.yaml"
        ]))
        .is_err()
    );
}
