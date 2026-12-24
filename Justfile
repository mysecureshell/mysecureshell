set positional-arguments

default: check

fmt:
    cargo fmt --all -- --check

lint:
    cargo clippy --locked --workspace --all-targets --all-features -- -D warnings

build:
    RUSTFLAGS="-D warnings" cargo build --locked --workspace --all-targets --all-features

test:
    RUSTFLAGS="-D warnings" cargo test --locked --workspace --all-features

check: fmt lint build test

integration: integration-suite runtime-smoke

integration-suite:
    docker build --file tests/linux/Dockerfile --tag mysecureshell-rust-test .
    docker run --rm --network none mysecureshell-rust-test

runtime-smoke:
    docker build --tag mysecureshell-rust:local .
    sh tests/linux/test-runtime-image.sh mysecureshell-rust:local

coverage:
    mkdir -p target/coverage
    docker build --file tests/linux/Dockerfile --target coverage --tag mysecureshell-rust-coverage .
    docker run --rm --network none --mount "type=bind,source=$PWD/target/coverage,target=/coverage" mysecureshell-rust-coverage

package-deb version output:
    cargo build --locked --release --bins
    sh packaging/rust/build-deb.sh target/release "$1" "$2"
