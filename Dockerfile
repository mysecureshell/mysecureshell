FROM rust:1.100.0-bookworm AS builder
WORKDIR /build
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY src/ src/
COPY packaging/rust/ packaging/rust/
COPY sftp_config sftp_config.example.yaml ./
RUN RUSTFLAGS="-D warnings" cargo build --locked --release --bins \
    && sh packaging/rust/install.sh target/release /image

FROM debian:bookworm-slim
LABEL org.opencontainers.image.title="MySecureShell" \
      org.opencontainers.image.description="Rust SFTP server and account policy for OpenSSH" \
      org.opencontainers.image.source="https://github.com/mysecureshell/mysecureshell"

RUN apt-get update \
    && apt-get install -y --no-install-recommends openssh-server \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /image/ /
COPY packaging/rust/sshd_config /etc/ssh/mysecureshell_sshd_config
COPY packaging/rust/container-start.sh /usr/local/sbin/mysecureshell-container-start

RUN chmod 0755 /usr/local/sbin/mysecureshell-container-start \
    && install -d -m 0755 /etc/mysecureshell/authorized_keys \
    && add-shell /usr/bin/mysecureshell \
    && useradd --create-home --shell /usr/bin/mysecureshell --password '*' mssuser \
    && rm -f /etc/ssh/ssh_host_*_key /etc/ssh/ssh_host_*_key.pub

EXPOSE 22
ENTRYPOINT ["/usr/local/sbin/mysecureshell-container-start"]
CMD ["/usr/sbin/sshd", "-D", "-e", "-f", "/etc/ssh/mysecureshell_sshd_config"]
