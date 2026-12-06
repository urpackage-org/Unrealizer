// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
#![no_main]
//! Any bytes as a UMOD, Golem, linear-load stream, PVR, ADX/AICA/WAV or .uz2.
libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    unrealizer_core::test_support::fuzz::containers(data);
});
