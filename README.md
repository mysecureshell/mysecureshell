MySecureShell
=============

[![Rust CI](https://github.com/mysecureshell/mysecureshell/actions/workflows/rust.yml/badge.svg?branch=rust-port)](https://github.com/mysecureshell/mysecureshell/actions/workflows/rust.yml)

MySecureShell is a solution which has been made to bring **more features to sftp/scp protocol** given by OpenSSH. By default, OpenSSH brings a lot of liberty to connected users which imply to trust in your users. The goal of MySecureShell is to **offer the power and security of OpenSSH, with enhanced features** (like ACL) to restrict connected users.

MySecureShell was created because of the lack of file transfer features in OpenSSH. OpenSSH was not designed as a file transfer solution, that’s why we made MySecureShell.

**MySecureShell is not a patch for OpenSSH, it’s a shell for users**. It has the advantage to:

* Avoid including security holes in OpenSSH
* No dependency on against an OpenSSH version
* No OpenSSH recompilation is required

**So MySecureShell remains easy to install, secure and easy to configure.**

You can find the official [documentation here](https://mysecureshell.readthedocs.io/).

## Rust build on Linux

The Rust port ships `mysecureshell`, `sftp-who`, `sftp-state`, `sftp-admin`, `sftp-user`,
`sftp-kill`, and `sftp-verif`. OpenSSH authenticates the user and starts the external
subsystem. Run the server as the authenticated, unprivileged user on Linux with
`openat2` and PID file descriptor support.

Use `--help` for any binary, `sftp-user <command> --help` for an account command,
and `help` at the `sftp-admin` prompt. Pass OpenSSH options to `sftp-admin`
before the destination.

```sh
just check
just integration
just coverage
```

`just check` enforces formatting, a warning-free build, and Clippy on application
and test targets. Application code forbids unsafe blocks, `.unwrap()`, and
`.expect()`. Tests can use `.unwrap()` and `.expect()`.
`just integration` builds the Linux test image and the production image. It runs
the 54 historical fixtures through the Rust test harness, checks the upgrade
from the prebuilt Debian package to the Rust package, and runs an OpenSSH
transfer under Valgrind. It also starts the
production image with its default command and tests transfers before and after
YAML activation. To run only the production image checks, use `just runtime-smoke`.
The [Java test project](tests/pom.xml) remains available separately from the Rust build.

`just coverage` runs the Rust unit tests and the Linux integration suite with LLVM
instrumentation. The result includes the SFTP subsystem launched by OpenSSH and the
administration binaries. Local and CI runs require at least 95% line coverage
across the Rust production sources. Open `target/coverage/html/index.html` for the
per-file report, or import `target/coverage/lcov.info` into a coverage tool.

On Debian, build a package with `just package-deb VERSION /path/to/mysecureshell.deb`.
The package retains the historical command paths and installs the runtime
directories through tmpfiles. Installation and upgrade can use a maintenance
window because the historical package can stop existing sessions. Use an external
OpenSSH subsystem such as `Subsystem sftp /usr/bin/mysecureshell -c sftp-server`.

### Docker image

Build from the checkout with `docker build -t mysecureshell-rust .`. The image
starts OpenSSH on port 22 and uses public keys for login. Mount an authorized
keys file at `/etc/mysecureshell/authorized_keys/mssuser` for the supplied
`mssuser` account. Host keys are generated on first startup. Mount the host key
files individually when the deployment needs to retain its SSH host identity.

### Optional YAML configuration

The default configuration continues to come from `/etc/ssh/sftp_config`, with
`/etc/sshd/sftp_config` as its historical alternate path. Both formats preserve
the order of rules. See [the YAML example](sftp_config.example.yaml).

```sh
mysecureshell --convert-config /etc/ssh/sftp_config /etc/mysecureshell/sftp.yaml
mysecureshell --config /etc/mysecureshell/sftp.yaml --configtest
```

The converter creates a new file and keeps the original configuration active.
It expands includes in place in the ordered YAML document and keeps session
variables for evaluation at connection time. If conversion fails, it reports
the problem without publishing the destination.

Activate the prepared YAML by putting its absolute path on a single line in
`/etc/mysecureshell/config-path`. Manage the selector, the YAML, and any included
configuration through root-owned files and directories. Both the selector and
the converted YAML can use mode `0644` so unprivileged sessions can read them.
New sessions and the administrative tools use the selected configuration. A
selected invalid YAML causes the session to fail.

### Compatibility details

- At a virtual root, `..` reports the virtual root's metadata. Directory size
  comparisons in the integration suite account for filesystem differences.
- The Rust executable refuses setuid and setgid execution. Privileged account
  and service changes use the local administrative commands with system
  permissions. Remote commands also obey those operating-system permissions.
- Global rates are shared among registered sessions and recalculated periodically.
