// SPDX-License-Identifier: GPL-2.0-only

use std::path::Path;

use super::*;

#[test]
fn opens_translate_client_access_and_valid_dispositions() {
    for (access, version_flags, expected, read, write) in [
        (None, 3, OFlags::RDWR, true, true),
        (
            None,
            0x4e,
            OFlags::WRONLY | OFlags::CREATE | OFlags::APPEND,
            false,
            true,
        ),
        (Some(1), 2, OFlags::RDONLY, true, false),
        (
            Some(3),
            1,
            OFlags::RDWR | OFlags::CREATE | OFlags::TRUNC,
            true,
            true,
        ),
        (Some(2), 3, OFlags::WRONLY | OFlags::CREATE, false, true),
        (
            Some(2),
            0,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
            false,
            true,
        ),
        (
            Some(2),
            4,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::TRUNC,
            false,
            true,
        ),
    ] {
        let request = OpenRequest::parse(access, version_flags).ok().unwrap();
        assert_eq!(request.flags, expected);
        assert_eq!((request.read, request.write), (read, write));
    }
    assert!(matches!(
        OpenRequest::parse(Some(1), 5),
        Err(Failure::Malformed)
    ));
    assert!(matches!(
        OpenRequest::parse(Some(3), 64),
        Err(Failure::Unsupported)
    ));
    assert!(matches!(
        OpenRequest::parse(None, 0x100),
        Err(Failure::Unsupported)
    ));
    assert!(matches!(
        OpenRequest::parse(None, 0x11),
        Err(Failure::Denied)
    ));
    assert!(matches!(
        OpenRequest::parse(Some(0), 2),
        Err(Failure::Denied)
    ));
}

#[test]
fn open_flags_preserve_text_and_unknown_bit_handling() {
    let legacy = OpenRequest::parse(None, 0x41).ok().unwrap();
    assert!(legacy.read && legacy.text);
    let current = OpenRequest::parse(Some(0x81), 0x22).ok().unwrap();
    assert!(current.read && current.text && !current.write);
    assert!(matches!(
        OpenRequest::parse(Some(3), 0x45),
        Err(Failure::Malformed)
    ));
}

#[test]
fn names_round_trip_and_reject_invalid_encodings() {
    let utf8 = crate::tests::policy(Path::new("/"), "").unwrap();
    assert_eq!(input_name(b"\xff", 3, &utf8).unwrap().as_ref(), b"\xff");
    assert!(input_name(b"\xff", 4, &utf8).is_err());
    assert!(output_name(b"\xff", 5, &utf8).is_err());
    let latin = crate::tests::policy(Path::new("/"), "Charset iso-8859-15").unwrap();
    assert_eq!(
        input_name("été".as_bytes(), 5, &latin).unwrap().as_ref(),
        b"\xe9t\xe9"
    );
    assert_eq!(
        output_name(b"\xe9t\xe9", 5, &latin).unwrap().as_ref(),
        "été".as_bytes()
    );
    assert!(input_name("東京".as_bytes(), 5, &latin).is_err());
}

#[test]
fn text_transfer_borrows_unchanged_data_and_compacts_crlf() {
    let unchanged = b"one\ntwo\r";
    assert!(matches!(crlf_to_lf(unchanged), Cow::Borrowed(value) if value == unchanged));
    let input = b"one\r\ntwo\r\r\nthree\r\n";
    let expected = b"one\ntwo\r\nthree\n";
    assert!(matches!(crlf_to_lf(input), Cow::Owned(value) if value == expected));
    let mut frame = *input;
    let first = crlf_position(&frame).unwrap();
    let length = compact_crlf(&mut frame, first);
    assert_eq!(&frame[..length], expected);
}

#[test]
fn timestamps_preserve_precision_and_reject_out_of_range_values() {
    let time = filesystem_time(Some((1_600_000_000, 99))).ok().unwrap();
    assert_eq!(time.tv_sec, 1_600_000_000);
    assert_eq!(time.tv_nsec, 99);
    assert_eq!(
        filesystem_time(None).ok().unwrap().tv_nsec,
        rustix::fs::UTIME_OMIT
    );
    assert!(matches!(
        filesystem_time(Some((u64::MAX, 0))),
        Err(Failure::Malformed)
    ));
}

#[test]
fn filesystem_failures_map_to_stable_wire_statuses() {
    for (error, v3, v5) in [
        (rustix::io::Errno::NOENT, 2, 2),
        (rustix::io::Errno::EXIST, 4, 11),
        (rustix::io::Errno::LOOP, 3, 3),
        (rustix::io::Errno::IO, 4, 4),
    ] {
        let failure = Failure::from(error);
        assert_eq!(failure.status(3).0, v3);
        assert_eq!(failure.status(5).0, v5);
    }
}
