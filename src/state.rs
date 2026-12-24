// SPDX-License-Identifier: GPL-2.0-only

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    net::IpAddr,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use nix::unistd::getuid;
use rustix::{
    fs::{FlockOperation, flock},
    process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal},
};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::config::{Identity, OptionName as Opt, Policy};

const RUNTIME: &str = "/run/mysecureshell";
const SESSION_DIR: &str = "/run/mysecureshell/sessions";
const LOCK: &str = "/run/mysecureshell/lock";
const STOP: &str = "/run/mysecureshell/stopped";
const LEGACY_STOP: &str = "/etc/sftp.shut";
pub const MAX_ACTIVE: usize = 128;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Session {
    pub pid: i32,
    pub uid: u32,
    pub user: String,
    pub peer: Option<IpAddr>,
    pub home: PathBuf,
    pub connected: u64,
    start_ticks: u64,
    pub phase: Phase,
    pub path: Option<String>,
    pub uploaded: u64,
    pub downloaded: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    #[default]
    Idle,
    Upload,
    Download,
}

impl Phase {
    pub fn name(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Upload => "upload",
            Self::Download => "download",
        }
    }
}

pub struct SessionGuard {
    file: PathBuf,
    session: Session,
}

impl SessionGuard {
    pub fn register(identity: &Identity, policy: &Policy) -> Result<Self> {
        let _lock = serial()?;
        ensure!(
            !is_stopped()? || policy.flag(Opt::IsAdmin) || policy.flag(Opt::IsSimpleAdmin),
            "SFTP server is stopped"
        );
        let active = sessions()?;
        ensure!(active.len() < MAX_ACTIVE, "server session limit reached");
        let by_user = active.iter().filter(|s| s.uid == getuid().as_raw()).count();
        let by_ip = active.iter().filter(|s| s.peer == identity.peer).count();
        for (limit, present) in [
            (Opt::LimitConnection, active.len()),
            (Opt::LimitConnectionByUser, by_user),
            (Opt::LimitConnectionByIP, by_ip),
        ] {
            let max = policy.number(limit);
            ensure!(max == 0 || (present as u64) < max, "{limit} reached");
        }
        let pid = i32::try_from(std::process::id())?;
        let start_ticks = start_ticks(pid).context("read process start time")?;
        let session = Session {
            pid,
            uid: getuid().as_raw(),
            user: identity.user.clone(),
            peer: identity.peer,
            home: policy.home.clone(),
            connected: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
            start_ticks,
            phase: Phase::Idle,
            path: None,
            uploaded: 0,
            downloaded: 0,
        };
        let file = Path::new(SESSION_DIR).join(format!("{pid}-{start_ticks}.yaml"));
        let guard = Self { file, session };
        guard.publish(true)?;
        Ok(guard)
    }

    pub fn update(
        &mut self,
        phase: Phase,
        path: Option<&Path>,
        uploaded: u64,
        downloaded: u64,
    ) -> Result<()> {
        self.session.phase = phase;
        // The registry is display-only, while filesystem operations retain the original bytes.
        self.session.path = path.map(|path| path.to_string_lossy().into_owned());
        self.session.uploaded = uploaded;
        self.session.downloaded = downloaded;
        self.publish(false)
    }

    fn publish(&self, exclusive: bool) -> Result<()> {
        let mut file = NamedTempFile::new_in(SESSION_DIR).context("create session record")?;
        serde_yaml_ng::to_writer(&mut file, &self.session)?;
        file.flush()?;
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o644))?;
        if exclusive {
            file.persist_noclobber(&self.file)?;
        } else {
            file.persist(&self.file)?;
        }
        Ok(())
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.file);
    }
}

fn serial() -> Result<File> {
    validate_directory(RUNTIME, 0o755)?;
    validate_directory(SESSION_DIR, 0o1777)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(LOCK)
        .context("open MySecureShell runtime lock")?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.uid() == 0 && metadata.mode() & 0o022 == 0,
        "runtime lock must be owned and writable only by root"
    );
    flock(&file, FlockOperation::LockExclusive)?;
    Ok(file)
}

fn validate_directory(path: &str, mode: u32) -> Result<()> {
    let metadata =
        fs::symlink_metadata(path).with_context(|| format!("inspect runtime directory {path}"))?;
    ensure!(
        metadata.is_dir() && metadata.uid() == 0 && metadata.mode() & 0o7777 == mode,
        "{path} must be a root-owned directory with mode {mode:o}"
    );
    Ok(())
}

pub fn is_stopped() -> Result<bool> {
    Ok(marker_exists(STOP)? || marker_exists(LEGACY_STOP)?)
}

fn marker_exists(path: &str) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(
                meta.is_file() && meta.uid() == 0 && meta.mode() & 0o022 == 0,
                "invalid administrative stop marker"
            );
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).context("inspect administrative stop marker"),
    }
}

pub fn set_stopped(stopped: bool) -> Result<()> {
    ensure!(getuid().is_root(), "this action requires root");
    let _lock = serial()?;
    if stopped {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(STOP)
        {
            Ok(_) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && is_stopped()? => Ok(()),
            Err(error) => Err(error).context("write administrative stop marker"),
        }
    } else {
        for marker in [STOP, LEGACY_STOP] {
            if marker_exists(marker)? {
                fs::remove_file(marker).with_context(|| format!("remove state marker {marker}"))?;
            }
        }
        Ok(())
    }
}

pub fn sessions() -> Result<Vec<Session>> {
    validate_directory(SESSION_DIR, 0o1777)?;
    let mut active = Vec::new();
    for entry in fs::read_dir(SESSION_DIR)? {
        let entry = entry?;
        if entry.path().extension().and_then(|ext| ext.to_str()) != Some("yaml") {
            continue;
        }
        let Ok(file) = OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(entry.path())
        else {
            continue;
        };
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() > 8192 || metadata.mode() & 0o022 != 0 {
            continue;
        }
        let mut bytes = Vec::new();
        if file.take(8193).read_to_end(&mut bytes).is_err() || bytes.len() > 8192 {
            continue;
        }
        let Ok(session) = serde_yaml_ng::from_slice::<Session>(&bytes) else {
            continue;
        };
        let expected = format!("{}-{}.yaml", session.pid, session.start_ticks);
        if entry.file_name() == expected.as_str()
            && session.uid == metadata.uid()
            && matches_process(&session)
        {
            active.push(session);
        }
    }
    active.sort_unstable_by_key(|session| session.pid);
    Ok(active)
}

pub fn disconnect(session: &Session) -> Result<()> {
    ensure!(
        getuid().is_root() || getuid().as_raw() == session.uid,
        "only the session owner or root can disconnect"
    );
    let pid = Pid::from_raw(session.pid).context("invalid session PID")?;
    let descriptor = pidfd_open(pid, PidfdFlags::empty())?;
    let executable = fs::read_link(format!("/proc/{}/exe", session.pid));
    let executable_matches = match executable {
        Ok(path) => path.file_name().and_then(|name| name.to_str()) == Some("mysecureshell"),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            // Container root may lack ptrace access to /proc/PID/exe. In that case
            // restrict the signal to an unprivileged process with all four UIDs
            // matching the registry owner. A forged name cannot cross UID boundaries.
            unprivileged_owner(session.pid, session.uid)
                && fs::read_to_string(format!("/proc/{}/comm", session.pid))
                    .is_ok_and(|name| name.trim_end() == "mysecureshell")
        }
        Err(error) => return Err(error).context("read target executable"),
    };
    ensure!(
        executable_matches && matches_process(session),
        "PID no longer identifies a MySecureShell session"
    );
    pidfd_send_signal(descriptor, Signal::TERM)?;
    Ok(())
}

fn unprivileged_owner(pid: i32, owner: u32) -> bool {
    if owner == 0 {
        return false;
    }
    let Ok(status) = fs::read_to_string(format!("/proc/{pid}/status")) else {
        return false;
    };
    let Some(uids) = status.lines().find_map(|line| line.strip_prefix("Uid:")) else {
        return false;
    };
    let mut ids = uids.split_ascii_whitespace();
    (0..4).all(|_| ids.next().and_then(|id| id.parse::<u32>().ok()) == Some(owner))
        && ids.next().is_none()
}

fn matches_process(session: &Session) -> bool {
    session.pid > 0
        && start_ticks(session.pid) == Some(session.start_ticks)
        && fs::metadata(format!("/proc/{}", session.pid))
            .is_ok_and(|process| process.uid() == session.uid)
}

fn start_ticks(pid: i32) -> Option<u64> {
    let record = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, values) = record.rsplit_once(") ")?;
    values.split_ascii_whitespace().nth(19)?.parse().ok()
}

#[cfg(test)]
mod tests;
