// SPDX-License-Identifier: GPL-2.0-only

use std::{
    env,
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    process::ExitCode,
};

use anyhow::{Context, Result, ensure};
use clap::{ArgAction, Parser};
use mysecureshell::config::{Document, Identity, active_config};
use nix::unistd::{Group, User, getegid, geteuid, getgid, getuid};

#[derive(Parser)]
#[command(
    name = "mysecureshell",
    about = "SFTP server and account policy for OpenSSH"
)]
struct Arguments {
    /// Select a legacy or YAML configuration file.
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,

    /// Validate the configuration and print the effective account policy.
    #[arg(long = "configtest", conflicts_with = "command")]
    check: bool,

    /// Convert a legacy configuration into a new YAML file.
    #[arg(long, action = ArgAction::Set, num_args = 2, value_names = ["SOURCE", "DESTINATION"], conflicts_with_all = ["config", "check", "command"])]
    convert_config: Option<Vec<PathBuf>>,

    /// Run an OpenSSH subsystem or delegate the command to the configured shell.
    #[arg(short = 'c', action = ArgAction::Set, value_name = "COMMAND", num_args = 1.., allow_hyphen_values = true)]
    command: Option<Vec<OsString>>,

    /// Accept the historical verbose flag.
    #[arg(short = 'v', action = ArgAction::Count)]
    verbose: u8,

    /// Print the installed version.
    #[arg(long)]
    version: bool,
}

fn main() -> ExitCode {
    if let Err(error) = run() {
        if let Some(error) = error.downcast_ref::<clap::Error>() {
            return mysecureshell::cli::report_error(error);
        }
        eprintln!("mysecureshell: {error:#}");
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
    }
}

fn run() -> Result<()> {
    ensure!(
        getuid() == geteuid() && getgid() == getegid(),
        "mysecureshell must not be installed setuid or setgid"
    );
    let args = Arguments::try_parse()?;
    if args.version {
        println!("MySecureShell is version {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if let Some(paths) = args.convert_config.as_deref() {
        let [source, output] = paths else {
            anyhow::bail!("conversion requires exactly two paths");
        };
        return Document::convert(source, output);
    }
    let command = args.command.as_deref().map(join_command).transpose()?;
    let config = active_config(args.config.as_deref())?;
    let identity = identity()?;
    let policy = {
        let document = if args.check {
            Document::read(&config)?
        } else {
            Document::read_session(&config)?
        };
        document.evaluate(&identity)?
    };
    if args.check {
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

fn join_command(words: &[OsString]) -> Result<OsString> {
    let first = words
        .iter()
        .position(|word| !word.is_empty())
        .context("-c requires a command")?;
    Ok(words[first..].join(OsStr::new(" ")))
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
    anyhow::bail!("SFTP sessions require Linux");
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

#[cfg(test)]
#[path = "main/tests.rs"]
mod tests;
