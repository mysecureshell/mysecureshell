// SPDX-License-Identifier: GPL-2.0-only

use std::{os::unix::net::UnixStream, path::Path};

use super::*;

#[test]
fn transport_transfers_bytes_over_nonblocking_descriptors() {
    let (stream, mut peer) = UnixStream::pair().unwrap();
    let mut transport = Transport::new(
        stream.into(),
        Some(Duration::from_secs(1)),
        None,
        (1_000_000, 0),
    )
    .unwrap();
    assert_eq!(transport.read(&mut []).unwrap(), 0);
    assert_eq!(transport.write(&[]).unwrap(), 0);
    peer.write_all(b"input").unwrap();
    let mut input = [0; 5];
    transport.read_exact(&mut input).unwrap();
    assert_eq!(&input, b"input");
    transport.write_all(b"output").unwrap();
    transport.flush().unwrap();
    let mut output = [0; 6];
    peer.read_exact(&mut output).unwrap();
    assert_eq!(&output, b"output");
    drop(peer);
    assert_eq!(transport.read(&mut input).unwrap(), 0);
}

#[test]
fn wait_times_out_after_idle_or_session_deadline() {
    let (stream, _peer) = UnixStream::pair().unwrap();
    let mut transport =
        Transport::new(stream.into(), Some(Duration::from_millis(5)), None, (0, 0)).unwrap();
    assert_eq!(
        transport.read(&mut [0]).unwrap_err().kind(),
        io::ErrorKind::TimedOut
    );
    transport.deadline = Some(Instant::now());
    assert_eq!(
        transport.write(b"x").unwrap_err().kind(),
        io::ErrorKind::TimedOut
    );

    transport.deadline = Instant::now().checked_add(Duration::from_millis(3));
    transport.idle = None;
    transport.next_chunk = Instant::now();
    assert_eq!(
        transport.read(&mut [0]).unwrap_err().kind(),
        io::ErrorKind::TimedOut
    );
}

#[test]
fn per_direction_limits_can_bypass_only_the_shared_rate() {
    let settings = crate::tests::policy(
        Path::new("/"),
        "Upload 2k\nDownload 8k\nGlobalUpload 1k\nGlobalDownload 2k\nByPassGlobalUpload true",
    )
    .unwrap();
    assert_eq!(
        configured_rate(
            &settings,
            Opt::Upload,
            Opt::GlobalUpload,
            Opt::ByPassGlobalUpload
        ),
        (2048, 0)
    );
    assert_eq!(
        configured_rate(
            &settings,
            Opt::Download,
            Opt::GlobalDownload,
            Opt::ByPassGlobalDownload
        ),
        (8192, 2048)
    );
    assert_eq!(nonzero_duration(0), None);
    assert_eq!(nonzero_duration(5), Some(Duration::from_secs(5)));
}

#[test]
fn transport_reports_closed_output_and_invalid_input_descriptors() {
    let (stream, peer) = UnixStream::pair().unwrap();
    let mut output = Transport::new(stream.into(), None, None, (0, 0)).unwrap();
    drop(peer);
    assert_eq!(
        output.write(b"output").unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );

    let directory = tempfile::tempdir().unwrap();
    let descriptor = std::fs::File::open(directory.path()).unwrap();
    let mut input = Transport::new(descriptor.into(), None, None, (0, 0)).unwrap();
    assert_eq!(
        input.read(&mut [0]).unwrap_err().kind(),
        io::ErrorKind::IsADirectory
    );
}

#[test]
fn throttling_does_not_wait_beyond_the_session_deadline() {
    let (stream, _peer) = UnixStream::pair().unwrap();
    let now = Instant::now();
    let mut output = Transport::new(
        stream.into(),
        None,
        Some(now + Duration::from_secs(5)),
        (2, 0),
    )
    .unwrap();
    assert_eq!(output.write(b"two bytes").unwrap(), 1);
    output.deadline = Some(output.next_chunk);
    assert_eq!(
        output.write(b"another byte").unwrap_err().kind(),
        io::ErrorKind::TimedOut
    );
}

#[test]
fn global_rate_caps_chunks_even_without_a_per_session_limit() {
    let (stream, _peer) = UnixStream::pair().unwrap();
    let mut transport = Transport::new(stream.into(), None, None, (0, 10)).unwrap();
    assert!(transport.nanos_per_byte >= 100_000_000);
    assert_eq!(transport.write(b"limited chunk").unwrap(), 1);
}
