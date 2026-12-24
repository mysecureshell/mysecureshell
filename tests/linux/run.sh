#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
set -eu

target=${CARGO_TARGET_DIR:-/source/target}
sh tests/linux/setup.sh "$target/debug"
sh tests/linux/upgrade.sh "$target/debug" /fixtures/mysecureshell.deb
timeout 180 cargo test --locked --offline --test legacy -- --ignored --nocapture --test-threads=1
sh tests/linux/memcheck.sh
