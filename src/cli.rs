// SPDX-License-Identifier: GPL-2.0-only

use std::{
    io::{self, Write},
    process::ExitCode,
};

use clap::error::ErrorKind;

pub fn report_error(error: &clap::Error) -> ExitCode {
    if error.kind() == ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand {
        return match writeln!(io::stdout().lock(), "{error}") {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        };
    }
    if error.print().is_err() {
        return ExitCode::FAILURE;
    }
    ExitCode::from(u8::try_from(error.exit_code()).unwrap_or(1))
}
