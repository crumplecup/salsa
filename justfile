test:
    cargo test --workspace --all-targets --no-fail-fast

# Match CI's persistence-enabled test configuration.
test-persistence:
    cargo nextest run --workspace --tests --examples --features persistence,compact_str,triomphe,ordermap --no-fail-fast

# Run the imported persistence tests without accumulators, including bulk certification.
test-persistence-core:
    cargo nextest run --lib --test 'salsa_*' --no-default-features --features macros,inventory,persistence,rayon,salsa_unstable --no-fail-fast

test-manual-registration:
    cargo nextest run --workspace --tests --no-fail-fast --no-default-features --features macros

test-docs:
    cargo test --workspace --doc

test-fork: test-persistence test-persistence-core test-manual-registration test-docs

miri:
    cargo +nightly miri test --no-fail-fast

shuttle:
    cargo nextest run --features shuttle --test parallel

all: test miri
