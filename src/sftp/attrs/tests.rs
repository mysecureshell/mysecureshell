// SPDX-License-Identifier: GPL-2.0-only

use std::{fs::File, io::ErrorKind};

use super::*;

#[test]
fn v3_attributes_decode_unsigned_times_and_ownership_flags() {
    let flags = SIZE | IDS | PERMISSIONS | ATIME;
    let mut frame = Reply::default();
    frame.u32(flags);
    frame.u64(42);
    frame.u32(1000);
    frame.u32(1001);
    frame.u32(0o640);
    frame.u32(1_600_000_000);
    frame.u32(1_600_000_100);
    let mut packet = Packet::new(frame.payload());
    let attrs = Changes::parse(&mut packet, 3).unwrap();
    packet.end().unwrap();
    assert_eq!(attrs.size, Some(42));
    assert_eq!(attrs.mode, Some(0o640));
    assert_eq!(attrs.atime, Some((1_600_000_000, 0)));
    assert_eq!(attrs.mtime, Some((1_600_000_100, 0)));
    assert!(!attrs.only_times_and_mode);
}

#[test]
fn v5_attributes_consume_optional_acl_bits_and_extended_fields() {
    let mut frame = Reply::default();
    frame.u32(ATIME | CTIME | MTIME | SUBSECONDS | ACL | BITS | EXTENDED);
    frame.byte(1);
    for value in [11, 12, 13] {
        frame.u64(value);
        frame.u32(10);
    }
    frame.string(b"acl").unwrap();
    frame.u32(4);
    frame.u32(1);
    frame.string(b"key").unwrap();
    frame.string(b"value").unwrap();
    let mut packet = Packet::new(frame.payload());
    let attrs = Changes::parse(&mut packet, 5).unwrap();
    packet.end().unwrap();
    assert_eq!(attrs.atime, Some((11, 10)));
    assert_eq!(attrs.mtime, Some((13, 10)));
    assert!(!attrs.only_times_and_mode);
}

#[test]
fn invalid_flags_subseconds_and_extension_counts_are_rejected() {
    let mut bad_subseconds = Reply::default();
    bad_subseconds.u32(ATIME | SUBSECONDS);
    bad_subseconds.byte(1);
    bad_subseconds.u64(100);
    bad_subseconds.u32(1_000_000_000);
    let mut too_many = Reply::default();
    too_many.u32(EXTENDED);
    too_many.byte(1);
    too_many.u32(65);
    for bytes in [
        0x1000_u32.to_be_bytes().as_slice(),
        bad_subseconds.payload(),
        too_many.payload(),
    ] {
        let Err(error) = Changes::parse(&mut Packet::new(bytes), 5) else {
            panic!("invalid attributes accepted");
        };
        assert_eq!(error.kind(), ErrorKind::InvalidData);
    }
}

#[test]
fn file_types_have_version_specific_metadata_tags() {
    let directory = tempfile::tempdir().unwrap();
    let file = File::create(directory.path().join("regular")).unwrap();
    let mut stat = rustix::fs::fstat(file).unwrap();
    for (kind, code) in [
        (FileType::RegularFile, 1),
        (FileType::Directory, 2),
        (FileType::Symlink, 3),
        (FileType::Socket, 6),
        (FileType::CharacterDevice, 7),
        (FileType::BlockDevice, 8),
        (FileType::Fifo, 9),
    ] {
        stat.st_mode = kind.as_raw_mode() | 0o640;
        let mut frame = Reply::default();
        encode(
            &mut frame,
            &stat,
            5,
            Some(PERMISSIONS | BITS),
            b".hidden",
            None,
        )
        .unwrap();
        let mut packet = Packet::new(frame.payload());
        assert_eq!(packet.u32().unwrap(), PERMISSIONS | BITS);
        assert_eq!(packet.byte().unwrap(), code);
        assert_eq!(packet.u32().unwrap(), stat.st_mode);
        assert_eq!(packet.u32().unwrap(), 4);
        packet.end().unwrap();
    }

    stat.st_mtime = -1;
    let mut frame = Reply::default();
    encode(&mut frame, &stat, 4, Some(MTIME), b"fifo", None).unwrap();
    let mut packet = Packet::new(frame.payload());
    assert_eq!(packet.u32().unwrap(), MTIME);
    assert_eq!(packet.byte().unwrap(), 4);
    assert_eq!(packet.u64().unwrap(), 0);
    packet.end().unwrap();
}

#[test]
fn acl_lookup_propagates_descriptor_errors() {
    use rustix::fs::{Mode, OFlags, open};

    let directory = tempfile::tempdir().unwrap();
    let descriptor = open(directory.path(), OFlags::PATH, Mode::empty()).unwrap();
    let stat = rustix::fs::fstat(&descriptor).unwrap();
    assert_eq!(
        read_acl(&descriptor, &stat).unwrap_err().raw_os_error(),
        Some(rustix::io::Errno::BADF.raw_os_error())
    );
}
