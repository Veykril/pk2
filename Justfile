# Cross-platform CI tasks
ci:
    just test
    cargo nextest run --manifest-path fuzz/Cargo.toml --no-default-features --lib
    just nostd
    just clippy
    cargo fmt --check --all

# Run tests using cargo-nextest
test *args:
    cargo nextest run --workspace {{args}}

# Check no_std compatibility
nostd:
    cargo check --no-default-features -p pk2

# Run clippy lints
clippy:
    cargo clippy --workspace --all-targets --all-features -- -D warnings

# Feature matrix testing
features:
    @echo "Testing no default features..."
    cargo check --no-default-features -p pk2
    @echo "Testing std feature only..."
    cargo check --no-default-features --features std -p pk2
    @echo "Testing euc-kr feature only..."
    cargo check --no-default-features --features euc-kr -p pk2
    @echo "Testing all features..."
    cargo check --all-features --workspace
    @echo "All feature combinations passed!"

# Run tests with all features
test-all-features:
    cargo nextest run --workspace --all-features

# Verify one archive or a local directory of archives without modifying them
corpus $PK2_CORPUS:
    cargo nextest run -p pk2-ops --test compatibility --run-ignored only

# Exercise longer, independently seeded property runs in optimized builds
extended $PROPTEST_CASES="256" $PROPTEST_RNG_SEED="424242":
    cargo nextest run --release --workspace --all-features -E 'binary(/^(model|format|transactions|archive_creation)$/)'

# Publishable LCOV plus a local summary
coverage:
    cargo llvm-cov nextest --workspace --all-features --ignore-filename-regex 'registry|pk2-test-support' --lcov --output-path target/lcov.info --status-level fail
    cargo llvm-cov report -p '*' --ignore-filename-regex 'registry|pk2-test-support'

# Challenge the count, skip and byte-budget decisions in the shared record sink
mutations:
    cargo mutants -p pk2-ops -f crates/pk2-ops/src/output.rs -F 'in Output::(full|emit_record)$' --test-tool nextest --cargo-test-arg=--lib --output target

# Differentially exercise file edits and reopening against an in-memory byte model
[unix]
fuzz seconds="60":
    cargo +nightly fuzz run --target "$(rustc +nightly --print host-tuple)" archive_edits -- -max_total_time={{seconds}} -max_len=512

# Run the same harness without sanitizer coverage on Windows MSVC
[windows]
fuzz seconds="60":
    CXX=clang-cl cargo rustc --manifest-path fuzz/Cargo.toml --bin archive_edits -- -C link-arg=/INCLUDE:main
    fuzz/target/debug/archive_edits.exe -max_total_time={{seconds}} -max_len=512 -artifact_prefix=target/

# Build documentation
docs:
    cargo doc --workspace --no-deps --document-private-items

# Clean build artifacts
clean:
    cargo clean
