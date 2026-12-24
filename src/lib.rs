// SPDX-License-Identifier: GPL-2.0-only

//! MySecureShell's configuration and SFTP session implementation.

pub mod cli;
pub mod config;

#[cfg(target_os = "linux")]
pub mod sftp;
#[cfg(target_os = "linux")]
pub mod state;
#[cfg(target_os = "linux")]
pub mod transport;

pub mod admin;

#[cfg(all(test, target_os = "linux"))]
mod tests;
