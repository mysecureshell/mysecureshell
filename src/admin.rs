// SPDX-License-Identifier: GPL-2.0-only

use std::{env, process::ExitCode};

#[cfg(not(target_os = "linux"))]
use anyhow::Result;

#[derive(Clone, Copy)]
pub enum Tool {
    Who,
    State,
    Kill,
    User,
    Verify,
    Admin,
}

pub fn main(tool: Tool) -> ExitCode {
    if let Err(error) = run(tool, env::args().skip(1).collect()) {
        eprintln!("mysecureshell: {error:#}");
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(not(target_os = "linux"))]
fn run(_tool: Tool, _arguments: Vec<String>) -> Result<()> {
    anyhow::bail!("MySecureShell administration requires Linux");
}

#[cfg(target_os = "linux")]
mod linux {
    use super::Tool;
    use crate::{
        config::{Document, active_config},
        sftp, state,
    };
    use anyhow::{Context, Result, bail, ensure};
    use nix::unistd::{User, getuid};
    use std::{
        fs,
        io::{self, IsTerminal, Write},
        os::unix::fs::MetadataExt,
        path::Path,
        process::Command,
        thread,
        time::Duration,
    };

    const SHELL: &str = "/usr/bin/mysecureshell";

    pub fn run(tool: Tool, arguments: Vec<String>) -> Result<()> {
        match tool {
            Tool::Who => who(&arguments),
            Tool::State => change_state(&arguments),
            Tool::Kill => kill(&arguments),
            Tool::User => user(&arguments),
            Tool::Verify => verify(&arguments),
            Tool::Admin => sftp::remote_client(&arguments),
        }
    }

    fn who(args: &[String]) -> Result<()> {
        let mut interval = None;
        let mut only_pid = false;
        let mut args = args.iter().peekable();
        while let Some(argument) = args.next() {
            match argument.as_str() {
                "--sftp-kill" => only_pid = true,
                "-v" => {}
                "--while" => {
                    let seconds = args
                        .next_if(|argument| !argument.starts_with('-'))
                        .map(|arg| arg.parse())
                        .transpose()?
                        .unwrap_or(1);
                    ensure!(seconds > 0, "refresh interval must be positive");
                    interval = Some(Duration::from_secs(seconds));
                }
                "-h" | "--help" => {
                    println!("Usage: sftp-who [-v] [--while [seconds]]");
                    return Ok(());
                }
                _ => bail!("unknown option {argument:?}"),
            }
        }
        let path = active_config(None)?;
        Document::read(&path)?;
        loop {
            let sessions = state::sessions()?;
            if !only_pid {
                println!("--- {} clients ---", sessions.len());
            }
            for session in sessions {
                if only_pid {
                    println!("{} {}", session.pid, session.user);
                } else {
                    let peer = session
                        .peer
                        .map_or_else(|| "local".to_owned(), |ip| ip.to_string());
                    println!("PID: {}   Name: {}   IP: {peer}", session.pid, session.user);
                    println!("    Home: {}", session.home.display());
                    let path = session
                        .path
                        .as_deref()
                        .unwrap_or_else(|| Path::new("/"))
                        .display();
                    println!("    Status: {}    Path: {path}", session.phase.name());
                    println!("    Connected (epoch): {}", session.connected);
                    println!(
                        "    Total: Download: {} bytes   Upload: {} bytes",
                        session.downloaded, session.uploaded
                    );
                }
            }
            io::stdout().flush()?;
            let Some(interval) = interval else {
                return Ok(());
            };
            thread::sleep(interval);
        }
    }

    fn change_state(args: &[String]) -> Result<()> {
        let force = args.iter().any(|arg| arg == "-yes");
        let commands: Vec<_> = args
            .iter()
            .map(String::as_str)
            .filter(|arg| *arg != "-yes")
            .collect();
        match commands.as_slice() {
            [] | ["status"] => println!(
                "Server is {}",
                if state::is_stopped()? { "down" } else { "up" }
            ),
            ["stop" | "shutdown" | "fullstop" | "restart" | "force-reload"] => {
                let command = commands.first().context("missing state command")?;
                state::set_stopped(true)?;
                let restart = matches!(*command, "restart" | "force-reload");
                if force || restart || *command == "fullstop" {
                    disconnect_sessions("all")?;
                }
                if restart {
                    state::set_stopped(false)?;
                    println!("Server is now online.");
                } else {
                    println!("Server is down for new connections.");
                }
            }
            ["start" | "active"] => {
                state::set_stopped(false)?;
                println!("Server is now online.");
            }
            ["-h" | "--help"] => {
                println!("Usage: sftp-state [-yes] [status|start|stop|fullstop|restart]")
            }
            _ => bail!("usage: sftp-state [-yes] [status|start|stop|fullstop|restart]"),
        }
        Ok(())
    }

    fn kill(args: &[String]) -> Result<()> {
        match args {
            [name] if name != "--help" && name != "-h" => disconnect_sessions(name),
            _ => {
                println!("Usage: sftp-kill USERNAME|all");
                Ok(())
            }
        }
    }

    fn disconnect_sessions(name: &str) -> Result<()> {
        for session in state::sessions()?
            .into_iter()
            .filter(|session| name == "all" || name == session.user)
        {
            state::disconnect(&session)
                .with_context(|| format!("disconnect {} on PID {}", session.user, session.pid))?;
            println!("Kill {} on PID {}", session.user, session.pid);
        }
        Ok(())
    }

    fn verify(args: &[String]) -> Result<()> {
        if matches!(args, [help] if matches!(help.as_str(), "-h" | "--help")) {
            println!("Usage: sftp-verif [--config FILE]");
            return Ok(());
        }
        let path = match args {
            [] => active_config(None)?,
            [option, path] if option == "--config" => active_config(Some(Path::new(path)))?,
            _ => bail!("usage: sftp-verif [--config FILE]"),
        };
        println!("MySecureShell Verification Tool");
        for program in [
            "mysecureshell",
            "sftp-who",
            "sftp-state",
            "sftp-kill",
            "sftp-user",
            "sftp-verif",
            "sftp-admin",
        ] {
            let executable = ["/usr/bin", "/bin", "/usr/local/bin"]
                .into_iter()
                .map(|directory| Path::new(directory).join(program))
                .find(|path| path.is_file())
                .with_context(|| format!("missing {program}"))?;
            let metadata = fs::metadata(&executable)?;
            ensure!(
                metadata.uid() == 0 && metadata.mode() & 0o022 == 0 && metadata.mode() & 0o111 != 0,
                "unsafe executable ownership or mode for {}",
                executable.display()
            );
            println!("{} [ OK ]", executable.display());
        }
        let metadata = fs::metadata(&path)?;
        ensure!(
            metadata.is_file() && metadata.uid() == 0 && metadata.mode() & 0o022 == 0,
            "unsafe configuration permissions for {}",
            path.display()
        );
        Document::read(&path)?;
        println!("{} [ OK ]", path.display());
        Ok(())
    }

    fn user(args: &[String]) -> Result<()> {
        match args {
            [command] if command == "list" => {
                let users = fs::read_to_string("/etc/passwd")?;
                for entry in users.lines() {
                    let Some((name, shell)) = entry.split_once(':').and_then(|(name, rest)| {
                        rest.rsplit_once(':').map(|(_, shell)| (name, shell))
                    }) else {
                        continue;
                    };
                    if shell.ends_with("/mysecureshell") {
                        println!("{name}");
                    }
                }
            }
            [command, user] if matches!(command.as_str(), "create" | "delete") => {
                ensure!(getuid().is_root(), "account management requires root");
                ensure!(!user.is_empty() && user.len() <= 32 && !user.starts_with('-')
                    && user.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
                    "invalid account name");
                if command == "create" {
                    let status = Command::new("/usr/sbin/useradd")
                        .args(["-m", "-s", SHELL, "--", user])
                        .status()?;
                    ensure!(status.success(), "useradd failed with {status}");
                    if io::stdin().is_terminal() && io::stdout().is_terminal() {
                        let status = Command::new("/usr/bin/passwd")
                            .arg("--")
                            .arg(user)
                            .status()?;
                        ensure!(
                            status.success(),
                            "account created with its password locked; passwd failed with {status}"
                        );
                    } else {
                        println!(
                            "Account {user} created. Set its password with passwd or provision a public key."
                        );
                    }
                } else {
                    let current = User::from_name(user)?.context("account does not exist")?;
                    ensure!(
                        !current.uid.is_root() && current.shell.ends_with("mysecureshell"),
                        "the account is not managed by MySecureShell"
                    );
                    let status = Command::new("/usr/sbin/userdel")
                        .args(["--", user])
                        .status()?;
                    ensure!(status.success(), "userdel failed with {status}");
                }
            }
            [] | [_] => println!("Usage: sftp-user [list|create USERNAME|delete USERNAME]"),
            _ => bail!("usage: sftp-user [list|create USERNAME|delete USERNAME]"),
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
use linux::run;
