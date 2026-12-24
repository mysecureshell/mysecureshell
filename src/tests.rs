// SPDX-License-Identifier: GPL-2.0-only

use std::{fs, path::Path};

use anyhow::Result;

use crate::config::{Document, Identity, Policy};

pub(crate) fn policy(home: &Path, options: &str) -> Result<Policy> {
    let source = tempfile::NamedTempFile::new()?;
    fs::write(source.path(), options)?;
    Document::read(source.path())?.evaluate(&Identity {
        user: "fixture".into(),
        groups: Vec::new(),
        home: home.to_owned(),
        peer: None,
        server: None,
    })
}
