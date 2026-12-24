// SPDX-License-Identifier: GPL-2.0-only

use std::{
    ffi::OsStr,
    fs::OpenOptions,
    io::{self, BufRead, Read, Seek, SeekFrom, Write},
    os::unix::fs::OpenOptionsExt,
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand, ValueEnum};

use super::{
    Failure, STATUS, status,
    wire::{self, Packet, Reply},
};
use crate::{
    config::{OptionName as Opt, Policy},
    state,
};

pub fn run(policy: &Policy, input: &mut impl Read, out: &mut impl Write) -> io::Result<()> {
    let full = policy.flag(Opt::IsAdmin);
    if !full && !policy.flag(Opt::IsSimpleAdmin) {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    Reply::new(2, if full { 255 } else { 254 }).write(out)?;
    let mut buffer = Vec::new();
    while wire::read_frame(input, &mut buffer)? {
        let mut packet = Packet::new(&buffer);
        let kind = packet.byte()?;
        let reply = match request(policy, full, kind, &mut packet) {
            Ok(reply) => reply,
            Err(error) => {
                let (code, message) = error.status(3);
                status(0, code, message)?
            }
        };
        reply.write(out)?;
    }
    Ok(())
}

fn request(
    policy: &Policy,
    full: bool,
    kind: u8,
    packet: &mut Packet<'_>,
) -> Result<Reply, Failure> {
    match kind {
        210 => {
            packet.end()?;
            let mut list = String::new();
            for session in state::sessions().map_err(|_| Failure::Failed)? {
                use std::fmt::Write as _;
                writeln!(
                    list,
                    "PID: {}   Name: {}   IP: {:?}",
                    session.pid, session.user, session.peer
                )
                .map_err(|_| Failure::Failed)?;
            }
            let mut reply = Reply::default();
            reply.byte(211);
            reply.string(list.as_bytes())?;
            Ok(reply)
        }
        212 if full => {
            let pid = packet.u32()?;
            packet.end()?;
            for session in state::sessions().map_err(|_| Failure::Failed)? {
                if session.pid == i32::try_from(std::process::id()).map_err(|_| Failure::Failed)? {
                    continue;
                }
                if pid == 0 || Some(pid) == u32::try_from(session.pid).ok() {
                    state::disconnect(&session).map_err(|_| Failure::Denied)?;
                }
            }
            Ok(status(0, 0, b"Success")?)
        }
        213 if full => {
            let action = packet.byte()?;
            packet.end()?;
            state::set_stopped(action == 0).map_err(|_| Failure::Denied)?;
            Ok(status(0, 0, b"Success")?)
        }
        214 => {
            packet.end()?;
            let active = !state::is_stopped().map_err(|_| Failure::Failed)?;
            let mut reply = Reply::default();
            reply.byte(215);
            reply.byte(u8::from(active));
            Ok(reply)
        }
        216 if full => {
            let size = u64::from(packet.u32()?.min(128 * 1024));
            packet.end()?;
            let path = policy
                .text(Opt::LogFile)
                .unwrap_or("/var/log/sftp-server.log");
            let mut file = OpenOptions::new()
                .read(true)
                .custom_flags(nix::libc::O_NONBLOCK | nix::libc::O_NOFOLLOW)
                .open(path)?;
            let meta = file.metadata()?;
            if !meta.is_file() {
                return Err(Failure::Denied);
            }
            file.seek(SeekFrom::Start(meta.len().saturating_sub(size)))?;
            let mut bytes = Vec::new();
            file.take(size).read_to_end(&mut bytes)?;
            let mut reply = Reply::new(103, 0);
            reply.string(&bytes)?;
            Ok(reply)
        }
        _ => Err(Failure::Unsupported),
    }
}

#[derive(Parser)]
#[command(
    name = "sftp-admin",
    no_binary_name = true,
    about = "Remote administration commands"
)]
struct PromptArgs {
    #[command(subcommand)]
    action: PromptAction,
}

#[derive(Subcommand)]
enum PromptAction {
    /// List active sessions.
    List,
    /// Disconnect a session by PID, or use 0 for all sessions.
    Kill { pid: u32 },
    /// Show service status or request a state change.
    Server { action: Option<ServerAction> },
    /// Read the last BYTES bytes of the server log.
    Log { bytes: u32 },
    /// Close the administration session.
    Quit,
}

#[derive(Clone, Copy, ValueEnum)]
enum ServerAction {
    Start,
    Stop,
}

pub fn client(args: &[impl AsRef<OsStr>]) -> Result<()> {
    let mut child = Command::new("ssh")
        .args([
            "-oForwardX11=no",
            "-oForwardAgent=no",
            "-oClearAllForwardings=yes",
            "-s",
        ])
        .args(args)
        .arg("sftp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .context("start OpenSSH client")?;
    let result = (|| {
        let mut input = child.stdout.take().context("missing SSH stdout")?;
        let mut out = child.stdin.take().context("missing SSH stdin")?;
        let mut buffer = Vec::new();
        Reply::new(1, 255).write(&mut out)?;
        ensure!(
            wire::read_frame(&mut input, &mut buffer)?,
            "remote server closed the session"
        );
        let mut version = Packet::new(&buffer);
        ensure!(
            version.byte()? == 2 && matches!(version.u32()?, 254 | 255),
            "remote server denied administration"
        );
        let terminal = io::stdin();
        let mut terminal = terminal.lock();
        loop {
            print!("> ");
            io::stdout().flush()?;
            let mut command = String::new();
            if terminal.read_line(&mut command)? == 0 {
                break;
            }
            if command.trim().is_empty() {
                continue;
            }
            let action = match PromptArgs::try_parse_from(command.split_whitespace()) {
                Ok(args) => args.action,
                Err(error) => {
                    error.print()?;
                    continue;
                }
            };
            let mut request = Reply::default();
            match action {
                PromptAction::Quit => break,
                PromptAction::List => request.byte(210),
                PromptAction::Kill { pid } => {
                    request.byte(212);
                    request.u32(pid);
                }
                PromptAction::Server { action: None } => request.byte(214),
                PromptAction::Server {
                    action: Some(action),
                } => {
                    request.byte(213);
                    request.byte(u8::from(matches!(action, ServerAction::Start)));
                }
                PromptAction::Log { bytes } => {
                    request.byte(216);
                    request.u32(bytes);
                }
            }
            request.write(&mut out)?;
            ensure!(
                wire::read_frame(&mut input, &mut buffer)?,
                "remote server closed the session"
            );
            let mut reply = Packet::new(&buffer);
            match reply.byte()? {
                211 => println!("{}", String::from_utf8_lossy(reply.string(wire::MAX_DATA)?)),
                215 => println!(
                    "Server is {}.",
                    if reply.byte()? == 1 {
                        "online"
                    } else {
                        "offline"
                    }
                ),
                103 => {
                    reply.u32()?;
                    io::stdout().write_all(reply.string(wire::MAX_DATA)?)?;
                    println!();
                }
                STATUS => {
                    reply.u32()?;
                    let code = reply.u32()?;
                    let message = reply.string(4096)?;
                    if code == 0 {
                        println!("Done.");
                    } else {
                        println!("Error: {}", String::from_utf8_lossy(message));
                    }
                }
                other => bail!("unexpected administration reply {other}"),
            }
        }
        Ok(())
    })();
    let completion = child.wait().context("wait for OpenSSH client");
    result?;
    ensure!(completion?.success(), "OpenSSH client ended unsuccessfully");
    Ok(())
}
