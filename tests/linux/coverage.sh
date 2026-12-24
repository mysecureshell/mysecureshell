#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
set -eu

test -f /.dockerenv
profiles=$(mktemp -d)
trap 'rm -rf -- "$profiles"' EXIT
# The instrumented subsystem and CLI binaries run under several fixture UIDs.
chmod 1777 "$profiles"
export CARGO_TARGET_DIR=/source/target/instrumented
env_script=$(cargo llvm-cov show-env --sh)
eval "$env_script"
export LLVM_PROFILE_FILE="$profiles/mysecureshell-%p-%m.profraw"
export MSS_TEST_PROFILE_FILE="$LLVM_PROFILE_FILE"

cargo build --locked --offline --workspace --all-targets --all-features
cargo test --locked --offline --workspace --all-features
sh tests/linux/run.sh

cp "$profiles"/*.profraw "$CARGO_LLVM_COV_TARGET_DIR/"
ignore='(^|/)tests(/|\.rs$)'
mkdir -p /coverage
cargo llvm-cov report --ignore-filename-regex "$ignore" --lcov --output-path /coverage/lcov.info
cargo llvm-cov report --ignore-filename-regex "$ignore" --html --output-dir /coverage
# The runner uploads these reports as an unprivileged user outside the container.
chmod a+r /coverage/lcov.info
chmod -R a+rX /coverage/html
cargo llvm-cov report --ignore-filename-regex "$ignore" --show-missing-lines --fail-under-lines 95
