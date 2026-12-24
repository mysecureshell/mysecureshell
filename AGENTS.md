# MySecureShell contributor instructions

## Compatibility

- The Rust port targets Linux. OpenSSH authenticates the user and starts the SFTP
  subsystem under that account. The application rejects setuid and setgid execution.
- Preserve the behavior of `mysecureshell`, `sftp-who`, `sftp-state`, `sftp-admin`,
  `sftp-user`, `sftp-kill` and `sftp-verif`, including their installed paths and the
  Debian package upgrade. The Rust suite runs the 54 historical XML scenarios
  and upgrades the prebuilt Debian package in an isolated container. The Java
  test project under `tests/src` is maintained separately from the Rust build.
- Keep `/etc/ssh/sftp_config` as the legacy default and `/etc/sshd/sftp_config` as its
  fallback when the default is absent. Activate YAML explicitly through
  `/etc/mysecureshell/config-path` or select a file for a command with `--config`.
  An invalid selected configuration must fail. Preserve rule order, include
  semantics and session variables in the converter. The example is
  `sftp_config.example.yaml`.

## Rust quality and safety

- Use the pinned toolchain in `rust-toolchain.toml` and run Cargo with `--locked`.
  Keep formatting and all-target, all-feature Clippy clean with `-D warnings`.
- Unsafe Rust is forbidden on every target. Production code also forbids
  `.unwrap()`, `.expect()` and `panic!`. Propagate errors with `Result` or handle
  them explicitly. Test functions may use these assertion conveniences.
- Define command-line interfaces and the `sftp-admin` prompt with Clap. Preserve
  the OpenSSH `-c` command tail, SSH option forwarding and legacy command aliases.
- Enforce wire, path and configuration limits before allocating or performing
  I/O. Preserve runtime ownership checks, file descriptor confinement through
  `openat2`, and PID identity checks before signalling through a PID file
  descriptor. Test Linux behavior on a kernel that supports those operations.
- Prefer borrowed byte slices for wire data and filenames. Fill the bounded
  reply buffer directly when possible, and allocate for transformations only
  where necessary. Preserve packet lengths, short reads, EOF, file offsets,
  text conversion, telemetry and bandwidth limits. Compare equivalent
  transfers before and after a performance change, checking the output bytes
  and measuring allocation volume and peak live memory separately.

## Validation

- `just check` runs formatting, Clippy, builds and tests. Put Rust unit tests in
  test modules and add focused regression tests for changed behavior.
- `just integration` exercises real OpenSSH sessions, the historical XML suite,
  Debian upgrade, Valgrind and the production Docker image. Use
  `just integration-suite` for the server suite or `just runtime-smoke` for the
  production image. Run the fixture scripts under `tests/linux/` through Docker.
- `just coverage` instruments the Rust server and tools, including subprocesses
  launched by OpenSSH. The CI gate requires at least 95% line coverage of Rust
  production sources. Inspect missed paths in `target/coverage/html/index.html`
  or use `target/coverage/lcov.info`.
