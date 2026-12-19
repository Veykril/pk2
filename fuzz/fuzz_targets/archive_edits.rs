#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: &[u8]| pk2_fuzz::exercise(input));
