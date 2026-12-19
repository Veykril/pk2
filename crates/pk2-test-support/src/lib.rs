use proptest::collection::vec;
use proptest::strategy::{Just, Strategy};
use proptest::test_runner::{Config, RngSeed};
use proptest::{prop_oneof, sample};

/// Runs a reproducible short suite unless the caller requests a different seed or budget.
pub fn config() -> Config {
    let mut config = Config::default();
    if std::env::var_os("PROPTEST_CASES").is_none() {
        config.cases = 32;
    }
    if std::env::var_os("PROPTEST_RNG_SEED").is_none() {
        config.rng_seed = RngSeed::Fixed(0x504b_3201);
    }
    config
}

/// Generates a single representable archive component, including the 88-byte limit.
pub fn name() -> impl Strategy<Value = String> {
    prop_oneof![4 => "[A-Za-z0-9_-]{1,12}", 1 => "[a-z]{87,88}", 1 => Just("0".to_owned())]
}

/// Generates small arbitrary files and patterned data straddling block and page boundaries.
pub fn payload() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        5 => vec(0..=u8::MAX, 0..65),
        1 => Just(Vec::new()),
        1 => (sample::select(vec![1279, 1280, 1281, 2559, 2560, 2561, 4095, 4096, 4097]), 0..=u8::MAX)
            .prop_map(|(len, seed)| (0..len).map(|i| seed.wrapping_add(i as u8)).collect()),
    ]
}
