// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Codecs: decode/encode engine-specific compressed formats to and from the
//! canonical IR forms. Texture codecs live in `texture/`; animation codecs
//! arrive in Stage 04.

pub mod audio;
pub mod texture;
