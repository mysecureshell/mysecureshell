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

integration:
    docker build --file tests/linux/Dockerfile --tag mysecureshell-rust-test .
    docker run --rm --network none mysecureshell-rust-test

package-deb version output:
    cargo build --locked --release --bins
    sh packaging/rust/build-deb.sh target/release "$1" "$2"
