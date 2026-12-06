// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Endianness-aware binary I/O primitives shared by every package parser and
//! writer. See `reader.rs` / `writer.rs` for the cursor implementations.

mod endianness;
mod reader;
mod writer;

pub use endianness::Endianness;
pub use reader::BinaryReader;
pub use writer::BinaryWriter;
