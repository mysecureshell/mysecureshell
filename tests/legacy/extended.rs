// SPDX-License-Identifier: GPL-2.0-only

use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use tempfile::TempDir;

use super::*;

struct Sandbox {
    directory: TempDir,
    _config: TempConfig,
}

impl Sandbox {
    fn new(options: &str) -> Result<Self> {
        require_fixture()?;
        let config = TempConfig::new()?;
        let directory = tempfile::tempdir_in(HOME)?;
        let account = User::from_name("test")?.context("no fixture account")?;
        chown(directory.path(), Some(account.uid), Some(account.gid))?;
        fs::write(
            CONFIG,
            format!(
                "<Default>\nHome {}\nVirtualChroot true\n{options}\n</Default>\n",
                directory.path().display()
            ),
        )?;
        Ok(Self {
            directory,
            _config: config,
        })
    }

    fn path(&self, name: &str) -> std::path::PathBuf {
        self.directory.path().join(name)
    }
}

fn extension(client: &mut Client, name: &[u8], args: &[u8]) -> Result<Frame> {
    let mut request = string(name)?;
    request.extend(args);
    client.request(200, &request)
}

fn list_path(client: &mut Client, path: &str) -> Result<Vec<u8>> {
    client.request(11, &string(path.as_bytes())?)?.handle()
}

fn get_attrs(client: &mut Client, handle: &[u8], flags: u32) -> Result<Attributes> {
    let mut request = handle.to_vec();
    if client.version >= 4 {
        request.extend(flags.to_be_bytes());
    }
    let mut reply = client.request(8, &request)?;
    ensure!(reply.kind == 105, "FSTAT returned {}", reply.kind);
    reply.decoder().attributes(client.version)
}

fn set_attrs(
    client: &mut Client,
    operation: u8,
    path_or_handle: &[u8],
    attrs: &[u8],
) -> Result<Frame> {
    let mut request = path_or_handle.to_vec();
    request.extend(attrs);
    client.request(operation, &request)
}

#[test]
#[ignore = "requires the isolated Linux/OpenSSH integration fixture"]
fn openssh_extensions_operate_on_the_same_files_as_standard_requests() -> Result<()> {
    let fixture = Sandbox::new("LogLevel 0")?;
    let mut sftp = Client::connect(5)?;
    sftp.upload("example.txt", b"0123456789", false)?;
    let handle = sftp.open("example.txt", false, false)?;
    let directory = list_path(&mut sftp, "/")?;
    let metadata = get_attrs(&mut sftp, &handle, 0x00c5)?;
    ensure!(
        metadata.size == Some(10) && metadata.kind == 1,
        "wrong file metadata"
    );
    ensure!(metadata.acl.len() == 3, "missing ordinary file ACL");
    ensure!(
        get_attrs(&mut sftp, &directory, 0xc5)?.kind == 2,
        "wrong directory metadata"
    );

    for (name, args, expected_len) in [
        (b"statvfs@openssh.com".as_slice(), string(b"/")?, 88),
        (b"fstatvfs@openssh.com", directory.clone(), 88),
        (b"fstatvfs@openssh.com", handle.clone(), 88),
        (b"space-available", string(b"/")?, 36),
    ] {
        let mut frame = extension(&mut sftp, name, &args)?;
        ensure!(
            frame.kind == 201 && frame.payload.len() == expected_len,
            "invalid filesystem stats"
        );
        let block_value = u64::from_be_bytes(frame.decoder().take(8)?.try_into()?);
        ensure!(block_value > 0, "missing filesystem block information");
    }

    extension(&mut sftp, b"fsync@openssh.com", &handle)?.success()?;
    ensure!(
        extension(&mut sftp, b"fsync@openssh.com", &directory)?.status()? == 9,
        "fsync accepted a directory"
    );
    let bytes = b"234";
    for (algorithm, expected) in [
        ("md5", md5::Md5::digest(bytes).to_vec()),
        ("sha1", sha1::Sha1::digest(bytes).to_vec()),
        ("sha224", sha2::Sha224::digest(bytes).to_vec()),
        ("sha256", sha2::Sha256::digest(bytes).to_vec()),
        ("sha384", sha2::Sha384::digest(bytes).to_vec()),
        ("sha512", sha2::Sha512::digest(bytes).to_vec()),
    ] {
        let mut request = handle.clone();
        request.extend(string(algorithm.as_bytes())?);
        request.extend(2_u64.to_be_bytes());
        request.extend(3_u64.to_be_bytes());
        request.extend(0_u32.to_be_bytes());
        let mut hash = extension(&mut sftp, b"check-file-handle", &request)?;
        ensure!(hash.kind == 201, "extension refused {algorithm}");
        let mut bytes = hash.decoder();
        ensure!(
            bytes.string()? == algorithm.as_bytes() && bytes.remaining == expected,
            "wrong digest"
        );
    }
    sftp.request(4, &handle)?.success()?;
    sftp.request(4, &directory)?.success()?;

    let mut args = string(b"example.txt")?;
    args.extend(string(b"hard.txt")?);
    extension(&mut sftp, b"hardlink@openssh.com", &args)?.success()?;
    ensure!(
        fs::metadata(fixture.path("example.txt"))?.ino()
            == fs::metadata(fixture.path("hard.txt"))?.ino(),
        "extension did not create a hard link"
    );

    sftp.upload("replace.txt", b"old content", false)?;
    let mut args = string(b"hard.txt")?;
    args.extend(string(b"replace.txt")?);
    extension(&mut sftp, b"posix-rename@openssh.com", &args)?.success()?;
    ensure!(
        !fixture.path("hard.txt").exists()
            && fs::read(fixture.path("replace.txt"))? == b"0123456789",
        "posix rename did not replace the target"
    );
    ensure!(
        extension(&mut sftp, b"unsupported@test", &[])?.status()? == 8,
        "unknown extension accepted"
    );
    Ok(())
}

#[test]
#[ignore = "requires the isolated Linux/OpenSSH integration fixture"]
fn metadata_changes_enforce_mode_and_time_policy() -> Result<()> {
    let fixture = Sandbox::new("MinimumRights 0400 0500\nMaximumRights 0660 0770")?;
    let mut sftp = Client::connect(4)?;
    sftp.upload("attrs.txt", b"original", false)?;
    let path = string(b"attrs.txt")?;
    let mut attrs = permissions(4, 4, 0o777, None, None)?;
    set_attrs(&mut sftp, 9, &path, &attrs)?.success()?;
    ensure!(
        fs::metadata(fixture.path("attrs.txt"))?.mode() & 0o777 == 0o660,
        "wrong capped mode"
    );

    attrs = 0x121_u32.to_be_bytes().to_vec();
    attrs.push(1);
    attrs.extend(3_u64.to_be_bytes());
    attrs.extend(1_600_000_000_u64.to_be_bytes());
    attrs.extend(123_000_000_u32.to_be_bytes());
    let mut writable = path.clone();
    writable.extend(3_u32.to_be_bytes());
    writable.extend(permissions(4, 0, 0, None, None)?);
    let handle = sftp.request(3, &writable)?.handle()?;
    set_attrs(&mut sftp, 10, &handle, &attrs)?.success()?;
    ensure!(
        fs::read(fixture.path("attrs.txt"))? == b"ori",
        "FSETSTAT did not truncate"
    );
    let stat = fs::metadata(fixture.path("attrs.txt"))?;
    ensure!(
        stat.mtime() == 1_600_000_000 && stat.mtime_nsec() == 123_000_000,
        "wrong timestamp"
    );
    sftp.request(4, &handle)?.success()?;

    let read = sftp.open("attrs.txt", false, false)?;
    ensure!(
        set_attrs(&mut sftp, 10, &read, &attrs)?.status()? == 3,
        "read handle allowed truncation"
    );
    let root = list_path(&mut sftp, ".")?;
    set_attrs(&mut sftp, 10, &root, &permissions(4, 4, 0o777, None, None)?)?.success()?;
    ensure!(
        set_attrs(&mut sftp, 10, &root, &attrs)?.status()? == 3,
        "directory could be truncated"
    );
    let owner = permissions(4, 0x80, 0, Some("test"), Some("test"))?;
    ensure!(
        set_attrs(&mut sftp, 9, &path, &owner)?.status()? == 8,
        "owner mutation accepted"
    );
    drop(sftp);

    let mut policy = fs::read_to_string(CONFIG)?;
    policy = policy.replace(
        "</Default>",
        "CanChangeRights false\nCanChangeTime false\n</Default>",
    );
    fs::write(CONFIG, policy)?;
    let mut limited = Client::connect(4)?;
    ensure!(
        set_attrs(
            &mut limited,
            9,
            &path,
            &permissions(4, 4, 0o600, None, None)?
        )?
        .status()?
            == 3,
        "permission mutation bypassed policy"
    );
    let mut times = 0x08_u32.to_be_bytes().to_vec();
    times.push(1);
    times.extend(1_600_000_000_u64.to_be_bytes());
    ensure!(
        set_attrs(&mut limited, 9, &path, &times)?.status()? == 3,
        "time mutation bypassed policy"
    );
    Ok(())
}

#[test]
#[ignore = "requires the isolated Linux/OpenSSH integration fixture"]
fn restrictions_apply_to_handles_paths_extensions_and_limits() -> Result<()> {
    let fixture = Sandbox::new(
        "DisableOverwrite true\nDisableMakeDir true\nDisableRemoveDir true\nDisableRemoveFile true\nDisableRename true\nDisableSymLink true\nDisableStatsFs true\nDisableSetAttribute true\nMaxReadFilesForUser 1\nMaxWriteFilesForUser 1\nMaxOpenFilesForUser 3\nLimitConnectionByUser 1",
    )?;
    let mut sftp = Client::connect(5)?;
    ensure!(
        Client::connect(5).is_err(),
        "per-user connection limit was ignored"
    );
    sftp.upload("original.txt", b"unchanged", false)?;
    ensure!(
        sftp.open_request("original.txt", true, false)?.status()? == 11,
        "existing file replaced"
    );
    let mut write_existing = string(b"original.txt")?;
    write_existing.extend(2_u32.to_be_bytes());
    write_existing.extend(2_u32.to_be_bytes());
    write_existing.extend(permissions(5, 0, 0, None, None)?);
    ensure!(
        sftp.request(3, &write_existing)?.status()? == 3,
        "overwrite policy accepted write access without creation"
    );
    let read = sftp.open("original.txt", false, false)?;
    ensure!(
        sftp.open_request("original.txt", false, false)?.status()? == 4,
        "read handle limit ignored"
    );
    let write = sftp.open("new.txt", true, false)?;
    ensure!(
        sftp.open_request("later.txt", true, false)?.status()? == 4,
        "write handle limit ignored"
    );
    let directory = list_path(&mut sftp, ".")?;
    ensure!(
        sftp.request(11, &string(b".")?)?.status()? == 4,
        "open handle limit ignored"
    );
    ensure!(
        sftp.open_request("over-limit.txt", true, false)?.status()? == 4
            && !fixture.path("over-limit.txt").exists(),
        "exceeding the handle limit created a file"
    );
    sftp.request(4, &write)?.success()?;
    sftp.request(4, &directory)?.success()?;
    sftp.request(4, &read)?.success()?;
    ensure!(
        sftp.request(4, &read)?.status()? == 9,
        "closed handle was accepted"
    );

    let file = string(b"original.txt")?;
    let mut rename = file.clone();
    rename.extend(string(b"moved.txt")?);
    rename.extend(0_u32.to_be_bytes());
    let mut link = string(b"link.txt")?;
    link.extend(file.clone());
    let mut mkdir = string(b"folder")?;
    mkdir.extend(permissions(5, 0, 0, None, None)?);
    for (op, args) in [
        (
            9,
            [&file[..], &permissions(5, 4, 0o644, None, None)?].concat(),
        ),
        (13, file),
        (14, mkdir),
        (15, string(b".")?),
        (18, rename),
        (20, link),
    ] {
        ensure!(
            sftp.request(op, &args)?.status()? == 3,
            "operation {op} bypassed policy"
        );
    }
    ensure!(
        extension(&mut sftp, b"statvfs@openssh.com", &string(b".")?)?.status()? == 3,
        "filesystem stats bypassed policy"
    );
    ensure!(
        fs::read(fixture.path("original.txt"))? == b"unchanged",
        "failed request modified data"
    );
    ensure!(
        sftp.request(201, &[])?.status()? == 8,
        "unknown packet type accepted"
    );
    ensure!(
        sftp.request(17, &[])?.status()? == 5,
        "incomplete STAT accepted"
    );
    Ok(())
}

#[test]
#[ignore = "requires the isolated Linux/OpenSSH integration fixture"]
fn connection_quotas_distinguish_server_account_and_source_address() -> Result<()> {
    require_fixture()?;
    let _config = TempConfig::new()?;
    let alternate = "127.0.0.2";

    for (directive, denied_user, denied_source, allowed_user, allowed_source) in [
        ("LimitConnectionByUser", "test", alternate, "test2", HOST),
        ("LimitConnectionByIP", "test2", HOST, "test", alternate),
        ("LimitConnection", "test2", alternate, "test2", alternate),
    ] {
        let total = directive == "LimitConnection";
        fs::write(CONFIG, format!("VirtualChroot true\n{directive} 1\n"))?;
        let active = Client::connect(3)?;
        ensure!(
            Client::connect_from(3, denied_user, denied_source).is_err(),
            "{directive} allowed {denied_user} at {denied_source}"
        );
        if !total {
            let mut independent = Client::connect_from(3, allowed_user, allowed_source)?;
            ensure!(
                independent.realpath(".")? == "/",
                "{directive} blocked an independent session"
            );
        }
        drop(active);
        let mut after_close = Client::connect_from(3, denied_user, denied_source)?;
        ensure!(
            after_close.realpath(".")? == "/",
            "{directive} did not release a closed session"
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires the isolated Linux/OpenSSH integration fixture"]
fn access_policy_blocks_data_operations_and_preserves_existing_files() -> Result<()> {
    let fixture = Sandbox::new("DisableReadFile true\nDisableWriteFile true\nDisableReadDir true")?;
    let existing = fixture.path("original.txt");
    let account = User::from_name("test")?.context("no fixture account")?;
    fs::write(&existing, b"preserve this")?;
    chown(&existing, Some(account.uid), Some(account.gid))?;
    fs::set_permissions(&existing, fs::Permissions::from_mode(0o644))?;
    let mut client = Client::connect(5)?;
    for (name, write) in [
        ("original.txt", false),
        ("original.txt", true),
        ("new.txt", true),
    ] {
        ensure!(
            client.open_request(name, write, false)?.status()? == 3,
            "open policy accepted {name} with write={write}"
        );
    }
    ensure!(
        client.request(11, &string(b".")?)?.status()? == 3,
        "directory listing was allowed"
    );
    let path = string(b"original.txt")?;
    let mut hardlink = path.clone();
    hardlink.extend(string(b"hard.txt")?);
    ensure!(
        extension(&mut client, b"hardlink@openssh.com", &hardlink)?.status()? == 3,
        "read/write policy allowed a hardlink"
    );
    let mut truncate = 1_u32.to_be_bytes().to_vec();
    truncate.push(1);
    truncate.extend(0_u64.to_be_bytes());
    ensure!(
        set_attrs(&mut client, 9, &path, &truncate)?.status()? == 3,
        "write policy allowed truncation via SETSTAT"
    );
    ensure!(
        fs::read(&existing)? == b"preserve this"
            && !fixture.path("hard.txt").exists()
            && !fixture.path("new.txt").exists(),
        "denied operations changed the directory"
    );
    Ok(())
}

#[test]
#[ignore = "requires the isolated Linux/OpenSSH integration fixture"]
fn charset_callbacks_and_forced_group_apply_on_transfer() -> Result<()> {
    let fixture = Sandbox::new(
        r#"Charset iso-8859-15
ForceUser test
ForceGroup group6
DirFakeMode 0400
CallbackUpload 'touch "$LAST_FILE_PATH.uploaded"'
CallbackDownload 'touch "$LAST_FILE_PATH.downloaded"'"#,
    )?;
    let mut sftp = Client::connect(4)?;
    sftp.upload("café.txt", b"sample", false)?;
    let mut folder = string(b"folder")?;
    folder.extend(permissions(4, 0, 0, None, None)?);
    sftp.request(14, &folder)?.success()?;
    ensure!(
        sftp.download("café.txt", false)? == b"sample",
        "encoded name failed"
    );
    let disk_name = std::ffi::OsStr::from_bytes(b"caf\xe9.txt");
    let disk_name_uploaded = std::ffi::OsStr::from_bytes(b"caf\xe9.txt.uploaded");
    let disk_name_downloaded = std::ffi::OsStr::from_bytes(b"caf\xe9.txt.downloaded");
    let directory = fixture.directory.path();
    let group = Group::from_name("group6")?.context("missing fixture group")?;
    ensure!(
        fs::metadata(directory.join(disk_name))?.gid() == group.gid.as_raw()
            && fs::metadata(fixture.path("folder"))?.gid() == group.gid.as_raw(),
        "forced group not applied"
    );
    ensure!(
        directory.join(disk_name_uploaded).is_file()
            && directory.join(disk_name_downloaded).is_file(),
        "configured callbacks did not receive the file path"
    );
    let listing = sftp.list(".")?;
    ensure!(
        listing.get("café.txt").and_then(|entry| entry.mode) == Some(0o100400),
        "fake mode not applied"
    );
    ensure!(
        listing.get(".").and_then(|entry| entry.mode) == Some(0o040500),
        "directory lost search permission"
    );
    drop(sftp);

    let policy = fs::read_to_string(CONFIG)?;
    fs::write(CONFIG, policy.replace("ForceUser test", "ForceUser test2"))?;
    let mut limited = Client::connect(4)?;
    ensure!(
        limited
            .open_request("forbidden.txt", true, false)?
            .status()?
            == 3,
        "unprivileged ownership change allowed"
    );
    ensure!(
        !fixture.path("forbidden.txt").exists(),
        "rejected transfer created data"
    );
    drop(limited);

    fs::write(
        CONFIG,
        policy.replace("ForceGroup group6", "ForceGroup root"),
    )?;
    let mut limited = Client::connect(4)?;
    ensure!(
        limited
            .open_request("wrong-group.txt", true, false)?
            .status()?
            == 3,
        "session was able to assign a group outside the account"
    );
    ensure!(
        !fixture.path("wrong-group.txt").exists(),
        "rejected group change created data"
    );
    Ok(())
}

fn run_tool(program: &str, args: &[&str], success: bool, message: &str) -> Result<String> {
    let output = Command::new(Path::new("/usr/bin").join(program))
        .args(args)
        .output()?;
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    ensure!(
        output.status.success() == success && combined.contains(message),
        "{program} {args:?}: {combined}"
    );
    Ok(combined)
}

#[test]
#[ignore = "requires the isolated Linux/OpenSSH integration fixture"]
fn cli_diagnostics_and_legacy_stop_marker_are_observable() -> Result<()> {
    let _fixture = Sandbox::new("")?;
    for (program, flags, expected) in [
        ("mysecureshell", &["--help"][..], "Usage:"),
        ("mysecureshell", &["--version"], "MySecureShell is version"),
        ("sftp-state", &["--help"], "Usage:"),
        ("sftp-user", &[], "Usage:"),
        ("sftp-user", &["create", "--help"], "USERNAME"),
        ("sftp-kill", &[], "Usage:"),
        ("sftp-admin", &["--help"], "Usage:"),
        ("sftp-who", &["--help"], "Usage:"),
        ("sftp-verif", &["--help"], "Usage:"),
    ] {
        run_tool(program, flags, true, expected)?;
    }

    for (program, flags, expected) in [
        (
            "mysecureshell",
            &["--unknown"][..],
            "unexpected argument '--unknown'",
        ),
        ("mysecureshell", &["--config"], "a value is required"),
        (
            "mysecureshell",
            &["--config", CONFIG, "--config", CONFIG],
            "cannot be used multiple times",
        ),
        ("mysecureshell", &["-c"], "a value is required"),
        (
            "mysecureshell",
            &["--configtest", "-c", "sftp-server"],
            "cannot be used with",
        ),
        (
            "mysecureshell",
            &["--configtest", "--convert-config", CONFIG, "/tmp/test.yaml"],
            "cannot be used with",
        ),
        (
            "mysecureshell",
            &["--convert-config", CONFIG],
            "2 values required",
        ),
        (
            "mysecureshell",
            &["--convert-config", CONFIG, "/tmp/test.yaml", "extra"],
            "unexpected argument 'extra'",
        ),
        ("mysecureshell", &[], "Shell access is disabled"),
        ("mysecureshell", &["-c", "sftp-server"], "unprivileged user"),
        ("sftp-state", &["something"], "invalid value 'something'"),
        (
            "sftp-verif",
            &["not-a-flag"],
            "unexpected argument 'not-a-flag'",
        ),
        ("sftp-user", &["create", "-invalid"], "invalid account name"),
        (
            "sftp-user",
            &["delete", "root"],
            "not managed by MySecureShell",
        ),
        (
            "sftp-user",
            &["delete", "mss-unknown-user"],
            "account does not exist",
        ),
        ("sftp-who", &["--while", "0"], "invalid value '0'"),
        (
            "sftp-who",
            &["--while", "invalid"],
            "invalid value 'invalid'",
        ),
        ("sftp-who", &["--wrong"], "unexpected argument '--wrong'"),
        (
            "sftp-user",
            &["list", "extra"],
            "unexpected argument 'extra'",
        ),
    ] {
        run_tool(program, flags, false, expected)?;
    }
    run_tool(
        "mysecureshell",
        &["-v", "--configtest"],
        true,
        "Config is valid.",
    )?;
    run_tool(
        "sftp-verif",
        &["--config", CONFIG],
        true,
        "Verification Tool",
    )?;
    let utility = Path::new("/usr/bin/sftp-kill");
    fs::set_permissions(utility, fs::Permissions::from_mode(0o644))?;
    let unsafe_mode = run_tool(
        "sftp-verif",
        &[],
        false,
        "unsafe executable ownership or mode",
    );
    fs::set_permissions(utility, fs::Permissions::from_mode(0o755))?;
    unsafe_mode?;
    let moved_utility = utility.with_extension("fixture-backup");
    fs::rename(utility, &moved_utility)?;
    let missing = run_tool("sftp-verif", &[], false, "missing sftp-kill");
    fs::rename(moved_utility, utility)?;
    missing?;

    let relative = tempfile::tempdir()?;
    let conversion = Command::new("/usr/bin/mysecureshell")
        .args(["--convert-config", CONFIG, "converted.yaml"])
        .current_dir(relative.path())
        .output()?;
    ensure!(
        conversion.status.success() && relative.path().join("converted.yaml").is_file(),
        "conversion did not publish to the relative destination"
    );
    let legacy_marker = Path::new("/etc/sftp.shut");
    fs::write(legacy_marker, [])?;
    fs::set_permissions(legacy_marker, fs::Permissions::from_mode(0o666))?;
    let invalid = run_tool(
        "sftp-state",
        &["status"],
        false,
        "invalid administrative stop marker",
    );
    fs::set_permissions(legacy_marker, fs::Permissions::from_mode(0o644))?;
    invalid?;
    run_tool("sftp-state", &["status"], true, "Server is down")?;
    run_tool("sftp-state", &["active"], true, "online")?;
    ensure!(
        !legacy_marker.exists(),
        "legacy stop marker was not cleared"
    );
    run_tool("sftp-state", &["shutdown"], true, "Server is down")?;
    run_tool("sftp-state", &["shutdown"], true, "Server is down")?;
    run_tool("sftp-state", &["force-reload"], true, "online")?;
    run_tool("sftp-state", &[], true, "Server is up")?;
    let mut session = Client::connect(3)?;
    let stopped = run_tool("sftp-state", &["stop", "-yes"], true, "Server is down");
    run_tool("sftp-state", &["start"], true, "online")?;
    stopped?;
    ensure!(
        session.receive().is_err(),
        "legacy -yes did not close the active session"
    );
    Ok(())
}

#[test]
#[ignore = "requires the isolated Linux/OpenSSH integration fixture"]
fn shell_delegation_and_config_selector_use_effective_account_policy() -> Result<()> {
    let _fixture = Sandbox::new("")?;
    let _stored = TempConfig::new()?;
    for (policy, expected) in [
        ("Shell relative", "absolute path"),
        (
            "Shell /usr/bin/mysecureshell",
            "cannot refer to mysecureshell",
        ),
        ("Shell /etc/passwd", "execute /etc/passwd"),
        ("DisableAccount true", "account is disabled"),
        ("ExpireDate '2000-01-01 01:00:00'", "account is expired"),
    ] {
        fs::write(CONFIG, policy)?;
        run_tool("mysecureshell", &["-c", "true"], false, expected)?;
    }
    fs::write(CONFIG, "Shell /bin/sh")?;
    run_tool(
        "mysecureshell",
        &["-c", "printf", "delegated"],
        true,
        "delegated",
    )?;

    let selector = Path::new("/etc/mysecureshell/config-path");
    let store = selector.parent().context("selector directory missing")?;
    fs::create_dir_all(store)?;
    for invalid in [
        "relative",
        "/etc/ssh/sftp_config\n/etc/second",
        "/tmp/file\0",
    ] {
        fs::write(selector, invalid)?;
        fs::set_permissions(selector, fs::Permissions::from_mode(0o644))?;
        run_tool(
            "mysecureshell",
            &["--configtest"],
            false,
            "one absolute path",
        )?;
    }
    fs::remove_file(selector)?;
    fs::create_dir(selector)?;
    run_tool("mysecureshell", &["--configtest"], false, "regular file")?;
    fs::remove_dir(selector)?;

    fs::set_permissions(CONFIG, fs::Permissions::from_mode(0o666))?;
    let invalid = run_tool("sftp-verif", &[], false, "unsafe configuration permissions");
    let rejected = Client::connect(3).is_err();
    fs::set_permissions(CONFIG, fs::Permissions::from_mode(0o644))?;
    invalid?;
    ensure!(rejected, "session accepted a writable configuration");

    let directory = tempfile::tempdir_in("/var/lib/mss-rust-test")?;
    let policy = directory.path().join("sftp_config");
    fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o777))?;
    fs::copy(CONFIG, &policy)?;
    fs::write(selector, policy.as_os_str().as_bytes())?;
    fs::set_permissions(selector, fs::Permissions::from_mode(0o644))?;
    let rejected = Client::connect(3).is_err();
    fs::remove_file(selector)?;
    ensure!(
        rejected,
        "session accepted a policy under a writable parent"
    );

    let fallback = Path::new("/etc/sshd/sftp_config");
    fs::create_dir_all(fallback.parent().context("no fallback parent")?)?;
    fs::rename(CONFIG, fallback)?;
    let result = run_tool("mysecureshell", &["--configtest"], true, "Shell = /bin/sh");
    fs::rename(fallback, CONFIG)?;
    result?;
    Ok(())
}

fn remote_admin(commands: &[u8]) -> Result<std::process::Output> {
    let mut child = Command::new("/usr/bin/sftp-admin")
        .args([
            "-F",
            "/dev/null",
            "-p",
            PORT,
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "UserKnownHostsFile=/var/lib/mss-rust-test/known_hosts",
            "-o",
            "IdentitiesOnly=yes",
            "-i",
            "/var/lib/mss-rust-test/id_ed25519",
            &format!("test@{HOST}"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().context("admin stdin missing")?;
    input.write_all(commands)?;
    drop(input);
    Ok(child.wait_with_output()?)
}

#[test]
#[ignore = "requires the isolated Linux/OpenSSH integration fixture"]
fn online_and_offline_admin_responses_respect_role_and_os_permissions() -> Result<()> {
    let fixture = Sandbox::new("")?;
    let initial = fs::read_to_string(CONFIG)?;
    let log_file = fixture.path("events.log");
    let user = User::from_name("test")?.context("no fixture account")?;
    fs::write(&log_file, b"earlier event\nrecorded event\n")?;
    chown(&log_file, Some(user.uid), Some(user.gid))?;
    fs::set_permissions(&log_file, fs::Permissions::from_mode(0o640))?;

    ensure!(
        !remote_admin(b"list\n")?.status.success(),
        "normal user negotiated admin protocol"
    );
    fs::write(
        CONFIG,
        format!(
            "{initial}\nLogLevel 0\n<User test>\nIsAdmin true\nLogFile {}\n</User>\n<User test2>\nHome /home/test2\n</User>\n",
            log_file.display()
        ),
    )?;
    let admin = remote_admin(
        b"help\nunknown\nkill invalid\nlist\nserver\nlog 15\nkill 2147483647\nserver stop\nquit\n",
    )?;
    let stderr = String::from_utf8_lossy(&admin.stderr);
    ensure!(
        stderr.contains("unrecognized subcommand 'unknown'")
            && stderr.contains("invalid value 'invalid'"),
        "missing administrative command diagnostics: {stderr}"
    );
    let stdout = String::from_utf8(admin.stdout)?;
    for expected in [
        "Commands:",
        "Name: test",
        "Server is online.",
        "recorded event",
        "Done.",
        "Permission denied",
    ] {
        ensure!(
            admin.status.success() && stdout.contains(expected),
            "missing {expected}: {stdout}"
        );
    }
    ensure!(
        !stdout.contains("earlier event"),
        "administration returned more than the requested log tail"
    );

    let mut existing = Client::connect(3)?;
    let admin = remote_admin(b"kill 0\nquit\n")?;
    ensure!(
        admin.status.success() && String::from_utf8_lossy(&admin.stdout).contains("Done."),
        "administrator failed to disconnect a session owned by the account"
    );
    ensure!(existing.receive().is_err(), "session was not disconnected");

    let mut other = Client::connect_from(3, "test2", HOST)?;
    let listing = run_tool("sftp-who", &["--sftp-kill"], true, " test2")?;
    let pid = listing
        .lines()
        .find_map(|line| line.strip_suffix(" test2"))
        .context("other session was not listed")?;
    let admin = remote_admin(format!("kill {pid}\nquit\n").as_bytes())?;
    ensure!(
        admin.status.success()
            && String::from_utf8_lossy(&admin.stdout).contains("Permission denied"),
        "administrator process was able to disconnect another UID"
    );
    ensure!(
        other.realpath(".")? == "/",
        "the other account lost its session"
    );
    drop(other);

    fs::write(
        CONFIG,
        format!("{initial}\nIsAdmin true\nLogLevel 0\nLogFile /dev/null\n"),
    )?;
    let admin = remote_admin(b"log 1\nquit\n")?;
    ensure!(
        admin.status.success()
            && String::from_utf8_lossy(&admin.stdout).contains("Permission denied"),
        "remote administrator accepted a nonregular log"
    );

    run_tool("sftp-state", &["stop"], true, "Server is down")?;
    fs::write(CONFIG, format!("{initial}\nIsSimpleAdmin true\n"))?;
    let admin = remote_admin(b"server\nlog 10\nkill 0\nserver start\n")?;
    let still_stopped = run_tool("sftp-state", &["status"], true, "Server is down");
    run_tool("sftp-state", &["start"], true, "online")?;
    still_stopped?;
    let stdout = String::from_utf8(admin.stdout)?;
    ensure!(
        admin.status.success()
            && stdout.contains("Server is offline.")
            && stdout.matches("Operation unsupported").count() == 3,
        "wrong read-only admin response: {stdout}"
    );
    Ok(())
}

#[test]
#[ignore = "requires the isolated Linux/OpenSSH integration fixture"]
fn session_lifetime_and_logging_use_the_selected_policy() -> Result<()> {
    use std::{os::unix::net::UnixDatagram, time::Duration};

    let _fixture = Sandbox::new(
        "SftpProtocol 3\nIdleTimeOut 1\nConnectionMaxLife 15\nExpireDate '2099-01-02 12:00:00'\nLogSyslog true",
    )?;
    let socket_path = Path::new("/dev/log");
    ensure!(
        !socket_path.exists(),
        "unexpected syslog service in fixture"
    );
    let socket = UnixDatagram::bind(socket_path)?;
    fs::set_permissions(socket_path, fs::Permissions::from_mode(0o666))?;
    socket.set_read_timeout(Some(Duration::from_secs(2)))?;
    let result = (|| -> Result<()> {
        let mut client = Client::connect(3)?;
        let mut buffer = [0; 1024];
        let size = socket.recv(&mut buffer)?;
        ensure!(
            buffer
                .get(..size)
                .context("invalid datagram size")?
                .ends_with(b"Connected"),
            "connection not logged to syslog"
        );
        ensure!(client.receive().is_err(), "idle session remained connected");
        Ok(())
    })();
    drop(socket);
    fs::remove_file(socket_path)?;
    result?;

    let config = fs::read_to_string(CONFIG)?;
    fs::write(
        CONFIG,
        config.replace("LogSyslog true", "DisableAccount true"),
    )?;
    ensure!(
        Client::connect(3).is_err(),
        "disabled account negotiated SFTP"
    );
    fs::write(
        CONFIG,
        config.replace("LogSyslog true", "LogFile /dev/null"),
    )?;
    ensure!(Client::connect(3).is_err(), "nonregular log accepted");

    let local_subsystem = || {
        Command::new("/usr/sbin/runuser")
            .args([
                "-u",
                "test",
                "--",
                "/usr/bin/mysecureshell",
                "-c",
                "sftp-server",
            ])
            .env_remove("SSH_CONNECTION")
            .stdin(Stdio::null())
            .output()
    };
    let without_syslog = config.replace("LogSyslog true", "LogLevel 0");
    fs::write(CONFIG, &without_syslog)?;
    let local = local_subsystem()?;
    ensure!(
        local.status.success() && local.stdout.is_empty(),
        "local subsystem failed without an SSH peer: {}",
        String::from_utf8_lossy(&local.stderr)
    );
    fs::write(CONFIG, without_syslog.replace("2099-01-02", "2000-01-02"))?;
    let expired = local_subsystem()?;
    ensure!(
        !expired.status.success()
            && expired.stdout.is_empty()
            && String::from_utf8_lossy(&expired.stderr).contains("account is expired"),
        "expired account was not rejected by the SFTP subsystem"
    );
    Ok(())
}

#[test]
#[ignore = "requires the isolated Linux/OpenSSH integration fixture"]
fn negotiation_rejects_unsupported_versions_and_caps_higher_versions() -> Result<()> {
    let _fixture = Sandbox::new("SftpProtocol 4")?;
    let mut empty = Client::start()?;
    empty.output.take();
    ensure!(empty.receive().is_err(), "empty transport got a reply");
    ensure!(
        empty.child.wait()?.success(),
        "empty transport did not close normally"
    );

    for (kind, version) in [(2, 4_u32), (1, 2), (1, 254)] {
        let mut client = Client::start()?;
        client.send(kind, &version.to_be_bytes())?;
        ensure!(
            client.receive().is_err(),
            "unsupported negotiation got a reply"
        );
        ensure!(
            !client.child.wait()?.success(),
            "invalid handshake exited successfully"
        );
    }

    let mut client = Client::start()?;
    client.send(1, &5_u32.to_be_bytes())?;
    let mut reply = client.receive()?;
    ensure!(
        reply.kind == 2 && reply.decoder().u32()? == 4,
        "server did not enforce the version cap"
    );
    Ok(())
}

#[test]
#[ignore = "requires the isolated Linux/OpenSSH integration fixture"]
fn downloads_frame_bounded_data_short_reads_and_eof() -> Result<()> {
    let fixture = Sandbox::new("")?;
    let limit = 128 * 1024;
    let mut file = vec![b'a'; limit];
    file.extend(b"tail");
    fs::write(fixture.path("binary.txt"), &file)?;
    fs::write(fixture.path("text.txt"), b"first\r\nsecond\r\n")?;
    let mut client = Client::connect(4)?;

    let file_handle = client.open("binary.txt", false, false)?;
    let text_handle = client.open("text.txt", false, true)?;
    for (handle, offset, expected) in [
        (&file_handle, 0_u64, &file[..limit]),
        (&file_handle, u64::try_from(limit)?, b"tail".as_slice()),
        (&text_handle, 0, b"first\nsecond\n"),
    ] {
        let mut request = handle.clone();
        request.extend(offset.to_be_bytes());
        request.extend(u32::MAX.to_be_bytes());
        let mut reply = client.request(5, &request)?;
        ensure!(reply.kind == 103, "expected a data packet");
        let mut data = reply.decoder();
        ensure!(
            data.string()? == expected && data.remaining.is_empty(),
            "wrong data or unexpected padding"
        );
    }
    for (handle, offset) in [
        (&file_handle, u64::try_from(file.len())?),
        (&text_handle, 0),
    ] {
        let mut request = handle.clone();
        request.extend(offset.to_be_bytes());
        request.extend(64_u32.to_be_bytes());
        ensure!(
            client.request(5, &request)?.status()? == 1,
            "read did not reach EOF"
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires the isolated Linux/OpenSSH integration fixture"]
fn transfers_validate_handle_kinds_and_preserve_text_and_file_metadata() -> Result<()> {
    let fixture = Sandbox::new("ShowLinksAsLinks true\nMaxReadFilesForUser 3")?;
    let mut client = Client::connect(4)?;
    client.upload("text.txt", b"first\r\nsecond\r\n", true)?;
    ensure!(
        fs::read(fixture.path("text.txt"))? == b"first\nsecond\n",
        "text upload did not normalize CRLF"
    );
    let directory = list_path(&mut client, ".")?;
    let read = client.open("text.txt", false, false)?;
    let write = client.open("writable.txt", true, false)?;
    let mut read_request = directory.clone();
    read_request.extend(0_u64.to_be_bytes());
    read_request.extend(16_u32.to_be_bytes());
    let mut write_request = read.clone();
    write_request.extend(0_u64.to_be_bytes());
    write_request.extend(string(b"unexpected")?);
    let mut hash_request = write.clone();
    hash_request.extend(string(b"sha256")?);
    hash_request.extend(0_u64.to_be_bytes());
    hash_request.extend(0_u64.to_be_bytes());
    hash_request.extend(0_u32.to_be_bytes());

    for (op, argument) in [
        (5, read_request),
        (6, write_request),
        (12, read.clone()),
        (4, string(b"x")?),
    ] {
        ensure!(
            client.request(op, &argument)?.status()? == 9,
            "invalid handle for operation {op} accepted"
        );
    }
    ensure!(
        extension(&mut client, b"check-file-handle", &hash_request)?.status()? == 9,
        "checksum accepted a write-only handle"
    );
    for handle in [&directory, &read, &write] {
        client.request(4, handle)?.success()?;
    }
    let file = string(b"text.txt")?;
    let mut truncate = 1_u32.to_be_bytes().to_vec();
    truncate.push(1);
    truncate.extend(5_u64.to_be_bytes());
    set_attrs(&mut client, 9, &file, &truncate)?.success()?;
    ensure!(
        fs::read(fixture.path("text.txt"))? == b"first",
        "SETSTAT did not truncate"
    );
    let mut symlink = string(b"link.txt")?;
    symlink.extend(string(b"text.txt")?);
    client.request(20, &symlink)?.success()?;
    ensure!(
        fs::read_link(fixture.path("link.txt"))? == Path::new("text.txt"),
        "wrong link target"
    );

    for index in 0..36 {
        fs::write(fixture.path(&format!("batch-{index:02}")), [])?;
    }
    let invalid_name = fixture
        .directory
        .path()
        .join(std::ffi::OsStr::from_bytes(b"bad-\xff"));
    fs::write(&invalid_name, [])?;
    let listing = client.list(".")?;
    ensure!(
        (0..36).all(|index| listing.contains_key(&format!("batch-{index:02}")))
            && listing.keys().all(|name| !name.starts_with("bad-")),
        "multi-page directory listing lost files or included an unrepresentable name"
    );
    drop(client);
    fs::remove_file(invalid_name)?;

    let mut legacy_client = Client::connect(3)?;
    ensure!(
        legacy_client.request(4, &write)?.status()? == 4,
        "v3 must use a generic failure for an invalid handle"
    );
    ensure!(
        legacy_client.list(".")?.contains_key("link.txt"),
        "v3 did not list the link"
    );
    let mut v5_client = Client::connect(5)?;
    let mut rename = file.clone();
    rename.extend(string(b"moved.txt")?);
    rename.extend(0x8000_u32.to_be_bytes());
    ensure!(
        v5_client.request(18, &rename)?.status()? == 8,
        "unknown rename flags were accepted"
    );
    ensure!(
        fixture.path("text.txt").is_file() && !fixture.path("moved.txt").exists(),
        "rename modified files"
    );
    Ok(())
}

#[test]
#[ignore = "requires the isolated Linux/OpenSSH integration fixture"]
fn checksum_requests_respect_file_bounds_and_supported_algorithms() -> Result<()> {
    let fixture = Sandbox::new("")?;
    let mut client = Client::connect(5)?;
    client.upload("hash.txt", b"document", false)?;
    let path = string(b"hash.txt")?;
    for (algorithm, offset, expected_status) in [("unknown", 0_u64, 8), ("sha256", 9, 1)] {
        let mut arguments = path.clone();
        arguments.extend(string(algorithm.as_bytes())?);
        arguments.extend(offset.to_be_bytes());
        arguments.extend(0_u64.to_be_bytes());
        arguments.extend(0_u32.to_be_bytes());
        ensure!(
            extension(&mut client, b"check-file-name", &arguments)?.status()? == expected_status,
            "wrong checksum status for {algorithm} at {offset}"
        );
    }

    // A sparse file exercises the published bound without allocating hundreds of MB.
    fs::OpenOptions::new()
        .write(true)
        .open(fixture.path("hash.txt"))?
        .set_len(512 * 1024 * 1024 + 1)?;
    let mut arguments = path;
    arguments.extend(string(b"sha256")?);
    arguments.extend(0_u64.to_be_bytes());
    arguments.extend(0_u64.to_be_bytes());
    arguments.extend(0_u32.to_be_bytes());
    ensure!(
        extension(&mut client, b"check-file-name", &arguments)?.status()? == 8,
        "checksum size cap was ignored"
    );
    Ok(())
}

#[test]
#[ignore = "requires the isolated Linux/OpenSSH integration fixture"]
fn session_registry_lists_only_live_records_and_rechecks_runtime_permissions() -> Result<()> {
    use std::io::BufRead;

    let _fixture = Sandbox::new("")?;
    let _active = Client::connect(3)?;
    let records = Path::new("/run/mysecureshell/sessions");
    let wrong_entries = tempfile::tempdir()?;
    std::os::unix::fs::symlink(wrong_entries.path(), records.join("symlink.yaml"))?;
    fs::create_dir(records.join("directory.yaml"))?;
    fs::write(records.join("malformed.yaml"), b"pid: not-a-number")?;
    fs::write(records.join("oversized.yaml"), [b' '; 8193])?;
    fs::write(records.join("ignored.txt"), b"not a session")?;

    let result = (|| -> Result<()> {
        let listing = run_tool("sftp-who", &["-v", "--sftp-kill"], true, " test")?;
        ensure!(
            listing.lines().count() == 1,
            "wrong registry output: {listing}"
        );
        let mut watch = Command::new("/usr/bin/sftp-who")
            .arg("--while")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut reader = BufReader::new(watch.stdout.take().context("missing watch stdout")?);
        let mut first = String::new();
        reader.read_line(&mut first)?;
        ensure!(first.contains("1 clients"), "wrong watch output: {first}");
        fs::set_permissions(records, fs::Permissions::from_mode(0o777))?;
        let completion = watch.wait_with_output();
        fs::set_permissions(records, fs::Permissions::from_mode(0o1777))?;
        let completion = completion?;
        ensure!(
            !completion.status.success()
                && String::from_utf8_lossy(&completion.stderr).contains("mode 1777"),
            "watch did not recheck registry permissions"
        );
        let lock = "/run/mysecureshell/lock";
        fs::set_permissions(lock, fs::Permissions::from_mode(0o666))?;
        let invalid = run_tool("sftp-state", &["stop"], false, "runtime lock");
        fs::set_permissions(lock, fs::Permissions::from_mode(0o644))?;
        invalid?;
        Ok(())
    })();
    for file in [
        "symlink.yaml",
        "malformed.yaml",
        "oversized.yaml",
        "ignored.txt",
    ] {
        fs::remove_file(records.join(file))?;
    }
    fs::remove_dir(records.join("directory.yaml"))?;
    result
}

#[test]
#[ignore = "requires the isolated Linux/OpenSSH integration fixture"]
fn stat_reports_named_group_acl_with_the_effective_access_mask() -> Result<()> {
    let fixture = Sandbox::new("")?;
    let mut client = Client::connect(5)?;
    client.upload("acl.txt", b"acl fixture", false)?;
    check(
        Command::new("setfacl")
            .args(["-m", "u:test2:rwx,g:group6:rwx,m::r--"])
            .arg(fixture.path("acl.txt")),
    )?;
    let mut request = string(b"acl.txt")?;
    request.extend(0x00c5_u32.to_be_bytes());
    let mut reply = client.request(17, &request)?;
    ensure!(reply.kind == 105, "STAT returned {}", reply.kind);
    let attrs = reply.decoder().attributes(5)?;
    for name in ["test2", "group6"] {
        ensure!(
            attrs
                .acl
                .iter()
                .any(|entry| entry.3 == name && entry.2 == 1),
            "ACL mask was not applied to {name}: {:?}",
            attrs.acl
        );
    }
    Ok(())
}
