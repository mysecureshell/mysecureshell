// SPDX-License-Identifier: GPL-2.0-only

use std::{env, process::ExitCode};

#[cfg(not(target_os = "linux"))]
use anyhow::Result;

#[cfg(target_os = "linux")]
mod cli;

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
    if let Err(error) = run(tool, env::args_os()) {
        if let Some(error) = error.downcast_ref::<clap::Error>() {
            return crate::cli::report_error(error);
        }
        eprintln!("mysecureshell: {error:#}");
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(not(target_os = "linux"))]
fn run(_tool: Tool, _arguments: impl Iterator<Item = std::ffi::OsString>) -> Result<()> {
    anyhow::bail!("MySecureShell administration requires Linux");
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{
        Tool,
        cli::{
            KillArgs, RemoteArgs, StateAction, StateArgs, UserAction, UserArgs, VerifyArgs, WhoArgs,
        },
    };
    use crate::{
        config::{Document, active_config},
        sftp, state,
    };
    use anyhow::{Context, Result, ensure};
    use clap::Parser;
    use nix::unistd::{User, getuid};
    use std::{
        ffi::OsString,
        fs,
        io::{self, IsTerminal, Write},
        os::unix::fs::MetadataExt,
        path::Path,
        process::Command,
        thread,
        time::Duration,
    };

    const SHELL: &str = "/usr/bin/mysecureshell";

    pub fn run(tool: Tool, arguments: impl Iterator<Item = OsString>) -> Result<()> {
        match tool {
            Tool::Who => who(WhoArgs::try_parse_from(arguments)?),
            Tool::State => {
                let arguments = arguments.map(|argument| {
                    if argument == "-yes" {
                        OsString::from("--yes")
                    } else {
                        argument
                    }
                });
                change_state(StateArgs::try_parse_from(arguments)?)
            }
            Tool::Kill => disconnect_sessions(&KillArgs::try_parse_from(arguments)?.target),
            Tool::User => user(UserArgs::try_parse_from(arguments)?.action),
            Tool::Verify => verify(VerifyArgs::try_parse_from(arguments)?.config.as_deref()),
            Tool::Admin => sftp::remote_client(&RemoteArgs::try_parse_from(arguments)?.ssh),
        }
    }

    fn who(args: WhoArgs) -> Result<()> {
        let interval = args.interval.map(Duration::from_secs);
        let path = active_config(None)?;
        Document::read(&path)?;
        loop {
            let sessions = state::sessions()?;
            if !args.only_pid {
                println!("--- {} clients ---", sessions.len());
            }
            for session in sessions {
                if args.only_pid {
                    println!("{} {}", session.pid, session.user);
                } else {
                    let peer = session
                        .peer
                        .map_or_else(|| "local".to_owned(), |ip| ip.to_string());
                    println!("PID: {}   Name: {}   IP: {peer}", session.pid, session.user);
                    println!("    Home: {}", session.home.display());
                    let path = session.path.as_deref().unwrap_or("/");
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

    fn change_state(args: StateArgs) -> Result<()> {
        match args.action {
            StateAction::Status => println!(
                "Server is {}",
                if state::is_stopped()? { "down" } else { "up" }
            ),
            StateAction::Stop | StateAction::FullStop | StateAction::Restart => {
                state::set_stopped(true)?;
                let restart = matches!(args.action, StateAction::Restart);
                if args.force || restart || matches!(args.action, StateAction::FullStop) {
                    disconnect_sessions("all")?;
                }
                if restart {
                    state::set_stopped(false)?;
                    println!("Server is now online.");
                } else {
                    println!("Server is down for new connections.");
                }
            }
            StateAction::Start => {
                state::set_stopped(false)?;
                println!("Server is now online.");
            }
        }
        Ok(())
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

    fn verify(config: Option<&Path>) -> Result<()> {
        let path = active_config(config)?;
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

    fn user(action: UserAction) -> Result<()> {
        match &action {
            UserAction::List => {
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
            UserAction::Create { user } | UserAction::Delete { user } => {
                ensure!(getuid().is_root(), "account management requires root");
                ensure!(!user.is_empty() && user.len() <= 32 && !user.starts_with('-')
                    && user.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
                    "invalid account name");
                if matches!(action, UserAction::Create { .. }) {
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
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
use linux::run;
