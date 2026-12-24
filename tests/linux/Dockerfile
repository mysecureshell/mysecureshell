FROM rust:1.100.0-trixie AS toolchain
RUN apt-get update \
    && apt-get install -y --no-install-recommends acl libgnutls30t64 openssh-server valgrind \
    && install -d -o _apt /fixtures \
    && cd /fixtures \
    && apt-get download mysecureshell=2.00+dfsg-1 \
    && mv mysecureshell_*.deb mysecureshell.deb \
    && chown root:root /fixtures mysecureshell.deb \
    && rm -rf /var/lib/apt/lists/*
RUN rustup component add clippy rustfmt

FROM toolchain AS integration
WORKDIR /source
COPY . /source
ENV RUSTFLAGS="-D warnings"
RUN cargo fmt --all -- --check \
    && cargo clippy --locked --workspace --all-targets --all-features -- -D warnings \
    && cargo build --locked --workspace --all-targets --all-features \
    && cargo test --locked --workspace --all-features
CMD ["sh", "tests/linux/run.sh"]

FROM integration AS coverage
RUN rustup component add llvm-tools && cargo install --locked --version 0.8.7 cargo-llvm-cov
CMD ["sh", "tests/linux/coverage.sh"]

FROM integration AS test
