// SPDX-License-Identifier: GPL-2.0-only

use std::{ffi::OsString, path::PathBuf};

use clap::{ArgAction, Parser, Subcommand, ValueEnum, value_parser};

#[derive(Parser)]
#[command(name = "sftp-who", about = "List active MySecureShell sessions")]
pub(super) struct WhoArgs {
    /// Print only process IDs and usernames.
    #[arg(long = "sftp-kill")]
    pub only_pid: bool,

    /// Refresh the listing periodically, with a default interval of one second.
    #[arg(long = "while", value_name = "SECONDS", num_args = 0..=1, default_missing_value = "1", value_parser = value_parser!(u64).range(1..))]
    pub interval: Option<u64>,

    /// Accept the historical verbose flag.
    #[arg(short = 'v', action = ArgAction::Count)]
    verbose: u8,
}

#[derive(Parser)]
#[command(name = "sftp-state", about = "Inspect or change service availability")]
pub(super) struct StateArgs {
    /// Disconnect existing sessions when stopping the service. Also accepts -yes.
    #[arg(long = "yes")]
    pub force: bool,

    #[arg(value_enum, default_value_t = StateAction::Status)]
    pub action: StateAction,
}

#[derive(Clone, Copy, ValueEnum)]
pub(super) enum StateAction {
    /// Show whether new sessions are accepted.
    Status,
    /// Allow new sessions.
    #[value(alias = "active")]
    Start,
    /// Refuse new sessions.
    #[value(alias = "shutdown")]
    Stop,
    /// Refuse new sessions and disconnect existing sessions.
    #[value(name = "fullstop")]
    FullStop,
    /// Disconnect existing sessions and reopen the service.
    #[value(alias = "force-reload")]
    Restart,
}

#[derive(Parser)]
#[command(
    name = "sftp-kill",
    about = "Disconnect MySecureShell sessions",
    arg_required_else_help = true
)]
pub(super) struct KillArgs {
    /// Account name, or all to disconnect every session.
    #[arg(value_name = "USERNAME|all")]
    pub target: String,
}

#[derive(Parser)]
#[command(
    name = "sftp-user",
    about = "Manage local MySecureShell accounts",
    arg_required_else_help = true
)]
pub(super) struct UserArgs {
    #[command(subcommand)]
    pub action: UserAction,
}

#[derive(Subcommand)]
pub(super) enum UserAction {
    /// List accounts that use MySecureShell as their shell.
    List,
    /// Create a local MySecureShell account.
    Create {
        #[arg(value_name = "USERNAME", allow_hyphen_values = true)]
        user: String,
    },
    /// Delete a local account managed by MySecureShell.
    Delete {
        #[arg(value_name = "USERNAME", allow_hyphen_values = true)]
        user: String,
    },
}

#[derive(Parser)]
#[command(
    name = "sftp-verif",
    about = "Verify installation and configuration permissions"
)]
pub(super) struct VerifyArgs {
    /// Select a legacy or YAML configuration file.
    #[arg(long, value_name = "FILE")]
    pub config: Option<PathBuf>,
}

#[derive(Parser)]
#[command(
    name = "sftp-admin",
    about = "Open a remote MySecureShell administration session",
    after_help = "Pass OpenSSH options followed by USER@HOST. Run help in the session to list its commands.",
    arg_required_else_help = true
)]
pub(super) struct RemoteArgs {
    #[arg(value_name = "SSH_ARG", required = true, num_args = 1.., trailing_var_arg = true, allow_hyphen_values = true)]
    pub ssh: Vec<OsString>,
}
