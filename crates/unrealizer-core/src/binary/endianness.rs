// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
/// Byte order used when reading or writing multi-byte primitives.
///
/// UE1-3 packages default to little-endian; UE3 cooked console builds
/// (Xbox 360, PS3) may be big-endian. UE4/5 are always little-endian.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Endianness {
    #[default]
    Little,
    Big,
}
