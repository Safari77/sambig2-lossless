#!/bin/bash

set -ueo pipefail

cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo deny check
cargo +nightly udeps --all-targets
#cargo semver-checks check-release
cargo test --release --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features
cargo +nightly miri test --no-default-features --lib
cargo +nightly miri test --no-default-features --test lossless_integration
cargo bench --bench encoding_bench -- --warm-up-time 0.5 --measurement-time 1.0 --sample-size 30
cargo build --release
printf '\n################################\ncargo package --list\n'
cargo package --list
printf '\n################################\n'
#cargo publish --dry-run

# podman run --rm -v "$(pwd):/data:ro,Z" docker.io/verapdf/cli -f 1b --format xml -v ./test.pdf
