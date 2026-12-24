// SPDX-License-Identifier: GPL-2.0-only
// SFTP wire formats and policy semantics derived from MySecureShell.

mod attrs;
mod fs;
mod remote;
mod wire;

use std::{
    borrow::Cow,
    collections::HashMap,
    ffi::{OsStr, OsString},
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::AsFd,
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::{FileExt, OpenOptionsExt},
            net::UnixDatagram,
        },
    },
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use bitflags::bitflags;
use nix::unistd::{Gid, Group, Uid, User};
use rustix::fs::{
    Dir, FileType, Mode, OFlags, Stat, Timestamps, fchmod, fchown, fstat, fstatvfs, futimens,
};

use crate::{
    config::{Identity, OptionName as Opt, Policy},
    state::{Phase, SessionGuard},
};
use attrs::Changes;
use fs::{Filesystem, denied};
use wire::{MAX_DATA, MAX_PATH, Packet, Reply, malformed};

pub use remote::client as remote_client;

const STATUS: u8 = 101;
const HANDLE: u8 = 102;
const DATA: u8 = 103;
const NAME: u8 = 104;
const ATTRS: u8 = 105;
const EXTENDED_REPLY: u8 = 201;
const MAX_HANDLES: usize = 1024;
const MAX_DIRECTORY_BATCH: u32 = 32;
const MAX_HASH_LENGTH: u64 = 512 * 1024 * 1024;

#[derive(Clone, Copy)]
enum Failure {
    Eof,
    NoFile,
    Denied,
    Failed,
    Malformed,
    Unsupported,
    InvalidHandle,
    Exists,
}

type Response<T> = Result<T, Failure>;

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::NotFound => Self::NoFile,
            io::ErrorKind::PermissionDenied => Self::Denied,
            io::ErrorKind::AlreadyExists => Self::Exists,
            io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof => Self::Malformed,
            _ if error.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) => {
                Self::Denied
            }
            _ => Self::Failed,
        }
    }
}

impl From<rustix::io::Errno> for Failure {
    fn from(error: rustix::io::Errno) -> Self {
        Self::from(io::Error::from(error))
    }
}

impl Failure {
    fn status(self, version: u32) -> (u32, &'static [u8]) {
        match self {
            Self::Eof => (1, b"End of file"),
            Self::NoFile => (2, b"No such file"),
            Self::Denied => (3, b"Permission denied"),
            Self::Failed => (4, b"Failure"),
            Self::Malformed => (5, b"Bad message"),
            Self::Unsupported => (8, b"Operation unsupported"),
            Self::InvalidHandle if version > 3 => (9, b"Invalid handle"),
            Self::Exists if version > 3 => (11, b"File already exists"),
            Self::Exists | Self::InvalidHandle => (4, b"Failure"),
        }
    }
}

struct Session<'a> {
    policy: &'a Policy,
    user: &'a str,
    peer: String,
    fs: Filesystem,
    version: u32,
    handles: HashMap<u64, OpenHandle>,
    next_handle: u64,
    log: Option<File>,
    syslog: Option<UnixDatagram>,
    guard: &'a mut SessionGuard,
    uploaded: u64,
    downloaded: u64,
    last_update: Instant,
}

enum OpenHandle {
    File {
        file: File,
        path: PathBuf,
        read: bool,
        write: bool,
        text: bool,
        position: u64,
    },
    Directory {
        directory: Dir,
        path: PathBuf,
    },
}

/// Serves a single SFTP subsystem on an already authenticated OpenSSH transport.
pub fn serve(
    policy: &Policy,
    identity: &Identity,
    guard: &mut SessionGuard,
    input: &mut impl Read,
    output: &mut impl Write,
) -> io::Result<()> {
    if policy.flag(Opt::DisableAccount) {
        return Err(denied());
    }
    let log = match policy.text(Opt::LogFile) {
        Some(path) if policy.number(Opt::LogLevel) > 0 || !policy.is_set(Opt::LogLevel) => Some(
            OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o640)
                .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
                .open(path)?,
        ),
        _ => None,
    };
    if let Some(file) = &log
        && !file.metadata()?.is_file()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "LogFile must be a regular file",
        ));
    }
    let syslog = if policy.flag(Opt::LogSyslog)
        && (!policy.is_set(Opt::LogLevel) || policy.number(Opt::LogLevel) > 0)
    {
        let socket = UnixDatagram::unbound()?;
        socket.connect("/dev/log")?;
        socket.set_nonblocking(true)?;
        Some(socket)
    } else {
        None
    };
    let mut session = Session {
        policy,
        user: &identity.user,
        peer: peer_name(policy, identity),
        fs: Filesystem::new(policy)?,
        version: 3,
        handles: HashMap::new(),
        next_handle: 1,
        log,
        syslog,
        guard,
        uploaded: 0,
        downloaded: 0,
        last_update: Instant::now(),
    };
    let mut buffer = Vec::new();
    if !wire::read_frame(input, &mut buffer)? {
        return Ok(());
    }
    let mut init = Packet::new(&buffer);
    if init.byte()? != 1 {
        return Err(malformed());
    }
    let client = init.u32()?;
    if client == 255 {
        return remote::run(policy, input, output);
    }
    if !(3..254).contains(&client) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "unsupported SFTP version",
        ));
    }
    let configured = u32::try_from(policy.number(Opt::SftpProtocol)).unwrap_or_default();
    let maximum = if configured == 0 {
        5
    } else {
        configured.min(5)
    };
    session.version = maximum.min(client);
    session.hello()?.write(output)?;
    session.event("Connected");
    while wire::read_frame(input, &mut buffer)? {
        let mut request = Packet::new(&buffer);
        let kind = request.byte()?;
        let id = request.u32()?;
        let reply = match session.request(id, kind, &mut request) {
            Ok(reply) => reply,
            Err(error) => {
                let (code, message) = error.status(session.version);
                status(id, code, message)?
            }
        };
        reply.write(output)?;
    }
    session.event("Quit.");
    Ok(())
}

impl Session<'_> {
    fn hello(&self) -> io::Result<Reply> {
        let mut reply = Reply::new(2, self.version);
        if self.version >= 4 {
            reply.string(b"newline")?;
            reply.string(b"\n")?;
        }
        let extensions: &[(&[u8], &[u8])] = &[
            (b"space-available", b""),
            (b"statvfs@openssh.com", b"2"),
            (b"fstatvfs@openssh.com", b"2"),
            (b"check-file", b""),
            (b"hardlink@openssh.com", b"1"),
            (b"posix-rename@openssh.com", b"1"),
            (b"fsync@openssh.com", b"1"),
        ];
        if self.version == 5 {
            let mut supported = Reply::default();
            for bits in [
                0x02fd,
                0x0200,
                0x3f,
                0x38,
                u32::try_from(MAX_DATA).map_err(|_| malformed())?,
            ] {
                supported.u32(bits);
            }
            for (name, _) in extensions {
                supported.string(name)?;
            }
            reply.string(b"supported")?;
            reply.string(supported.payload())?;
        } else {
            for (name, value) in extensions {
                reply.string(name)?;
                reply.string(value)?;
            }
        }
        Ok(reply)
    }

    fn request(&mut self, id: u32, kind: u8, packet: &mut Packet<'_>) -> Response<Reply> {
        match kind {
            3 => self.open(id, packet),
            4 => self.close(id, packet),
            5 => self.read(id, packet),
            6 => self.write(id, packet),
            7 | 17 => self.stat(id, packet, kind == 17),
            8 => self.fstat(id, packet),
            9 | 10 => self.setstat(id, packet, kind == 10),
            11 => self.opendir(id, packet),
            12 => self.readdir(id, packet),
            13 | 15 => self.remove(id, packet, kind == 15),
            14 => self.mkdir(id, packet),
            16 => {
                let path = self.path(packet)?;
                packet.end()?;
                Ok(self.name(id, &self.fs.realpath(&path, self.policy)?)?)
            }
            18 => self.rename(id, packet, false),
            19 => {
                let path = self.path(packet)?;
                packet.end()?;
                Ok(self.name(id, &self.fs.readlink(&path, self.policy)?)?)
            }
            20 => self.symlink(id, packet),
            200 => self.extension(id, packet),
            _ => Err(Failure::Unsupported),
        }
    }

    fn path(&self, packet: &mut Packet<'_>) -> Response<PathBuf> {
        let bytes = packet.string(MAX_PATH)?;
        let bytes = input_name(bytes, self.version, self.policy)?;
        Ok(self.fs.path(&bytes, self.policy)?)
    }

    fn require(&self, disabled: Opt) -> Response<()> {
        if self.policy.flag(disabled) {
            Err(Failure::Denied)
        } else {
            Ok(())
        }
    }

    fn request_attributes(&self, packet: &mut Packet<'_>) -> Response<Option<u32>> {
        Ok(if self.version > 3 {
            Some(packet.u32()?)
        } else {
            None
        })
    }

    fn name(&self, id: u32, visible: &[u8]) -> io::Result<Reply> {
        let mut reply = Reply::new(NAME, id);
        reply.u32(1);
        reply.string(&output_name(visible, self.version, self.policy)?)?;
        if self.version == 3 {
            reply.string(visible)?;
        }
        attrs::empty(&mut reply, self.version);
        Ok(reply)
    }

    fn add_handle(&mut self, id: u32, handle: OpenHandle) -> Response<Reply> {
        let limit = self.policy.number(Opt::MaxOpenFilesForUser);
        if self.handles.len() >= MAX_HANDLES || limit > 0 && self.handles.len() as u64 >= limit {
            return Err(Failure::Failed);
        }
        let key = self.next_handle;
        self.next_handle = key.checked_add(1).ok_or(Failure::Failed)?;
        self.handles.insert(key, handle);
        let mut reply = Reply::new(HANDLE, id);
        reply.string(&key.to_be_bytes())?;
        Ok(reply)
    }

    fn check_file_count(&self, read: bool, write: bool) -> Response<()> {
        let limit = self.policy.number(Opt::MaxOpenFilesForUser);
        if self.handles.len() >= MAX_HANDLES || limit > 0 && self.handles.len() as u64 >= limit {
            return Err(Failure::Failed);
        }
        for (access, kind) in [
            (read, Opt::MaxReadFilesForUser),
            (write, Opt::MaxWriteFilesForUser),
        ] {
            let limit = self.policy.number(kind);
            if !access || limit == 0 {
                continue;
            }
            let count = self
                .handles
                .values()
                .filter(|handle| match handle {
                    OpenHandle::File { read, write, .. } => {
                        if kind == Opt::MaxReadFilesForUser {
                            *read
                        } else {
                            *write
                        }
                    }
                    OpenHandle::Directory { .. } => false,
                })
                .count();
            if count as u64 >= limit {
                return Err(Failure::Failed);
            }
        }
        Ok(())
    }

    fn open(&mut self, id: u32, packet: &mut Packet<'_>) -> Response<Reply> {
        let path = self.path(packet)?;
        let access = if self.version >= 5 {
            Some(packet.u32()?)
        } else {
            None
        };
        let request_flags = packet.u32()?;
        let changes = Changes::parse(packet, self.version)?;
        packet.end()?;
        let request = OpenRequest::parse(access, request_flags)?;
        let mut flags = request.flags;
        if request.read {
            self.require(Opt::DisableReadFile)?;
        }
        if request.write {
            self.require(Opt::DisableWriteFile)?;
            if self.policy.flag(Opt::DisableOverwrite) {
                if !flags.contains(OFlags::CREATE) {
                    return Err(Failure::Denied);
                }
                flags |= OFlags::EXCL;
            }
        }
        self.check_file_count(request.read, request.write)?;
        let mode = if flags.contains(OFlags::CREATE) {
            self.permissions(changes.mode, false, 0o644)
        } else {
            Mode::empty()
        };
        let (owner, group) = if request.write && flags.contains(OFlags::CREATE) {
            self.forced_ids()?
        } else {
            (None, None)
        };
        let file = self.fs.open_file(&path, flags, mode, self.policy)?;
        if owner.is_some() || group.is_some() {
            fchown(&file, owner, group)?;
        }
        let action = if request.write {
            "Start upload into"
        } else {
            "Start download"
        };
        self.event(&format!("{action} file '{}'", path.display()));
        let reply = self.add_handle(
            id,
            OpenHandle::File {
                file,
                path,
                read: request.read,
                write: request.write,
                text: request.text,
                position: 0,
            },
        )?;
        self.telemetry(true);
        Ok(reply)
    }

    fn close(&mut self, id: u32, packet: &mut Packet<'_>) -> Response<Reply> {
        let key = handle_key(packet)?;
        packet.end()?;
        let handle = self.handles.remove(&key).ok_or(Failure::InvalidHandle)?;
        if let OpenHandle::File {
            write,
            path,
            position,
            file,
            ..
        } = handle
        {
            let size = file.metadata()?.len();
            let action = if write {
                "End upload into"
            } else {
                "End download"
            };
            self.event(&format!(
                "{action} file '{}' ({position}/{size} bytes)",
                path.display()
            ));
            let option = if write {
                Opt::CallbackUpload
            } else {
                Opt::CallbackDownload
            };
            if let Some(callback) = self.policy.text(option) {
                let status = Command::new("/bin/sh")
                    .arg("-c")
                    .arg(callback)
                    .env("LAST_FILE_PATH", self.fs.absolute(&path))
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()?;
                self.event(&format!("{option} exited with {status}"));
            }
        }
        self.telemetry(true);
        ok(id)
    }

    fn read(&mut self, id: u32, packet: &mut Packet<'_>) -> Response<Reply> {
        let key = handle_key(packet)?;
        let offset = packet.u64()?;
        let length = usize::try_from(packet.u32()?)
            .map_err(|_| Failure::Malformed)?
            .min(MAX_DATA);
        packet.end()?;
        self.require(Opt::DisableReadFile)?;
        let Some(OpenHandle::File {
            file,
            read: true,
            text,
            position,
            ..
        }) = self.handles.get_mut(&key)
        else {
            return Err(Failure::InvalidHandle);
        };
        let offset = if *text { *position } else { offset };
        let mut reply = Reply::new(DATA, id);
        let mut count = 0;
        reply.string_with(length, |data| {
            count = file.read_at(data, offset)?;
            let data = data.get_mut(..count).ok_or_else(malformed)?;
            Ok(if *text && let Some(first) = crlf_position(data) {
                compact_crlf(data, first)
            } else {
                count
            })
        })?;
        if count == 0 {
            return Err(Failure::Eof);
        }
        *position = offset.saturating_add(count as u64);
        self.downloaded = self.downloaded.saturating_add(count as u64);
        self.telemetry(false);
        Ok(reply)
    }

    fn write(&mut self, id: u32, packet: &mut Packet<'_>) -> Response<Reply> {
        let key = handle_key(packet)?;
        let offset = packet.u64()?;
        let data = packet.string(MAX_DATA)?;
        packet.end()?;
        self.require(Opt::DisableWriteFile)?;
        let Some(OpenHandle::File {
            file,
            write: true,
            text,
            position,
            ..
        }) = self.handles.get_mut(&key)
        else {
            return Err(Failure::InvalidHandle);
        };
        if *text {
            let data = crlf_to_lf(data);
            file.write_all_at(&data, *position)?;
            *position = position.saturating_add(data.len() as u64);
        } else {
            file.write_all_at(data, offset)?;
            *position = offset.saturating_add(data.len() as u64);
        }
        self.uploaded = self.uploaded.saturating_add(data.len() as u64);
        self.telemetry(false);
        ok(id)
    }

    fn opendir(&mut self, id: u32, packet: &mut Packet<'_>) -> Response<Reply> {
        self.require(Opt::DisableReadDir)?;
        let path = self.path(packet)?;
        packet.end()?;
        let (directory, path) = self.fs.open_directory(&path, self.policy)?;
        self.add_handle(id, OpenHandle::Directory { directory, path })
    }

    fn readdir(&mut self, id: u32, packet: &mut Packet<'_>) -> Response<Reply> {
        self.require(Opt::DisableReadDir)?;
        let key = handle_key(packet)?;
        packet.end()?;
        let Some(OpenHandle::Directory { directory, path }) = self.handles.get_mut(&key) else {
            return Err(Failure::InvalidHandle);
        };
        let mut reply = Reply::new(NAME, id);
        let count_field = reply.reserve_u32();
        let mut count = 0;
        for entry in directory {
            let entry = entry?;
            let name = entry.file_name().to_bytes();
            let relative = self.fs.listing_path(path, OsStr::from_bytes(name));
            let follow = !self.policy.flag(Opt::ShowLinksAsLinks);
            let Ok(mut entry_stat) = self.fs.stat(&relative, follow, self.policy) else {
                continue;
            };
            let kind = FileType::from_raw_mode(entry_stat.st_mode);
            if self.fs.visible(&relative, self.policy).is_err() {
                continue;
            }
            if self.policy.flag(Opt::DirFakeUser) {
                entry_stat.st_uid = Uid::current().as_raw();
            }
            if self.policy.flag(Opt::DirFakeGroup) {
                entry_stat.st_gid = Gid::current().as_raw();
            }
            let fake = self.policy.number(Opt::DirFakeMode);
            if fake > 0 {
                let fake = u32::try_from(fake).map_err(|_| Failure::Failed)?;
                let execute = if kind == FileType::Directory {
                    (fake & 0o444) >> 2
                } else {
                    0
                };
                entry_stat.st_mode = (entry_stat.st_mode & !0o7777) | fake | execute;
            }
            let Ok(encoded) = output_name(name, self.version, self.policy) else {
                continue;
            };
            reply.string(&encoded)?;
            if self.version == 3 {
                reply.string(long_name(name, &entry_stat).as_bytes())?;
            }
            let flags = if self.version == 3 { 0x07 } else { 0x0285 };
            attrs::encode(
                &mut reply,
                &entry_stat,
                self.version,
                Some(flags),
                name,
                None,
            )?;
            count += 1;
            if count >= MAX_DIRECTORY_BATCH {
                break;
            }
        }
        if count == 0 {
            return Err(Failure::Eof);
        }
        reply.set_u32(count_field, count)?;
        Ok(reply)
    }

    fn stat(&self, id: u32, packet: &mut Packet<'_>, follow: bool) -> Response<Reply> {
        let path = self.path(packet)?;
        let requested = self.request_attributes(packet)?;
        packet.end()?;
        let metadata = self.fs.stat(&path, follow, self.policy)?;
        let acl = if attrs::wants_acl(requested)
            && FileType::from_raw_mode(metadata.st_mode) != FileType::Symlink
        {
            let fd = self
                .fs
                .open_descriptor(&path, OFlags::RDONLY, self.policy)?;
            Some(attrs::read_acl(fd, &metadata)?)
        } else {
            None
        };
        let mut reply = Reply::new(ATTRS, id);
        let name = path.file_name().map_or(b"".as_slice(), OsStrExt::as_bytes);
        attrs::encode(
            &mut reply,
            &metadata,
            self.version,
            requested,
            name,
            acl.as_deref(),
        )?;
        Ok(reply)
    }

    fn fstat(&self, id: u32, packet: &mut Packet<'_>) -> Response<Reply> {
        let key = handle_key(packet)?;
        let requested = self.request_attributes(packet)?;
        packet.end()?;
        let handle = self.handles.get(&key).ok_or(Failure::InvalidHandle)?;
        let (fd, path) = match handle {
            OpenHandle::File { file, path, .. } => (file.as_fd(), path),
            OpenHandle::Directory { directory, path } => (directory.fd()?, path),
        };
        let metadata = fstat(fd)?;
        let acl = attrs::wants_acl(requested)
            .then(|| attrs::read_acl(fd, &metadata))
            .transpose()?;
        let name = path.file_name().map_or(b"".as_slice(), OsStrExt::as_bytes);
        let mut reply = Reply::new(ATTRS, id);
        attrs::encode(
            &mut reply,
            &metadata,
            self.version,
            requested,
            name,
            acl.as_deref(),
        )?;
        Ok(reply)
    }

    fn setstat(&self, id: u32, packet: &mut Packet<'_>, by_handle: bool) -> Response<Reply> {
        self.require(Opt::DisableSetAttribute)?;
        if by_handle {
            let key = handle_key(packet)?;
            let changes = Changes::parse(packet, self.version)?;
            packet.end()?;
            match self.handles.get(&key).ok_or(Failure::InvalidHandle)? {
                OpenHandle::File { file, write, .. } => {
                    self.apply_changes(file, changes, *write)?
                }
                OpenHandle::Directory { directory, .. } => {
                    self.apply_changes(directory.fd()?, changes, false)?
                }
            }
        } else {
            let path = self.path(packet)?;
            let changes = Changes::parse(packet, self.version)?;
            packet.end()?;
            let flags = if changes.size.is_some() {
                OFlags::WRONLY
            } else {
                OFlags::RDONLY
            };
            let fd = self.fs.open_descriptor(&path, flags, self.policy)?;
            self.apply_changes(fd, changes, true)?;
        }
        ok(id)
    }

    fn apply_changes(&self, fd: impl AsFd, changes: Changes, writable: bool) -> Response<()> {
        if !changes.only_times_and_mode {
            return Err(Failure::Unsupported);
        }
        let stat = fstat(&fd)?;
        let directory = FileType::from_raw_mode(stat.st_mode) == FileType::Directory;
        if changes.size.is_some()
            && (!writable || directory || self.policy.flag(Opt::DisableOverwrite))
        {
            return Err(Failure::Denied);
        }
        if changes.mode.is_some() && !self.policy.flag(Opt::CanChangeRights) {
            return Err(Failure::Denied);
        }
        if (changes.atime.is_some() || changes.mtime.is_some())
            && !self.policy.flag(Opt::CanChangeTime)
        {
            return Err(Failure::Denied);
        }
        if let Some(size) = changes.size {
            self.require(Opt::DisableWriteFile)?;
            rustix::fs::ftruncate(&fd, size)?;
        }
        if changes.mode.is_some() {
            fchmod(&fd, self.permissions(changes.mode, directory, stat.st_mode))?;
        }
        if changes.atime.is_some() || changes.mtime.is_some() {
            let times = Timestamps {
                last_access: filesystem_time(changes.atime)?,
                last_modification: filesystem_time(changes.mtime)?,
            };
            futimens(&fd, &times)?;
        }
        Ok(())
    }

    fn permissions(&self, requested: Option<u32>, directory: bool, default: u32) -> Mode {
        let default = self
            .policy
            .mode(Opt::DefaultRights, directory)
            .filter(|mode| *mode > 0)
            .unwrap_or(default);
        let minimum = self
            .policy
            .mode(Opt::MinimumRights, directory)
            .unwrap_or_default();
        let maximum = self
            .policy
            .mode(Opt::MaximumRights, directory)
            .filter(|mode| *mode > 0)
            .unwrap_or(0o7777);
        let forced = self
            .policy
            .mode(Opt::ForceRights, directory)
            .filter(|mode| *mode > 0);
        let requested = requested.unwrap_or(default);
        let result = forced.unwrap_or((requested & maximum) | minimum);
        Mode::from_bits_truncate(result & 0o1777)
    }

    fn forced_ids(&self) -> Response<(Option<rustix::process::Uid>, Option<rustix::process::Gid>)> {
        let owner = self
            .policy
            .text(Opt::ForceUser)
            .map(|name| {
                User::from_name(name)
                    .map_err(|_| Failure::Failed)
                    .and_then(|user| {
                        user.map(|user| rustix::process::Uid::from_raw(user.uid.as_raw()))
                            .ok_or(Failure::Denied)
                    })
            })
            .transpose()?;
        let group = self
            .policy
            .text(Opt::ForceGroup)
            .map(|name| {
                Group::from_name(name)
                    .map_err(|_| Failure::Failed)
                    .and_then(|group| {
                        group
                            .map(|group| rustix::process::Gid::from_raw(group.gid.as_raw()))
                            .ok_or(Failure::Denied)
                    })
            })
            .transpose()?;
        if owner.is_some_and(|owner| owner.as_raw() != Uid::current().as_raw()) {
            return Err(Failure::Denied);
        }
        if let Some(group) = group
            && group.as_raw() != Gid::current().as_raw()
            && !nix::unistd::getgroups()
                .map_err(|_| Failure::Failed)?
                .iter()
                .any(|member| member.as_raw() == group.as_raw())
        {
            return Err(Failure::Denied);
        }
        Ok((owner, group))
    }

    fn mkdir(&self, id: u32, packet: &mut Packet<'_>) -> Response<Reply> {
        self.require(Opt::DisableMakeDir)?;
        let path = self.path(packet)?;
        let changes = Changes::parse(packet, self.version)?;
        packet.end()?;
        let (owner, group) = self.forced_ids()?;
        self.fs.mkdir(
            &path,
            self.permissions(changes.mode, true, 0o755),
            self.policy,
        )?;
        if owner.is_some() || group.is_some() {
            let directory =
                self.fs
                    .open_descriptor(&path, OFlags::RDONLY | OFlags::DIRECTORY, self.policy)?;
            fchown(directory, owner, group)?;
        }
        ok(id)
    }

    fn remove(&self, id: u32, packet: &mut Packet<'_>, directory: bool) -> Response<Reply> {
        self.require(if directory {
            Opt::DisableRemoveDir
        } else {
            Opt::DisableRemoveFile
        })?;
        let path = self.path(packet)?;
        packet.end()?;
        self.fs.remove(&path, directory, self.policy)?;
        ok(id)
    }

    fn rename(&self, id: u32, packet: &mut Packet<'_>, posix: bool) -> Response<Reply> {
        self.require(Opt::DisableRename)?;
        let old = self.path(packet)?;
        let new = self.path(packet)?;
        let flags = if self.version >= 5 && !posix {
            packet.u32()?
        } else {
            0
        };
        packet.end()?;
        if flags & !7 != 0 {
            return Err(Failure::Unsupported);
        }
        let overwrite = (posix || flags & 1 != 0) && !self.policy.flag(Opt::DisableOverwrite);
        self.fs.rename(&old, &new, overwrite, self.policy)?;
        ok(id)
    }

    fn symlink(&self, id: u32, packet: &mut Packet<'_>) -> Response<Reply> {
        self.require(Opt::DisableSymLink)?;
        let first = packet.string(MAX_PATH)?;
        let second = packet.string(MAX_PATH)?;
        packet.end()?;
        // OpenSSH v3 uses target first. The historical v3 server also accepts
        // link-first requests where the target is absolute and the link relative.
        let (target, link) =
            if self.version == 3 && (first.starts_with(b"/") || !second.starts_with(b"/")) {
                (first, second)
            } else {
                (second, first)
            };
        let link = self
            .fs
            .path(&input_name(link, self.version, self.policy)?, self.policy)?;
        self.fs.symlink(
            &input_name(target, self.version, self.policy)?,
            &link,
            self.policy,
        )?;
        ok(id)
    }

    fn extension(&self, id: u32, packet: &mut Packet<'_>) -> Response<Reply> {
        let extension = packet.string(128)?;
        match extension {
            b"posix-rename@openssh.com" => self.rename(id, packet, true),
            b"hardlink@openssh.com" => {
                self.require(Opt::DisableSymLink)?;
                self.require(Opt::DisableReadFile)?;
                self.require(Opt::DisableWriteFile)?;
                let from = self.path(packet)?;
                let to = self.path(packet)?;
                packet.end()?;
                self.fs.hardlink(&from, &to, self.policy)?;
                ok(id)
            }
            b"fsync@openssh.com" => {
                let key = handle_key(packet)?;
                packet.end()?;
                let Some(OpenHandle::File { file, .. }) = self.handles.get(&key) else {
                    return Err(Failure::InvalidHandle);
                };
                file.sync_all()?;
                ok(id)
            }
            b"space-available" | b"statvfs@openssh.com" | b"fstatvfs@openssh.com" => {
                self.require(Opt::DisableStatsFs)?;
                let stat = if extension == b"fstatvfs@openssh.com" {
                    let key = handle_key(packet)?;
                    match self.handles.get(&key).ok_or(Failure::InvalidHandle)? {
                        OpenHandle::File { file, .. } => fstatvfs(file)?,
                        OpenHandle::Directory { directory, .. } => fstatvfs(directory.fd()?)?,
                    }
                } else {
                    fstatvfs(self.fs.open_descriptor(
                        &self.path(packet)?,
                        OFlags::PATH,
                        self.policy,
                    )?)?
                };
                packet.end()?;
                let mut reply = Reply::new(EXTENDED_REPLY, id);
                if extension == b"space-available" {
                    reply.u64(stat.f_blocks.saturating_mul(stat.f_bsize));
                    reply.u64(stat.f_bfree.saturating_mul(stat.f_bsize));
                    reply.u64(0);
                    reply.u64(stat.f_bavail.saturating_mul(stat.f_bsize));
                    reply.u32(u32::try_from(stat.f_bsize).map_err(|_| Failure::Failed)?);
                } else {
                    for value in [
                        stat.f_bsize,
                        stat.f_frsize,
                        stat.f_blocks,
                        stat.f_bfree,
                        stat.f_bavail,
                        stat.f_files,
                        stat.f_ffree,
                        stat.f_favail,
                        stat.f_fsid,
                        stat.f_flag.bits(),
                        stat.f_namemax,
                    ] {
                        reply.u64(value);
                    }
                }
                Ok(reply)
            }
            b"check-file-name" => {
                self.require(Opt::DisableReadFile)?;
                let path = self.path(packet)?;
                let file = self
                    .fs
                    .open_file(&path, OFlags::RDONLY, Mode::empty(), self.policy)?;
                hash_file(id, &file, packet)
            }
            b"check-file-handle" => {
                self.require(Opt::DisableReadFile)?;
                let key = handle_key(packet)?;
                let Some(OpenHandle::File {
                    file, read: true, ..
                }) = self.handles.get(&key)
                else {
                    return Err(Failure::InvalidHandle);
                };
                hash_file(id, file, packet)
            }
            _ => Err(Failure::Unsupported),
        }
    }

    fn telemetry(&mut self, force: bool) {
        if !force && self.last_update.elapsed() < Duration::from_secs(1) {
            return;
        }
        let mut current = (Phase::Idle, None);
        for handle in self.handles.values() {
            if let OpenHandle::File { path, write, .. } = handle {
                let phase = if *write {
                    Phase::Upload
                } else {
                    Phase::Download
                };
                current = (phase, Some(path.as_path()));
                if *write {
                    break;
                }
            }
        }
        let _ = self
            .guard
            .update(current.0, current.1, self.uploaded, self.downloaded);
        self.last_update = Instant::now();
    }

    fn event(&mut self, event: &str) {
        let user = self.user;
        let peer = &self.peer;
        let event = event.replace(['\n', '\r'], " ");
        if let Some(log) = self.log.as_mut() {
            let _ = writeln!(log, "[{user}][{peer}] {event}");
        }
        if let Some(socket) = &self.syslog {
            let message = format!(
                "<30>mysecureshell[{}]: [{user}][{peer}] {event}",
                std::process::id()
            );
            let _ = socket.send(message.as_bytes());
        }
    }
}

fn peer_name(policy: &Policy, identity: &Identity) -> String {
    let Some(address) = identity.peer else {
        return "local".into();
    };
    let fallback = address.to_string();
    if policy.flag(Opt::ResolveIP)
        && let Ok(reply) = Command::new("/usr/bin/getent")
            .args(["hosts", &fallback])
            .output()
        && reply.status.success()
        && let Ok(names) = std::str::from_utf8(&reply.stdout)
        && let Some(host) = names.split_ascii_whitespace().nth(1)
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
    {
        return host.to_string();
    }
    fallback
}

fn input_name<'a>(name: &'a [u8], version: u32, policy: &Policy) -> io::Result<Cow<'a, [u8]>> {
    if version < 4 {
        return Ok(Cow::Borrowed(name));
    }
    let text = std::str::from_utf8(name).map_err(|_| malformed())?;
    if let Some(encoding) = policy.charset() {
        let (encoded, _, errors) = encoding.encode(text);
        if errors {
            return Err(malformed());
        }
        Ok(encoded)
    } else {
        Ok(Cow::Borrowed(name))
    }
}

fn output_name<'a>(name: &'a [u8], version: u32, policy: &Policy) -> io::Result<Cow<'a, [u8]>> {
    if version < 4 {
        return Ok(Cow::Borrowed(name));
    }
    if let Some(encoding) = policy.charset() {
        let decoded = encoding
            .decode_without_bom_handling_and_without_replacement(name)
            .ok_or_else(malformed)?;
        match decoded {
            Cow::Borrowed(text) => Ok(Cow::Borrowed(text.as_bytes())),
            Cow::Owned(text) => Ok(Cow::Owned(text.into_bytes())),
        }
    } else {
        std::str::from_utf8(name).map_err(|_| malformed())?;
        Ok(Cow::Borrowed(name))
    }
}

struct OpenRequest {
    flags: OFlags,
    read: bool,
    write: bool,
    text: bool,
}

bitflags! {
    struct LegacyOpenFlags: u32 {
        const READ = 0x01;
        const WRITE = 0x02;
        const APPEND = 0x04;
        const CREATE = 0x08;
        const TRUNCATE = 0x10;
        const EXCLUSIVE = 0x20;
        const TEXT = 0x40;
    }

    struct OpenAccess: u32 {
        const READ_DATA = 0x01;
        const WRITE_DATA = 0x02;
        const APPEND_DATA = 0x04;
    }

    struct OpenFlags: u32 {
        const DISPOSITION_MASK = 0x07;
        const APPEND_DATA = 0x08;
        const APPEND_DATA_ATOMIC = 0x10;
        const TEXT = 0x20;
    }
}

const CREATE_NEW: u32 = 0;
const CREATE_TRUNCATE: u32 = 1;
const OPEN_EXISTING: u32 = 2;
const OPEN_OR_CREATE: u32 = 3;
const TRUNCATE_EXISTING: u32 = 4;

impl OpenRequest {
    fn parse(access: Option<u32>, request: u32) -> Response<Self> {
        let (read, write, flags, text) = if let Some(access) = access {
            let disposition = match request & OpenFlags::DISPOSITION_MASK.bits() {
                CREATE_NEW => OFlags::CREATE | OFlags::EXCL,
                CREATE_TRUNCATE => OFlags::CREATE | OFlags::TRUNC,
                OPEN_EXISTING => OFlags::empty(),
                OPEN_OR_CREATE => OFlags::CREATE,
                TRUNCATE_EXISTING => OFlags::TRUNC | OFlags::CREATE | OFlags::EXCL,
                _ => return Err(Failure::Malformed),
            };
            let request = OpenFlags::from_bits(request).ok_or(Failure::Unsupported)?;
            // Only data access permissions influence the opened descriptor.
            let access = OpenAccess::from_bits_truncate(access);
            let append = if request
                .intersects(OpenFlags::APPEND_DATA | OpenFlags::APPEND_DATA_ATOMIC)
                || access.contains(OpenAccess::APPEND_DATA)
            {
                OFlags::APPEND
            } else {
                OFlags::empty()
            };
            (
                access.contains(OpenAccess::READ_DATA),
                access.intersects(OpenAccess::WRITE_DATA | OpenAccess::APPEND_DATA),
                disposition | append,
                request.contains(OpenFlags::TEXT),
            )
        } else {
            let request = LegacyOpenFlags::from_bits(request).ok_or(Failure::Unsupported)?;
            let mut flags = OFlags::empty();
            for (bit, flag) in [
                (LegacyOpenFlags::APPEND, OFlags::APPEND),
                (LegacyOpenFlags::CREATE, OFlags::CREATE),
                (LegacyOpenFlags::TRUNCATE, OFlags::TRUNC),
                (LegacyOpenFlags::EXCLUSIVE, OFlags::EXCL),
            ] {
                if request.contains(bit) {
                    flags |= flag;
                }
            }
            (
                request.contains(LegacyOpenFlags::READ),
                request.contains(LegacyOpenFlags::WRITE),
                flags,
                request.contains(LegacyOpenFlags::TEXT),
            )
        };
        if !(read || write)
            || !write && flags.intersects(OFlags::TRUNC | OFlags::CREATE | OFlags::APPEND)
        {
            return Err(Failure::Denied);
        }
        let access = match (read, write) {
            (true, true) => OFlags::RDWR,
            (true, false) => OFlags::RDONLY,
            (false, true) => OFlags::WRONLY,
            (false, false) => return Err(Failure::Malformed),
        };
        Ok(Self {
            flags: flags | access,
            read,
            write,
            text,
        })
    }
}

fn handle_key(packet: &mut Packet<'_>) -> Response<u64> {
    let bytes = packet
        .string(8)?
        .try_into()
        .map_err(|_| Failure::InvalidHandle)?;
    Ok(u64::from_be_bytes(bytes))
}

fn filesystem_time(value: Option<(u64, u32)>) -> Response<rustix::fs::Timespec> {
    if let Some((secs, nanos)) = value {
        Ok(rustix::fs::Timespec {
            tv_sec: i64::try_from(secs).map_err(|_| Failure::Malformed)?,
            tv_nsec: i64::from(nanos),
        })
    } else {
        Ok(rustix::fs::Timespec {
            tv_sec: 0,
            tv_nsec: rustix::fs::UTIME_OMIT,
        })
    }
}

fn ok(id: u32) -> Response<Reply> {
    Ok(status(id, 0, b"Success")?)
}

fn status(id: u32, code: u32, message: &[u8]) -> io::Result<Reply> {
    let mut reply = Reply::new(STATUS, id);
    reply.u32(code);
    reply.string(message)?;
    reply.string(b"en")?;
    Ok(reply)
}

fn crlf_position(data: &[u8]) -> Option<usize> {
    data.windows(2).position(|pair| pair == b"\r\n")
}

fn compact_crlf(data: &mut [u8], first: usize) -> usize {
    let mut length = first;
    for read in first + 1..data.len() {
        let byte = data[read];
        if byte != b'\r' || data.get(read + 1) != Some(&b'\n') {
            data[length] = byte;
            length += 1;
        }
    }
    length
}

fn crlf_to_lf(data: &[u8]) -> Cow<'_, [u8]> {
    let Some(first) = crlf_position(data) else {
        return Cow::Borrowed(data);
    };
    let mut output = data.to_vec();
    let length = compact_crlf(&mut output, first);
    output.truncate(length);
    Cow::Owned(output)
}

fn long_name(name: &[u8], stat: &Stat) -> String {
    let mut permissions = String::new();
    permissions.push(match FileType::from_raw_mode(stat.st_mode) {
        FileType::Directory => 'd',
        FileType::Symlink => 'l',
        _ => '-',
    });
    for (shift, letter) in (0..9).rev().zip("rwxrwxrwx".chars()) {
        permissions.push(if stat.st_mode & (1 << shift) != 0 {
            letter
        } else {
            '-'
        });
    }
    format!(
        "{permissions} {} {} {} {} {} {}",
        stat.st_nlink,
        attrs::user_name(stat.st_uid),
        attrs::group_name(stat.st_gid),
        stat.st_size,
        stat.st_mtime,
        OsString::from_vec(name.to_vec()).to_string_lossy()
    )
}

fn hash_file(id: u32, file: &File, packet: &mut Packet<'_>) -> Response<Reply> {
    use sha2::Digest;
    let algorithm = packet.string(32)?;
    let offset = packet.u64()?;
    let requested = packet.u64()?;
    let block_size = packet.u32()?;
    packet.end()?;
    let available = file
        .metadata()?
        .len()
        .checked_sub(offset)
        .ok_or(Failure::Eof)?;
    let count = if requested == 0 {
        available
    } else {
        available.min(requested)
    };
    if count > MAX_HASH_LENGTH {
        return Err(Failure::Unsupported);
    }
    let _ = block_size; // The historical server returns one digest for the requested range.
    fn digest<D: Digest>(file: &File, mut offset: u64, mut count: u64) -> Response<Vec<u8>> {
        let mut hash = D::new();
        let mut buffer = [0; 16 * 1024];
        while count > 0 {
            let length =
                usize::try_from(count.min(buffer.len() as u64)).map_err(|_| Failure::Failed)?;
            let slice = buffer.get_mut(..length).ok_or(Failure::Failed)?;
            let read = file.read_at(slice, offset)?;
            if read == 0 {
                return Err(Failure::Eof);
            }
            hash.update(slice.get(..read).ok_or(Failure::Failed)?);
            offset = offset.checked_add(read as u64).ok_or(Failure::Failed)?;
            count -= read as u64;
        }
        Ok(hash.finalize().to_vec())
    }
    let value = match algorithm.to_ascii_lowercase().as_slice() {
        b"md5" => digest::<md5::Md5>(file, offset, count)?,
        b"sha1" => digest::<sha1::Sha1>(file, offset, count)?,
        b"sha224" => digest::<sha2::Sha224>(file, offset, count)?,
        b"sha256" => digest::<sha2::Sha256>(file, offset, count)?,
        b"sha384" => digest::<sha2::Sha384>(file, offset, count)?,
        b"sha512" => digest::<sha2::Sha512>(file, offset, count)?,
        _ => return Err(Failure::Unsupported),
    };
    let mut reply = Reply::new(EXTENDED_REPLY, id);
    reply.string(algorithm)?;
    reply.raw(&value);
    Ok(reply)
}

#[cfg(test)]
mod tests;
