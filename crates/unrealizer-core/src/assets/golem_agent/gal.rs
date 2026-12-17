// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Index playback directives without trying to execute GAL's state machine.

use serde::Serialize;

/// A source action in declaration order. Multiple declarations may share a name.
#[derive(Debug, Serialize)]
pub struct GalAction<'a> {
    pub name: &'a str,
    pub line: usize,
    pub directives: Vec<GalDirective<'a>>,
}

/// A playback directive with its original arguments and one-based source line.
/// Conditional alternatives are retained in source order, not combined.
#[derive(Debug, Serialize)]
pub struct GalDirective<'a> {
    pub line: usize,
    pub command: &'a str,
    pub arguments: &'a str,
}

/// Index the channel, clip, timing and notification statements in GAL actions.
/// Expressions such as `str("Dodge", Direction, "_Fr01_", WeaponType)` need
/// runtime state, so arguments remain source text. See the original lines for
/// the enclosing conditions, random weights and channel scopes.
pub fn gal_actions(source: &str) -> Vec<GalAction<'_>> {
    let mut actions = Vec::new();
    let mut depth = 0usize;
    let mut declaration = None;
    let mut current: Option<GalAction<'_>> = None;
    let mut pending = None;
    let mut end = 0;
    for (start, token, line) in tokens(source) {
        if depth == 0 {
            if token == "action" {
                declaration = Some(line);
            } else if let Some(line) = declaration.take() {
                current = Some(GalAction {
                    name: token,
                    line,
                    directives: Vec::new(),
                });
            }
        }
        if let Some(action) = &mut current {
            let command = matches!(
                token,
                "set"
                    | "force"
                    | "resetchannel"
                    | "call"
                    | "script"
                    | "rate"
                    | "blend"
                    | "blendin"
                    | "blendout"
                    | "waitblendout"
                    | "chance"
                    | "keepset"
                    | "keepchance"
                    | "looping"
                    | "syncchannel"
                    | "notify"
            );
            if command || matches!(token, ";" | "{" | "}") {
                if let Some((command, line, args)) = pending.take() {
                    action.directives.push(GalDirective {
                        line,
                        command,
                        arguments: source[args..end].trim(),
                    });
                }
                if command {
                    pending = Some((token, line, start + token.len()));
                }
            }
        }
        end = start + token.len();
        match token {
            "{" => depth += 1,
            "}" => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    if let Some(action) = current.take() {
                        actions.push(action);
                    }
                }
            }
            _ => {}
        }
    }
    actions
}

// Scan once, skipping comments and keeping quoted text opaque. Only ASCII
// delimiters split a token, so source offsets remain UTF-8 boundaries.
fn tokens(source: &str) -> impl Iterator<Item = (usize, &str, usize)> {
    let bytes = source.as_bytes();
    let mut pos = 0;
    let mut line = 1;
    std::iter::from_fn(move || {
        while pos < bytes.len() {
            let start = pos;
            let start_line = line;
            let mut skip = false;
            match &bytes[pos..] {
                [b'/', b'/', ..] => {
                    pos += source[pos..].find('\n').unwrap_or(bytes.len() - pos);
                    skip = true;
                }
                [b'/', b'*', ..] => {
                    pos += 2;
                    pos += source[pos..]
                        .find("*/")
                        .map_or(bytes.len() - pos, |n| n + 2);
                    skip = true;
                }
                [b'"', ..] => {
                    pos += 1;
                    while pos < bytes.len() {
                        let c = bytes[pos];
                        pos += 1;
                        if c == b'"' {
                            break;
                        }
                        if c == b'\\' && pos < bytes.len() {
                            pos += 1;
                        }
                    }
                }
                [c, ..] if c.is_ascii_whitespace() => {
                    pos += 1;
                    skip = true;
                }
                [c, ..] if c.is_ascii_alphanumeric() || *c == b'_' => {
                    while pos < bytes.len()
                        && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_')
                    {
                        pos += 1;
                    }
                }
                _ => pos += source[pos..].chars().next()?.len_utf8(),
            }
            line += bytes[start..pos].iter().filter(|&&b| b == b'\n').count();
            if !skip {
                return Some((start, &source[start..pos], start_line));
            }
        }
        None
    })
}
