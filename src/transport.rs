// SPDX-License-Identifier: GPL-2.0-only

use std::{
    io::{self, Read, Write},
    os::fd::{AsFd, OwnedFd},
    time::{Duration, Instant, SystemTime},
};

use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use rustix::{
    fs::{OFlags, fcntl_getfl, fcntl_setfl},
    io::{dup, read, write},
};

use crate::{
    config::{OptionName as Opt, Policy},
    state,
};

pub struct Transport {
    descriptor: OwnedFd,
    idle: Option<Duration>,
    deadline: Option<Instant>,
    local: u64,
    global: u64,
    nanos_per_byte: u64,
    refresh: Instant,
    next_chunk: Instant,
}

pub fn stdio(policy: &Policy) -> io::Result<(Transport, Transport)> {
    let idle = nonzero_duration(policy.number(Opt::IdleTimeOut));
    let now = Instant::now();
    let mut deadline = nonzero_duration(policy.number(Opt::ConnectionMaxLife))
        .and_then(|life| now.checked_add(life));
    if let Some(expiry) = policy.expiry().map_err(io::Error::other)? {
        let remain = expiry
            .duration_since(SystemTime::now())
            .map_err(|_| io::Error::new(io::ErrorKind::PermissionDenied, "account is expired"))?;
        let limit = now
            .checked_add(remain)
            .ok_or_else(|| io::Error::other("ExpireDate is out of range"))?;
        deadline = Some(deadline.map_or(limit, |deadline| deadline.min(limit)));
    }
    let input = Transport::new(
        dup(std::io::stdin())?,
        idle,
        deadline,
        configured_rate(
            policy,
            Opt::Upload,
            Opt::GlobalUpload,
            Opt::ByPassGlobalUpload,
        ),
    )?;
    let output = Transport::new(
        dup(std::io::stdout())?,
        idle,
        deadline,
        configured_rate(
            policy,
            Opt::Download,
            Opt::GlobalDownload,
            Opt::ByPassGlobalDownload,
        ),
    )?;
    Ok((input, output))
}

impl Transport {
    fn new(
        descriptor: OwnedFd,
        idle: Option<Duration>,
        deadline: Option<Instant>,
        limits: (u64, u64),
    ) -> io::Result<Self> {
        fcntl_setfl(&descriptor, fcntl_getfl(&descriptor)? | OFlags::NONBLOCK)?;
        let now = Instant::now();
        let mut transport = Self {
            descriptor,
            idle,
            deadline,
            local: limits.0,
            global: limits.1,
            nanos_per_byte: 0,
            refresh: now,
            next_chunk: now,
        };
        transport.refresh_rates();
        Ok(transport)
    }

    fn wait(&self, readiness: PollFlags) -> io::Result<()> {
        let start = Instant::now();
        if self
            .deadline
            .is_some_and(|deadline| self.next_chunk >= deadline)
        {
            return Err(io::Error::from(io::ErrorKind::TimedOut));
        }
        let delay = self.next_chunk.saturating_duration_since(start);
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
        let idle_deadline = self.idle.and_then(|idle| Instant::now().checked_add(idle));
        loop {
            let deadline = match (self.deadline, idle_deadline) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (life, idle) => life.or(idle),
            };
            let timeout = match deadline {
                Some(limit) => {
                    let remaining = limit.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(io::Error::from(io::ErrorKind::TimedOut));
                    }
                    PollTimeout::try_from(remaining).unwrap_or(PollTimeout::MAX)
                }
                None => PollTimeout::NONE,
            };
            match poll(
                &mut [PollFd::new(self.descriptor.as_fd(), readiness)],
                timeout,
            ) {
                Ok(0) => {
                    if deadline.is_some_and(|limit| Instant::now() >= limit) {
                        return Err(io::Error::from(io::ErrorKind::TimedOut));
                    }
                }
                Ok(_) => return Ok(()),
                Err(nix::errno::Errno::EINTR) => {}
                Err(error) => return Err(io::Error::from_raw_os_error(error as i32)),
            }
        }
    }

    fn refresh_rates(&mut self) {
        let now = Instant::now();
        if now < self.refresh {
            return;
        }
        let local = if self.local == 0 {
            0
        } else {
            1_000_000_000_u64.div_ceil(self.local)
        };
        let shared = if self.global == 0 {
            0
        } else {
            let peers = state::sessions().map_or_else(
                |_| state::MAX_ACTIVE as u64,
                |sessions| (sessions.len() as u64).max(1),
            );
            peers.saturating_mul(1_000_000_000).div_ceil(self.global)
        };
        self.nanos_per_byte = local.max(shared);
        self.refresh = now.checked_add(Duration::from_secs(1)).unwrap_or(now);
    }

    fn chunk_limit(&mut self, length: usize) -> usize {
        self.refresh_rates();
        let Some(chunk) = 100_000_000_u64.checked_div(self.nanos_per_byte) else {
            return length;
        };
        length.min(usize::try_from(chunk.max(1)).unwrap_or(usize::MAX))
    }

    fn charge(&mut self, length: usize) {
        let nanos = (length as u64).saturating_mul(self.nanos_per_byte);
        let now = Instant::now();
        self.next_chunk = now.checked_add(Duration::from_nanos(nanos)).unwrap_or(now);
    }
}

impl Read for Transport {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let length = self.chunk_limit(buffer.len());
        let buffer = buffer
            .get_mut(..length)
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        loop {
            self.wait(PollFlags::POLLIN)?;
            match read(&self.descriptor, &mut *buffer) {
                Ok(size) => {
                    self.charge(size);
                    return Ok(size);
                }
                Err(rustix::io::Errno::INTR | rustix::io::Errno::AGAIN) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
}

impl Write for Transport {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let bytes = bytes
            .get(..self.chunk_limit(bytes.len()))
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        loop {
            self.wait(PollFlags::POLLOUT)?;
            match write(&self.descriptor, bytes) {
                Ok(size) => {
                    self.charge(size);
                    return Ok(size);
                }
                Err(rustix::io::Errno::INTR | rustix::io::Errno::AGAIN) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn nonzero_duration(seconds: u64) -> Option<Duration> {
    (seconds > 0).then(|| Duration::from_secs(seconds))
}

fn configured_rate(policy: &Policy, local: Opt, global: Opt, bypass: Opt) -> (u64, u64) {
    let global = if policy.flag(bypass) {
        0
    } else {
        policy.number(global)
    };
    (policy.number(local), global)
}

#[cfg(test)]
mod tests;
