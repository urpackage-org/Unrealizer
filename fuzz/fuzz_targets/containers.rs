#![no_main]
//! Any bytes as a UMOD, Golem, linear-load stream, PVR, ADX/AICA/WAV or .uz2.
libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    unrealizer_core::test_support::fuzz::containers(data);
});
