// SPDX-License-Identifier: GPL-2.0-only
#![cfg(target_os = "linux")]

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{BufReader, Read, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

use anyhow::{Context, Result, bail, ensure};
use nix::unistd::{Group, User, chown};
use roxmltree::{Document, Node};
use sha2::Digest;

#[path = "legacy/extended.rs"]
mod extended;

const HOME: &str = "/home/test";
const CONFIG: &str = "/etc/ssh/sftp_config";
const HOST: &str = "127.0.0.1";
const PORT: &str = "22223";

#[test]
#[ignore = "requires the isolated Linux/OpenSSH integration fixture"]
fn migrate_all_historical_xml_scenarios() -> Result<()> {
    require_fixture()?;
    let mut fixtures = fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests"))?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("test_") && name.ends_with(".xml"))
        })
        .collect::<Vec<_>>();
    fixtures.sort();
    ensure!(fixtures.len() == 54, "expected all 54 historical fixtures");
    let mut version = 3;
    let mut failures = Vec::new();
    for fixture in fixtures {
        let data = fs::read_to_string(&fixture)?;
        let document = Document::parse(&data)?;
        let label = fixture
            .file_name()
            .context("missing fixture name")?
            .to_string_lossy();
        match run(document.root_element(), &mut version) {
            Ok(()) => println!("{label} passed"),
            Err(error) => {
                let text = format!("{label} {error:#}");
                println!("{text}");
                failures.push(text);
            }
        }
    }
    for (path, expected) in [
        ("/tmp/sftp-server-300.log", true),
        ("/tmp/sftp-server-900.log", false),
    ] {
        let nonempty = fs::metadata(path).is_ok_and(|metadata| metadata.len() > 0);
        if nonempty != expected {
            failures.push(format!("unexpected contents in {path}"));
        }
    }
    ensure!(
        failures.is_empty(),
        "{} failures\n{}",
        failures.len(),
        failures.join("\n")
    );
    Ok(())
}

#[test]
#[ignore = "requires the isolated Linux/OpenSSH integration fixture"]
fn use_legacy_then_explicitly_activate_converted_yaml() -> Result<()> {
    require_fixture()?;
    let legacy = TempConfig::new()?;
    fs::write(
        CONFIG,
        format!(
            "<Default>\nHome {HOME}\nVirtualChroot true\n</Default>\n<Group group6>\nDisableWriteFile true\n</Group>\n"
        ),
    )?;
    let destination = Path::new("/var/lib/mss-rust-test/config.yaml");
    ensure!(!destination.exists(), "stale test YAML");
    check(
        Command::new("/usr/bin/mysecureshell")
            .args(["--convert-config", CONFIG])
            .arg(destination),
    )?;
    fs::set_permissions(destination, fs::Permissions::from_mode(0o644))?;
    check(
        Command::new("/usr/bin/mysecureshell")
            .arg("--configtest")
            .arg("--config")
            .arg(destination),
    )?;
    let before = Client::connect(3)?.realpath(".")?;
    let selector = Path::new("/etc/mysecureshell/config-path");
    fs::create_dir_all(selector.parent().context("selector's parent")?)?;
    fs::write(selector, destination.as_os_str().as_encoded_bytes())?;
    let mut selected = Client::connect(3)?;
    ensure!(
        selected.realpath(".")? == before,
        "changed realpath after conversion"
    );
    let denied = selected
        .open("blocked.txt", false, false)
        .context("open read fixture");
    ensure!(denied.is_err(), "unexpected file");
    let response = selected.open_request("blocked.txt", true, false)?;
    ensure!(response.status()? == 3, "YAML policy allowed a write");
    drop(selected);
    fs::write(destination, "version: 1\nrules: {not: a-sequence}")?;
    ensure!(
        Client::connect(3).is_err(),
        "invalid active YAML fell back to the legacy file"
    );
    fs::remove_file(selector)?;
    fs::remove_file(destination)?;
    drop(legacy);
    Ok(())
}

#[test]
#[ignore = "requires the isolated Linux/OpenSSH integration fixture"]
fn verify_administration_and_account_policy() -> Result<()> {
    require_fixture()?;
    let _legacy = TempConfig::new()?;
    fs::write(CONFIG, "<Default>\nIsAdmin true\n</Default>\n")?;
    let mut session = Client::connect(3)?;
    assert_who("idle")?;

    let mut admin = Command::new("/usr/bin/sftp-admin")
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
            "-i",
            "/var/lib/mss-rust-test/id_ed25519",
            &format!("test@{HOST}"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut command = admin.stdin.take().context("missing remote admin stdin")?;
    command.write_all(b"list\nserver\nquit\n")?;
    drop(command);
    let response = admin.wait_with_output()?;
    ensure!(response.status.success(), "remote admin failed");
    let response = String::from_utf8(response.stdout)?;
    ensure!(
        response.contains("Name: test") && response.contains("Server is online."),
        "incomplete admin response {response}"
    );

    check(Command::new("/usr/bin/sftp-kill").arg("test"))?;
    ensure!(
        session.realpath(".").is_err(),
        "session was not disconnected"
    );
    fs::write(
        CONFIG,
        "<Default>\nExpireDate \"2000-01-01 00:00:00\"\n</Default>\n",
    )?;
    ensure!(Client::connect(3).is_err(), "expired account connected");

    let account = "mss-rust-fixture";
    check(Command::new("/usr/bin/sftp-user").args(["create", account]))?;
    let accounts = Command::new("/usr/bin/sftp-user").arg("list").output()?;
    ensure!(
        accounts.status.success()
            && String::from_utf8(accounts.stdout)?
                .lines()
                .any(|name| name == account),
        "new service account not listed"
    );
    check(Command::new("/usr/bin/sftp-user").args(["delete", account]))?;
    ensure!(
        User::from_name(account)?.is_none(),
        "test account was not deleted"
    );
    Ok(())
}

fn require_fixture() -> Result<()> {
    ensure!(
        Path::new("/.dockerenv").is_file() && Path::new("/run/mss-rust-test").is_file(),
        "run the test inside the disposable OpenSSH fixture"
    );
    Ok(())
}

struct TempConfig(Vec<u8>);

impl TempConfig {
    fn new() -> Result<Self> {
        Ok(Self(fs::read(CONFIG)?))
    }
}

impl Drop for TempConfig {
    fn drop(&mut self) {
        let _ = fs::write(CONFIG, &self.0);
    }
}

fn run(node: Node<'_, '_>, version: &mut u32) -> Result<()> {
    match node.tag_name().name() {
        "testers.SftpConfigurationBackup" => {
            let from = property(node, "oldConfig")?;
            let to = property(node, "newConfig")?;
            fs::copy(from, to)?;
            if value(node, "deleteOldConfig") == Some("true") {
                fs::remove_file(from)?;
            }
        }
        "testers.SftpConfiguration" => {
            ensure!(
                property(node, "configFile")? == CONFIG,
                "unexpected configuration path"
            );
            *version = property(node, "protocolVersion")?.parse()?;
            fs::write(CONFIG, property(node, "newConfig")?)?;
        }
        "testers.LocalFileSystem" => local_files(node)?,
        "testers.SftpListDir" if value(node, "mustFail") == Some("true") => {
            if let Ok(mut client) = Client::connect(*version) {
                ensure!(
                    client.list(property(node, "path")?).is_err(),
                    "restricted listing succeeded"
                );
            }
        }
        "testers.SftpListDir" => {
            let mut client = Client::connect(*version)?;
            let result = client.list(property(node, "path")?)?;
            let wanted = child(node, "wantedFiles")?;
            let expected: Vec<_> = wanted.children().filter(Node::is_element).collect();
            ensure!(
                result.len() == expected.len(),
                "listing differs: got {:?}, expected {:?}",
                result.keys().collect::<Vec<_>>(),
                expected
                    .iter()
                    .map(|item| value(*item, "file"))
                    .collect::<Vec<_>>()
            );
            for item in expected {
                let name = property(item, "file")?;
                let attrs = result
                    .get(name)
                    .with_context(|| format!("{name:?} not listed"))?;
                let expected = if name == ".." && property(node, "path")? == "/.." {
                    // A virtual root exposes its own metadata for "..", not that of the
                    // host directory above it.
                    let root = child(node, "wantedFiles")?
                        .children()
                        .find(|item| value(*item, "file") == Some("."))
                        .context("missing virtual root entry")?;
                    child(root, "attributes")?
                } else {
                    child(item, "attributes")?
                };
                compare_attributes(attrs, expected)?;
            }
        }
        "testers.SftpSession" => {
            let steps = child(node, "steps")?;
            let mut client = None;
            for step in steps.children().filter(Node::is_element) {
                let expected = child(step, "resultExcepted")?;
                match property(step, "className")? {
                    "SshFxpInit" => {
                        let requested = property(expected, "version")?.parse()?;
                        client = Some(Client::connect(requested)?);
                    }
                    "SshFxpOpenDir" => {
                        let args = child(step, "params")?;
                        let path = property(args, "java.lang.String")?;
                        let request = string(path.as_bytes())?;
                        let reply = client
                            .as_mut()
                            .context("session was not initialized")?
                            .request(11, &request)?;
                        ensure!(
                            reply.status()? == property(expected, "status")?.parse::<u32>()?,
                            "unexpected OPENDIR status for {path}"
                        );
                    }
                    step => bail!("unknown session step {step:?}"),
                }
            }
        }
        "testers.SftpDownloadFile" => {
            let mut client = Client::connect(*version)?;
            let path = property(node, "file")?;
            let text = value(node, "isTextFile") == Some("true");
            if value(node, "mustFail") == Some("true") {
                ensure!(
                    client.open(path, false, text).is_err(),
                    "restricted download succeeded"
                );
            } else {
                let bytes = client.download(path, text)?;
                let expected = fs::read(property(node, "originalPath")?)?;
                compare_content(bytes, expected, text)?;
            }
        }
        "testers.SftpUploadFile" => {
            let mut client = Client::connect(*version)?;
            let original = fs::read(property(node, "sourceFile")?)?;
            let text = value(node, "isTextFile") == Some("true");
            let repetitions = value(node, "doTimes").unwrap_or("1").parse::<u32>()?;
            for _ in 0..repetitions {
                client.upload(property(node, "destinationFile")?, &original, text)?;
                let result = fs::read(property(node, "destinationPath")?)?;
                compare_content(result, original.clone(), text)?;
            }
        }
        "testers.SftpRename" => {
            let mut client = Client::connect(*version)?;
            let source = property(node, "oldpath")?;
            let destination = property(node, "newPath")?;
            let mut args = string(source.as_bytes())?;
            args.extend(string(destination.as_bytes())?);
            if *version >= 5 {
                args.extend(
                    value(node, "flags")
                        .unwrap_or("0")
                        .parse::<u32>()?
                        .to_be_bytes(),
                );
            }
            client.request(18, &args)?.success()?;
            client.stat(destination, 4)?;
        }
        "testers.SftpRealPath" => {
            let mut client = Client::connect(*version)?;
            let result = client.realpath(property(node, "path")?)?;
            ensure!(
                result == property(node, "expectedPath")?,
                "unexpected path {result:?}"
            );
        }
        "testers.SftpCreateAndRemoveSymLink" => {
            let mut client = Client::connect(*version)?;
            let link = property(node, "linkPath")?;
            let target = property(node, "targetPath")?;
            let mut args = string(link.as_bytes())?;
            args.extend(string(target.as_bytes())?);
            client.request(20, &args)?.success()?;
            let request = string(link.as_bytes())?;
            let name = client.request(19, &request)?.one_name()?;
            ensure!(name == target, "unexpected symlink target {name:?}");
            if value(node, "remove") != Some("false") {
                client.request(13, &request)?.success()?;
            }
        }
        "testers.SftpCreateAndRemoveDir" => {
            let mut client = Client::connect(*version)?;
            let path = property(node, "path")?;
            let mut request = string(path.as_bytes())?;
            let attrs = child(node, "attributes")?;
            let flags = property(attrs, "flags")?.parse::<u32>()?;
            let mode = property(attrs, "permissions")?.parse::<u32>()?;
            request.extend(permissions(
                *version,
                flags,
                mode,
                value(attrs, "owner"),
                value(attrs, "group"),
            )?);
            client.request(14, &request)?.success()?;
            let after = client.stat(path, flags)?;
            compare_attributes(&after, child(node, "afterMkDirAttributes").unwrap_or(attrs))?;
            client.request(15, &string(path.as_bytes())?)?.success()?;
        }
        "testers.SftpStatFile" => {
            let mut client = Client::connect(*version)?;
            let flags = property(node, "flags")?.parse()?;
            let attrs = client.stat(property(node, "file")?, flags)?;
            compare_attributes(&attrs, child(node, "expected")?)?;
        }
        "testers.SftpExtFileHashing" => {
            let mut client = Client::connect(*version)?;
            let mut request = string(b"check-file-name")?;
            request.extend(string(property(node, "file")?.as_bytes())?);
            let algorithm = property(node, "algorithm")?;
            request.extend(string(algorithm.as_bytes())?);
            request.extend([0; 20]);
            let frame = client.request(200, &request)?;
            ensure!(
                frame.kind == 201,
                "unexpected checksum response {}",
                frame.kind
            );
            let mut payload = Decode::new(&frame.payload);
            ensure!(
                payload.string()? == algorithm.as_bytes(),
                "changed checksum algorithm"
            );
            let expected = fs::read(property(node, "originalPath")?)?;
            let digest = match algorithm {
                "md5" => md5::Md5::digest(expected).to_vec(),
                _ => bail!("unknown fixture checksum"),
            };
            ensure!(payload.remaining == digest, "checksum differs");
        }
        kind => bail!("unhandled historical scenario {kind}"),
    }
    Ok(())
}

fn local_files(root: Node<'_, '_>) -> Result<()> {
    let path = Path::new(property(root, "deleteBefore")?);
    ensure!(
        path == Path::new(HOME).join("tests"),
        "refusing to alter unexpected fixture directory"
    );
    if path.exists() {
        fs::remove_dir_all(path)?;
    }
    for entry in child(root, "content")?.children().filter(Node::is_element) {
        let source = entry.text().context("empty filesystem fixture")?;
        let parts: Vec<_> = source.split(':').collect();
        let kind = parts.first().context("missing fixture kind")?;
        let path = Path::new(parts.get(1).context("missing fixture path")?);
        ensure!(
            path.starts_with(Path::new(HOME).join("tests")),
            "unexpected fixture path"
        );
        let mode = u32::from_str_radix(parts.get(2).context("missing fixture mode")?, 8)?;
        match *kind {
            "d" => fs::create_dir_all(path)?,
            "f" => {
                let (generator, length) = parts
                    .get(5)
                    .context("missing fixture contents")?
                    .split_once(',')
                    .context("missing fixture file size")?;
                let length = length.parse::<usize>()?;
                let mut file = File::create(path)?;
                let alphabet: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ\n";
                let bytes: Vec<_> = if generator == "random_binary" {
                    (0..length).map(|i| (i % 251) as u8).collect()
                } else {
                    alphabet.iter().copied().cycle().take(length).collect()
                };
                file.write_all(&bytes)?;
            }
            _ => bail!("unknown filesystem fixture kind {kind}"),
        }
        let owner = parts
            .get(3)
            .filter(|name| !name.is_empty())
            .unwrap_or(&"root");
        let group = parts
            .get(4)
            .filter(|name| !name.is_empty())
            .unwrap_or(&"root");
        let owner = User::from_name(owner)?
            .context("missing fixture account")?
            .uid;
        let group = Group::from_name(group)?
            .context("missing fixture group")?
            .gid;
        chown(path, Some(owner), Some(group))?;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
        if let Some(acl) = parts.get(6).filter(|value| !value.is_empty()) {
            let acl = acl.replace(',', ":");
            check(Command::new("setfacl").arg("-m").arg(acl).arg(path))?;
        }
    }
    Ok(())
}

fn compare_content(result: Vec<u8>, expected: Vec<u8>, text: bool) -> Result<()> {
    if text {
        ensure!(
            String::from_utf8_lossy(&result).replace("\r\n", "\n")
                == String::from_utf8_lossy(&expected).replace("\r\n", "\n"),
            "text content differs"
        );
    } else {
        ensure!(
            result == expected,
            "binary content differs, got {} bytes, expected {}",
            result.len(),
            expected.len()
        );
    }
    Ok(())
}

#[derive(Default)]
struct Attributes {
    flags: u32,
    kind: u8,
    size: Option<u64>,
    uid: Option<String>,
    gid: Option<String>,
    mode: Option<u32>,
    bits: Option<u32>,
    acl: Vec<(u32, u32, u32, String)>,
}

fn compare_attributes(actual: &Attributes, expected: Node<'_, '_>) -> Result<()> {
    let file_type = value(expected, "type").unwrap_or("0").parse::<u8>()?;
    let flags = property(expected, "flags")?.parse::<u32>()?;
    ensure!(
        actual.flags & flags == flags,
        "attribute flags {}, expected {flags}",
        actual.flags
    );
    ensure!(
        actual.kind == file_type,
        "unexpected file type {}",
        actual.kind
    );
    if let Some(mode) = actual.mode.filter(|_| flags & 4 != 0) {
        ensure!(
            mode == property(expected, "permissions")?.parse::<u32>()?,
            "unexpected mode {mode:o}"
        );
    }
    if let Some(size) = actual.size.filter(|_| flags & 1 != 0)
        && (file_type == 1 || actual.mode.is_some_and(|mode| mode & 0o170000 == 0o100000))
    {
        ensure!(
            size == property(expected, "size")?.parse::<u64>()?,
            "unexpected regular file size {size}"
        );
    }
    if let Some(user) = actual.uid.as_ref().filter(|_| flags & (2 | 0x80) != 0) {
        ensure!(
            user == property(expected, "owner")?,
            "unexpected owner {user}"
        );
    }
    if let Some(group) = actual.gid.as_ref().filter(|_| flags & (2 | 0x80) != 0) {
        ensure!(
            group == property(expected, "group")?,
            "unexpected group {group}"
        );
    }
    if let Some(bits) = actual.bits.filter(|_| flags & 0x200 != 0) {
        ensure!(
            bits == property(expected, "attrib")?.parse::<u32>()?,
            "unexpected attribute bits {bits}"
        );
    }
    if let Ok(acl) = child(expected, "acl") {
        let entries = acl
            .children()
            .filter(Node::is_element)
            .map(|node| -> Result<_> {
                Ok((
                    property(node, "ace_type")?.parse::<u32>()?,
                    property(node, "ace_flag")?.parse::<u32>()?,
                    property(node, "ace_mask")?.parse::<u32>()?,
                    property(node, "who")?.to_owned(),
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        ensure!(
            actual.acl == entries,
            "ACL differs {:?} versus {:?}",
            actual.acl,
            entries
        );
    }
    Ok(())
}

struct Client {
    child: Child,
    input: BufReader<ChildStdout>,
    output: Option<ChildStdin>,
    version: u32,
    next_id: u32,
}

impl Client {
    fn connect(version: u32) -> Result<Self> {
        Self::connect_from(version, "test", HOST)
    }

    fn connect_from(version: u32, account: &str, source: &str) -> Result<Self> {
        let mut client = Self::start_from(account, source)?;
        client.send(1, &version.to_be_bytes())?;
        let mut message = client.receive()?;
        let negotiated = message.decoder().u32()?;
        ensure!(
            message.kind == 2 && negotiated == version,
            "server negotiated {negotiated}, expected {version}"
        );
        client.version = negotiated;
        Ok(client)
    }

    fn start() -> Result<Self> {
        Self::start_from("test", HOST)
    }

    fn start_from(account: &str, source: &str) -> Result<Self> {
        let mut child = Command::new("ssh")
            .args([
                "-F",
                "/dev/null",
                "-p",
                PORT,
                "-b",
                source,
                "-o",
                "BatchMode=yes",
                "-o",
                "StrictHostKeyChecking=yes",
                "-o",
                "UserKnownHostsFile=/var/lib/mss-rust-test/known_hosts",
                "-o",
                "IdentitiesOnly=yes",
                "-o",
                "ConnectTimeout=3",
                "-i",
                "/var/lib/mss-rust-test/id_ed25519",
                "-s",
                &format!("{account}@{HOST}"),
                "sftp",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let input = BufReader::new(child.stdout.take().context("missing test SSH stdout")?);
        let output = child.stdin.take().context("missing test SSH stdin")?;
        Ok(Self {
            child,
            input,
            output: Some(output),
            version: 3,
            next_id: 0,
        })
    }

    fn send(&mut self, kind: u8, data: &[u8]) -> Result<()> {
        let output = self.output.as_mut().context("client stdin is closed")?;
        output.write_all(&u32::try_from(data.len() + 1)?.to_be_bytes())?;
        output.write_all(&[kind])?;
        output.write_all(data)?;
        Ok(())
    }

    fn receive(&mut self) -> Result<Frame> {
        let mut length = [0; 4];
        self.input
            .read_exact(&mut length)
            .context("session ended without a reply")?;
        let length = usize::try_from(u32::from_be_bytes(length))?;
        ensure!((1..=262_144).contains(&length), "invalid reply frame size");
        let mut payload = vec![0; length];
        self.input.read_exact(&mut payload)?;
        let kind = *payload.first().context("missing frame type")?;
        Ok(Frame {
            kind,
            payload: payload.split_off(1),
        })
    }

    fn request(&mut self, kind: u8, payload: &[u8]) -> Result<Frame> {
        self.next_id += 1;
        let mut frame = self.next_id.to_be_bytes().to_vec();
        frame.extend_from_slice(payload);
        self.send(kind, &frame)?;
        let mut reply = self.receive()?;
        let mut decoder = reply.decoder();
        ensure!(decoder.u32()? == self.next_id, "unexpected request ID");
        reply.payload = decoder.remaining.to_vec();
        Ok(reply)
    }

    fn open_request(&mut self, path: &str, write: bool, text: bool) -> Result<Frame> {
        let mut request = string(path.as_bytes())?;
        if self.version >= 5 {
            let access: u32 = if write { 6 } else { 1 };
            request.extend(access.to_be_bytes());
            let flags: u32 = (if write { 4 } else { 2 }) | if text { 0x20 } else { 0 };
            request.extend(flags.to_be_bytes());
        } else {
            let flags: u32 = (if write { 0x1e } else { 1 }) | if text { 0x40 } else { 0 };
            request.extend(flags.to_be_bytes());
        }
        request.extend(permissions(self.version, 0, 0, None, None)?);
        self.request(3, &request)
    }

    fn open(&mut self, path: &str, write: bool, text: bool) -> Result<Vec<u8>> {
        self.open_request(path, write, text)?.handle()
    }

    fn download(&mut self, path: &str, text: bool) -> Result<Vec<u8>> {
        let handle = self.open(path, false, text)?;
        assert_who("download")?;
        let mut result = Vec::new();
        loop {
            let mut request = handle.clone();
            request.extend(u64::try_from(result.len())?.to_be_bytes());
            request.extend(4096_u32.to_be_bytes());
            let mut response = self.request(5, &request)?;
            if response.kind == 101 {
                ensure!(response.status()? == 1, "read did not reach EOF");
                break;
            }
            ensure!(response.kind == 103, "expected file data");
            result.extend_from_slice(response.decoder().string()?);
        }
        self.request(4, &handle)?.success()?;
        assert_who("idle")?;
        Ok(result)
    }

    fn upload(&mut self, path: &str, content: &[u8], text: bool) -> Result<()> {
        let handle = self.open(path, true, text)?;
        assert_who("upload")?;
        for (index, chunk) in content.chunks(4096).enumerate() {
            let mut request = handle.clone();
            request.extend(u64::try_from(index * 4096)?.to_be_bytes());
            request.extend(string(chunk)?);
            self.request(6, &request)?.success()?;
        }
        self.request(4, &handle)?.success()?;
        assert_who("idle")
    }

    fn list(&mut self, path: &str) -> Result<BTreeMap<String, Attributes>> {
        let handle = self.request(11, &string(path.as_bytes())?)?.handle()?;
        let mut result = BTreeMap::new();
        loop {
            let mut frame = self.request(12, &handle)?;
            if frame.kind == 101 {
                ensure!(frame.status()? == 1, "listing did not reach EOF");
                break;
            }
            ensure!(frame.kind == 104, "expected names");
            let mut reader = frame.decoder();
            let count = reader.u32()?;
            ensure!(count <= 1024, "invalid listing count");
            for _ in 0..count {
                let name = String::from_utf8(reader.string()?.to_vec())?;
                if self.version == 3 {
                    reader.string()?;
                }
                let attrs = reader.attributes(self.version)?;
                ensure!(
                    result.insert(name, attrs).is_none(),
                    "duplicate listing entry"
                );
            }
        }
        self.request(4, &handle)?.success()?;
        Ok(result)
    }

    fn stat(&mut self, path: &str, flags: u32) -> Result<Attributes> {
        let mut request = string(path.as_bytes())?;
        if self.version >= 4 {
            request.extend(flags.to_be_bytes());
        }
        let mut frame = self.request(17, &request)?;
        ensure!(
            frame.kind == 105,
            "expected attributes, got type {} with payload {:?}",
            frame.kind,
            frame.payload
        );
        frame.decoder().attributes(self.version)
    }

    fn realpath(&mut self, path: &str) -> Result<String> {
        self.request(16, &string(path.as_bytes())?)?.one_name()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        use std::{
            thread,
            time::{Duration, Instant},
        };
        drop(self.output.take());
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(2) {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => thread::sleep(Duration::from_millis(10)),
                Err(_) => break,
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Frame {
    kind: u8,
    payload: Vec<u8>,
}

impl Frame {
    fn decoder(&mut self) -> Decode<'_> {
        Decode::new(&self.payload)
    }

    fn status(&self) -> Result<u32> {
        ensure!(self.kind == 101, "expected status, got {}", self.kind);
        Decode::new(&self.payload).u32()
    }

    fn success(&self) -> Result<()> {
        let code = self.status()?;
        ensure!(code == 0, "server status {code}");
        Ok(())
    }

    fn handle(&mut self) -> Result<Vec<u8>> {
        ensure!(
            self.kind == 102,
            "expected handle, got {} {:?}",
            self.kind,
            self.payload
        );
        string(self.decoder().string()?)
    }

    fn one_name(&mut self) -> Result<String> {
        ensure!(
            self.kind == 104,
            "expected name, got {} {:?}",
            self.kind,
            self.payload
        );
        let mut frame = self.decoder();
        ensure!(frame.u32()? == 1, "expected exactly one name");
        Ok(String::from_utf8(frame.string()?.to_vec())?)
    }
}

struct Decode<'a> {
    remaining: &'a [u8],
}

impl<'a> Decode<'a> {
    fn new(remaining: &'a [u8]) -> Self {
        Self { remaining }
    }

    fn take(&mut self, length: usize) -> Result<&'a [u8]> {
        let (part, remaining) = self
            .remaining
            .split_at_checked(length)
            .context("truncated SFTP response")?;
        self.remaining = remaining;
        Ok(part)
    }

    fn byte(&mut self) -> Result<u8> {
        self.take(1)?.first().copied().context("expected byte")
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into()?))
    }

    fn string(&mut self) -> Result<&'a [u8]> {
        let length = usize::try_from(self.u32()?)?;
        self.take(length)
    }

    fn attributes(&mut self, version: u32) -> Result<Attributes> {
        let flags = self.u32()?;
        let mut attrs = Attributes {
            flags,
            ..Attributes::default()
        };
        if version > 3 {
            attrs.kind = self.byte()?;
        }
        if flags & 1 != 0 {
            attrs.size = Some(u64::from_be_bytes(self.take(8)?.try_into()?));
        }
        if version == 3 && flags & 2 != 0 {
            attrs.uid = Some(self.u32()?.to_string());
            attrs.gid = Some(self.u32()?.to_string());
        }
        if flags & 0x80 != 0 {
            attrs.uid = Some(String::from_utf8(self.string()?.to_vec())?);
            attrs.gid = Some(String::from_utf8(self.string()?.to_vec())?);
        }
        if flags & 4 != 0 {
            attrs.mode = Some(self.u32()?);
        }
        if version == 3 && flags & 8 != 0 {
            self.take(8)?;
        }
        if version > 3 {
            for time in [8, 16, 32] {
                if flags & time != 0 {
                    self.take(if flags & 256 == 0 { 8 } else { 12 })?;
                }
            }
        }
        if flags & 64 != 0 {
            let mut acl = Decode::new(self.string()?);
            let count = acl.u32()?;
            ensure!(count < 1024, "invalid ACL length");
            for _ in 0..count {
                attrs.acl.push((
                    acl.u32()?,
                    acl.u32()?,
                    acl.u32()?,
                    String::from_utf8(acl.string()?.to_vec())?,
                ));
            }
        }
        if flags & 0x200 != 0 {
            attrs.bits = Some(self.u32()?);
        }
        Ok(attrs)
    }
}

fn permissions(
    version: u32,
    flags: u32,
    mode: u32,
    owner: Option<&str>,
    group: Option<&str>,
) -> Result<Vec<u8>> {
    let mut value = flags.to_be_bytes().to_vec();
    if version >= 4 {
        value.push(5);
    }
    if flags & 0x80 != 0 {
        value.extend(string(owner.unwrap_or_default().as_bytes())?);
        value.extend(string(group.unwrap_or_default().as_bytes())?);
    }
    if flags & 4 != 0 {
        value.extend(mode.to_be_bytes());
    }
    Ok(value)
}

fn string(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut value = u32::try_from(bytes.len())?.to_be_bytes().to_vec();
    value.extend_from_slice(bytes);
    Ok(value)
}

fn child<'a, 'input>(node: Node<'a, 'input>, field: &str) -> Result<Node<'a, 'input>> {
    node.children()
        .find(|child| child.has_tag_name(field))
        .with_context(|| format!("missing {field}"))
}

fn value<'a>(node: Node<'a, '_>, field: &str) -> Option<&'a str> {
    child(node, field).ok()?.text()
}

fn property<'a>(node: Node<'a, '_>, field: &str) -> Result<&'a str> {
    value(node, field).with_context(|| format!("missing {field}"))
}

fn assert_who(phase: &str) -> Result<()> {
    let report = Command::new("/usr/bin/sftp-who").output()?;
    ensure!(
        report.status.success(),
        "sftp-who failed: {}",
        String::from_utf8_lossy(&report.stderr)
    );
    let report = String::from_utf8(report.stdout)?;
    ensure!(
        report.contains(&format!("Status: {phase} ")),
        "no session in {phase}: {report}"
    );
    Ok(())
}

fn check(command: &mut Command) -> Result<()> {
    let status = command.status()?;
    ensure!(status.success(), "{command:?} exited with {status}");
    Ok(())
}
