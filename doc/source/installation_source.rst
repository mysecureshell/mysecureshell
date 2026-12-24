.. _installation_source:

Installation from source
========================

Build MySecureShell on Linux with the Rust toolchain pinned in
``rust-toolchain.toml``. Deployment requires OpenSSH and a kernel with
``openat2`` and PID file descriptor support.

Build a Debian package from the repository root::

    cargo build --locked --release --bins
    version=$(target/release/mysecureshell --version | awk '{print $NF}')
    sh packaging/rust/build-deb.sh target/release "$version" target/mysecureshell.deb
    sudo apt install ./target/mysecureshell.deb

Configure OpenSSH to start the external subsystem using this line in
``sshd_config``::

    Subsystem sftp /usr/bin/mysecureshell -c sftp-server

Validate the MySecureShell policy with ``mysecureshell --configtest`` and check
the installation with ``sftp-verif``. The package preserves
``/etc/ssh/sftp_config`` as a Debian conffile.
