FROM rust:1.100.0-trixie AS toolchain
RUN apt-get update && apt-get install -y --no-install-recommends acl openssh-server libacl1-dev libgnutls28-dev valgrind && rm -rf /var/lib/apt/lists/*
RUN rustup component add clippy rustfmt

FROM toolchain AS integration
WORKDIR /source
COPY . /source
RUN cargo build --locked --all-targets && cargo test --locked --test legacy --no-run
RUN mkdir /legacy && tar --exclude=target --exclude=.git -cf - . | tar -xf - -C /legacy \
    && cd /legacy && ./configure --prefix=/usr && make
CMD ["sh", "tests/linux/run.sh"]
