// SPDX-License-Identifier: GPL-2.0-only

use super::*;

#[test]
fn frame_round_trip() {
    let mut bytes = Vec::new();
    let reply = Reply::new(101, 42);
    reply.write(&mut bytes).unwrap();
    let mut decoded = Vec::new();
    assert!(read_frame(&mut bytes.as_slice(), &mut decoded).unwrap());
    let mut packet = Packet::new(&decoded);
    assert_eq!(packet.byte().unwrap(), 101);
    assert_eq!(packet.u32().unwrap(), 42);
    packet.end().unwrap();
}

#[test]
fn oversized_frame_is_rejected_before_allocation() {
    let bytes = u32::MAX.to_be_bytes();
    let mut payload = Vec::new();
    assert!(read_frame(&mut bytes.as_slice(), &mut payload).is_err());
    assert!(payload.is_empty());
}

#[test]
fn packet_types_round_trip_and_reject_trailing_fields() {
    let mut reply = Reply::default();
    reply.u64(u64::MAX);
    reply.string(b"example").unwrap();
    reply.byte(7);
    let mut packet = Packet::new(reply.payload());
    assert_eq!(packet.u64().unwrap(), u64::MAX);
    assert_eq!(packet.string(7).unwrap(), b"example");
    assert_eq!(packet.end().unwrap_err().kind(), io::ErrorKind::InvalidData);
    assert_eq!(packet.byte().unwrap(), 7);
    packet.end().unwrap();
    assert!(packet.u32().is_err());
    let mut bounded = Packet::new(reply.payload());
    bounded.u64().unwrap();
    assert!(bounded.string(6).is_err());
}

#[test]
fn frame_distinguishes_eof_truncation_and_invalid_length() {
    let mut payload = Vec::new();
    assert!(!read_frame(&mut b"".as_slice(), &mut payload).unwrap());
    for mut bytes in [b"\x00\x00".as_slice(), b"\x00\x00\x00\x02\x01"] {
        assert_eq!(
            read_frame(&mut bytes, &mut payload).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }
    assert_eq!(
        read_frame(&mut b"\x00\x00\x00\x00".as_slice(), &mut payload)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    let mut reply = Reply::default();
    reply.raw(&vec![0; MAX_PACKET + 1]);
    let mut output = Vec::new();
    assert_eq!(
        reply.write(&mut output).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert!(output.is_empty());
}

#[test]
fn direct_field_encoding_reports_the_bytes_written() {
    let mut reply = Reply::new(103, 42);
    let count = reply.reserve_u32();
    reply
        .string_with(MAX_DATA, |data| {
            data[..3].copy_from_slice(b"abc");
            Ok(3)
        })
        .unwrap();
    reply.string_with(16, |_| Ok(0)).unwrap();
    reply.set_u32(count, 2).unwrap();
    let mut packet = Packet::new(reply.payload());
    assert_eq!(packet.byte().unwrap(), 103);
    assert_eq!(packet.u32().unwrap(), 42);
    assert_eq!(packet.u32().unwrap(), 2);
    assert_eq!(packet.string(MAX_DATA).unwrap(), b"abc");
    assert_eq!(packet.string(MAX_DATA).unwrap(), b"");
    packet.end().unwrap();
}

#[test]
fn rejected_field_keeps_the_existing_frame_bytes() {
    let mut reply = Reply::new(103, 42);
    let original = reply.payload().to_vec();
    let mut called = false;
    for capacity in [MAX_PACKET, usize::MAX] {
        let error = reply
            .string_with(capacity, |_| {
                called = true;
                Ok(0)
            })
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
    assert!(!called);
    let failure = reply
        .string_with(4, |data| {
            data.copy_from_slice(b"data");
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        })
        .unwrap_err();
    assert_eq!(failure.kind(), io::ErrorKind::PermissionDenied);
    assert!(reply.string_with(1, |_| Ok(2)).is_err());
    assert!(reply.set_u32(2, 0).is_err());
    assert_eq!(reply.payload(), original);
}
