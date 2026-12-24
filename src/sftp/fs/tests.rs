// SPDX-License-Identifier: GPL-2.0-only

use std::io::{Read, Write};

use super::*;

#[test]
fn create_home_and_resolve_virtual_absolute_names() {
    let directory = tempfile::tempdir().unwrap();
    let home = directory.path().join("created-home");
    let policy = crate::tests::policy(&home, "CreateHome true\nVirtualChroot true").unwrap();
    let files = Filesystem::new(&policy).unwrap();
    assert!(home.is_dir());
    assert_eq!(files.realpath(Path::new(""), &policy).unwrap(), b"/");
    let missing = files.path(b"/folder", &policy).unwrap();
    assert_eq!(files.realpath(&missing, &policy).unwrap(), b"/folder");
    files.mkdir(&missing, Mode::RWXU, &policy).unwrap();
    assert_eq!(files.realpath(&missing, &policy).unwrap(), b"/folder/");

    let target = files.path(b"/a.txt", &policy).unwrap();
    let mut created = files
        .open_file(
            &target,
            OFlags::CREATE | OFlags::WRONLY,
            Mode::RUSR | Mode::WUSR,
            &policy,
        )
        .unwrap();
    created.write_all(b"existing inode").unwrap();
    let same_inode = created.metadata().unwrap().ino();
    use std::os::unix::fs::MetadataExt;
    drop(created);
    let link = files.path(b"/a-link.txt", &policy).unwrap();
    files.symlink(b"/a.txt", &link, &policy).unwrap();
    assert_eq!(files.readlink(&link, &policy).unwrap(), b"/a.txt");
    assert_eq!(
        FileType::from_raw_mode(files.stat(&link, false, &policy).unwrap().st_mode),
        FileType::Symlink
    );
    let reread = files
        .open_file(&link, OFlags::RDONLY, Mode::empty(), &policy)
        .unwrap();
    assert_eq!(reread.metadata().unwrap().ino(), same_inode);
    assert_eq!(files.realpath(&link, &policy).unwrap(), b"/a.txt");
    assert!(files.symlink(b"a\0.txt", &link, &policy).is_err());
    assert!(files.path(b"a\0.txt", &policy).is_err());
}

#[test]
fn hard_links_and_rename_preserve_data_and_exclusive_destinations() {
    let directory = tempfile::tempdir().unwrap();
    let home = directory.path();
    let policy = crate::tests::policy(home, "StayAtHome true").unwrap();
    let files = Filesystem::new(&policy).unwrap();
    fs::write(home.join("one"), b"one").unwrap();
    fs::write(home.join("two"), b"two").unwrap();
    let one = Path::new("one");
    let two = Path::new("two");
    let linked = Path::new("linked");
    files.hardlink(one, linked, &policy).unwrap();
    assert_eq!(fs::read(home.join(linked)).unwrap(), b"one");
    assert_eq!(
        files
            .rename(linked, two, false, &policy)
            .unwrap_err()
            .kind(),
        io::ErrorKind::AlreadyExists
    );
    files.rename(linked, two, true, &policy).unwrap();
    assert_eq!(fs::read(home.join(two)).unwrap(), b"one");
    assert!(!home.join(linked).exists());
}

#[test]
fn stable_descriptors_accept_regular_files_and_reject_fifo_reads() {
    let directory = tempfile::tempdir().unwrap();
    let home = directory.path();
    let policy = crate::tests::policy(home, "VirtualChroot true").unwrap();
    let files = Filesystem::new(&policy).unwrap();
    let kind = Path::new("queue");
    nix::unistd::mkfifo(&home.join(kind), nix::sys::stat::Mode::S_IRUSR).unwrap();
    let descriptor = files.open_descriptor(kind, OFlags::PATH, &policy).unwrap();
    assert_eq!(
        FileType::from_raw_mode(fstat(descriptor).unwrap().st_mode),
        FileType::Fifo
    );
    assert_eq!(
        files
            .open_descriptor(kind, OFlags::RDONLY, &policy)
            .unwrap_err()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(
        files
            .open_file(kind, OFlags::RDONLY, Mode::empty(), &policy)
            .unwrap_err()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
    let regular = Path::new("regular");
    fs::write(home.join(regular), b"payload").unwrap();
    let mut read = files
        .open_file(regular, OFlags::RDONLY, Mode::empty(), &policy)
        .unwrap();
    let mut bytes = Vec::new();
    read.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"payload");
}

#[test]
fn configured_profiles_apply_to_each_path_operation() {
    let directory = tempfile::tempdir().unwrap();
    let home = directory.path();
    let policy = crate::tests::policy(
        home,
        "StayAtHome true\nIgnoreHidden true\n<FileSpec files>\nOrder DenyAllow\nDeny '^disabled'\n</FileSpec>\nApplyFileSpec files",
    ).unwrap();
    let files = Filesystem::new(&policy).unwrap();
    assert_eq!(
        files.path(b".hidden/file", &policy).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    assert_eq!(
        files.path(b"disabled.txt", &policy).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(
        files.path(b"../parent", &policy).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(
        files.path(b"dir/../visible", &policy).unwrap(),
        Path::new("visible")
    );
    assert_eq!(
        files.path(b"/outside-fixture", &policy).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
}

#[test]
fn confined_home_uses_absolute_paths_without_exposing_other_homes() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path().join("home");
    fs::create_dir(&home).unwrap();
    let outside = fixture.path().join("other-home.txt");
    fs::write(&outside, b"another account").unwrap();
    fs::write(home.join("own.txt"), b"own data").unwrap();
    std::os::unix::fs::symlink(&outside, home.join("outside-link")).unwrap();
    let policy = crate::tests::policy(&home, "StayAtHome true").unwrap();
    let files = Filesystem::new(&policy).unwrap();

    let own = home.join("own.txt");
    let relative = files.path(own.as_os_str().as_bytes(), &policy).unwrap();
    assert_eq!(
        files.realpath(&relative, &policy).unwrap(),
        own.as_os_str().as_bytes()
    );
    assert_eq!(
        files
            .path(outside.as_os_str().as_bytes(), &policy)
            .unwrap_err()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(
        files
            .readlink(Path::new("outside-link"), &policy)
            .unwrap_err()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
}
