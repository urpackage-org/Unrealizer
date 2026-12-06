// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
#![no_main]
//! Any bytes as a package: header, tables, then every asset reader.
libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    unrealizer_core::test_support::fuzz::package(data);
});
