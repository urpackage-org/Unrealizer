#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    unrealizer_core::test_support::fuzz::package(data);
    unrealizer_core::test_support::fuzz::containers(data);
});
