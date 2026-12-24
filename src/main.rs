// SPDX-License-Identifier: GPL-2.0-only

use std::{
    env,
    ffi::OsString,
    path::{Path, PathBuf},
    process::ExitCode,
};

use anyhow::{Context, Result, bail, ensure};
use mysecureshell::config::{Document, Identity, active_config};
use nix::unistd::{Group, User, getegid, geteuid, getgid, getuid};

fn main() -> ExitCode {
    if let Err(error) = run(env::args_os().skip(1)) {
        eprintln!("mysecureshell: {error:#}");
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
    }
}

fn run(args: impl Iterator<Item = OsString>) -> Result<()> {
    ensure!(
        getuid() == geteuid() && getgid() == getegid(),
        "mysecureshell must not be installed setuid or setgid"
    );
    let mut args = args.peekable();
    let mut config = None;
    let mut check = false;
    let mut command = None;
    while let Some(argument) = args.next() {
        match argument.to_str() {
            Some("--config") => {
                ensure!(config.is_none(), "multiple configuration files specified");
                config = Some(PathBuf::from(
                    args.next().context("--config requires a path")?,
                ));
            }
            Some("--configtest") => check = true,
            Some("-v") => {}
            Some("--convert-config") => {
                ensure!(
                    !check && config.is_none(),
                    "--convert-config cannot be combined with configuration selection"
                );
                let source = args
                    .next()
                    .context("--convert-config requires a legacy source")?;
                let output = args
                    .next()
                    .context("--convert-config requires a YAML destination")?;
                ensure!(
                    args.next().is_none(),
                    "--convert-config requires exactly two paths"
                );
                return Document::convert(Path::new(&source), Path::new(&output));
            }
            Some("-c") => {
                let mut words = OsString::new();
                for word in args.by_ref() {
                    if !words.is_empty() {
                        words.push(" ");
                    }
                    words.push(word);
                }
                ensure!(!words.is_empty(), "-c requires a command");
                command = Some(words);
                break;
            }
            Some("--help" | "-h") => {
                print_help();
                return Ok(());
            }
            Some("--version") => {
                println!("MySecureShell is version {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            _ => bail!("unknown option {:?}", argument),
        }
    }

    ensure!(
        command.is_none() || !check,
        "--configtest cannot run a session"
    );
    let config = active_config(config.as_deref())?;
    let identity = identity()?;
    let document = if check {
        Document::read(&config)?
    } else {
        Document::read_session(&config)?
    };
    let policy = document.evaluate(&identity)?;
    if check {
        println!("--- {} ---", identity.user);
        policy.print(&mut std::io::stdout().lock())?;
        println!("Config is valid.");
        return Ok(());
    }

    if let Some(command) = command.as_deref()
        && sftp_command(command)
    {
        return sftp_session(&policy, &identity);
    }

    ensure!(
        !policy
            .expiry()?
            .is_some_and(|expiry| expiry <= std::time::SystemTime::now()),
        "account is expired"
    );
    ensure!(
        !policy.flag(mysecureshell::config::OptionName::DisableAccount),
        "account is disabled"
    );
    shell(&policy, command.as_deref())
}

fn sftp_command(command: &std::ffi::OsStr) -> bool {
    let Some(command) = command.to_str() else {
        return false;
    };
    let mut words = command.split_ascii_whitespace();
    let Some(executable) = words.next() else {
        return false;
    };
    let allowed = Path::new(executable)
        .file_name()
        .and_then(|part| part.to_str())
        .is_some_and(|name| {
            matches!(
                name,
                "sftp-server" | "mysecureshell" | "MySecureShell" | "internal-sftp"
            )
        });
    allowed
        && matches!(
            (words.next(), words.next(), words.next()),
            (None, None, None) | (Some("-c"), Some("sftp-server"), None)
        )
}

fn shell(policy: &mysecureshell::config::Policy, command: Option<&std::ffi::OsStr>) -> Result<()> {
    use mysecureshell::config::OptionName::Shell;
    use std::{os::unix::process::CommandExt, process::Command};

    let shell = Path::new(policy.text(Shell).context("Shell access is disabled")?);
    ensure!(shell.is_absolute(), "Shell must be an absolute path");
    let current = env::current_exe()?.canonicalize()?;
    ensure!(
        shell.canonicalize()? != current,
        "Shell cannot refer to mysecureshell"
    );
    let mut child = Command::new(shell);
    if let Some(command) = command {
        child
            .arg("-c")
            .arg(command)
            .env("SSH_ORIGINAL_COMMAND", command);
    }
    Err(child.exec()).with_context(|| format!("execute {}", shell.display()))
}

#[cfg(target_os = "linux")]
fn sftp_session(policy: &mysecureshell::config::Policy, identity: &Identity) -> Result<()> {
    use mysecureshell::{sftp, transport};
    ensure!(
        !geteuid().is_root(),
        "SFTP sessions must run as an unprivileged user"
    );
    let mut guard = mysecureshell::state::SessionGuard::register(identity, policy)?;
    rustix::process::umask(rustix::fs::Mode::empty());
    let (mut input, mut output) = transport::stdio(policy)?;
    sftp::serve(policy, identity, &mut guard, &mut input, &mut output).context("serve SFTP session")
}

#[cfg(not(target_os = "linux"))]
fn sftp_session(_policy: &mysecureshell::config::Policy, _identity: &Identity) -> Result<()> {
    bail!("SFTP sessions require Linux");
}

fn identity() -> Result<Identity> {
    let user = User::from_uid(getuid())?.context("no account for the calling UID")?;
    #[cfg(target_os = "linux")]
    let mut groups = nix::unistd::getgroups()?;
    #[cfg(not(target_os = "linux"))]
    let mut groups = Vec::new();
    groups.push(getgid());
    groups.sort_unstable_by_key(|group| group.as_raw());
    groups.dedup();
    let groups = groups
        .into_iter()
        .map(Group::from_gid)
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .flatten()
        .map(|group| group.name)
        .collect();
    let connection = env::var("SSH_CONNECTION").unwrap_or_default();
    let mut fields = connection.split_ascii_whitespace();
    let peer = fields.next().and_then(|value| value.parse().ok());
    let server = fields
        .nth(1)
        .and_then(|value| value.parse().ok())
        .zip(fields.next().and_then(|value| value.parse().ok()))
        .map(|(address, port)| std::net::SocketAddr::new(address, port));
    Ok(Identity {
        user: user.name,
        groups,
        home: user.dir,
        peer,
        server,
    })
}

fn print_help() {
    println!(
        "Usage: mysecureshell [--config FILE] --configtest
       mysecureshell --convert-config SOURCE DESTINATION.yaml
       mysecureshell [--config FILE] -c sftp-server
       mysecureshell --version"
    );
}

#[cfg(test)]
#[path = "main/tests.rs"]
mod tests;
