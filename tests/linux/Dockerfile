FROM rust:1.100.0-trixie AS toolchain
RUN apt-get update && apt-get install -y --no-install-recommends acl openssh-server libacl1-dev libgnutls28-dev valgrind && rm -rf /var/lib/apt/lists/*
RUN rustup component add clippy rustfmt

FROM toolchain AS integration
WORKDIR /source
COPY . /source
ENV RUSTFLAGS="-D warnings"
RUN cargo fmt --all -- --check \
    && cargo clippy --locked --workspace --all-targets --all-features -- -D warnings \
    && cargo build --locked --workspace --all-targets --all-features \
    && cargo test --locked --workspace --all-features
RUN mkdir /legacy && tar --exclude=target --exclude=.git -cf - . | tar -xf - -C /legacy \
    && cd /legacy && ./configure --prefix=/usr && make
CMD ["sh", "tests/linux/run.sh"]

FROM integration AS coverage
RUN rustup component add llvm-tools && cargo install --locked --version 0.8.7 cargo-llvm-cov
CMD ["sh", "tests/linux/coverage.sh"]

FROM integration AS test
