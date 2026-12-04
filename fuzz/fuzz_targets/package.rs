#![no_main]
//! Any bytes as a package: header, tables, then every asset reader.
libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    unrealizer_core::test_support::fuzz::package(data);
});
