// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Links to Unreal Archive (unrealarchive.org) for packages that a file
//! needs but that aren't on this machine. The archive keeps a page per
//! package name listing the maps, mods and skins that ship it.

use super::Game;

const SITE: &str = "https://unrealarchive.org";

/// The archive's folder for a game, where it indexes that game's packages.
fn game_slug(game: Game) -> Option<&'static str> {
    match game {
        Game::Ut99 => Some("unreal-tournament"),
        Game::Ut2004 => Some("unreal-tournament-2004"),
        Game::Ut3 => Some("unreal-tournament-3"),
        _ => None,
    }
}

/// The archive's package page slug, as its `Util.authorSlug` makes it:
/// lower case, spaces become `-`, other symbols `_`, repeats collapse.
fn package_slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().chars() {
        let c = if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
            c.to_ascii_lowercase()
        } else if c.is_whitespace() {
            '-'
        } else {
            '_'
        };
        if (c == '_' || c == '-') && out.ends_with(c) {
            continue;
        }
        out.push(c);
    }
    out.trim_matches(['_', '-']).to_string()
}

fn encode(q: &str) -> String {
    let mut out = String::new();
    for b in q.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Where to look for package `name` (no extension, e.g. `UT2004PlayerSkins`).
/// For UT99, UT2004 and UT3 this is the archive's page for that package;
/// for other games, or when the game is unknown, a site search.
pub fn package_url(game: Option<Game>, name: &str) -> String {
    let slug = package_slug(name);
    match game.and_then(game_slug) {
        Some(g) if !slug.is_empty() => format!("{SITE}/{g}/packages/{slug}/index.html"),
        _ => search_url(name),
    }
}

/// A search on the archive.
pub fn search_url(query: &str) -> String {
    format!("{SITE}/search/index.html?q={}", encode(query.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_pages_follow_the_archive_layout() {
        assert_eq!(
            package_url(Some(Game::Ut2004), "UT2004PlayerSkins"),
            "https://unrealarchive.org/unreal-tournament-2004/packages/ut2004playerskins/index.html"
        );
        assert_eq!(
            package_url(Some(Game::Ut99), "Soldier Skins"),
            "https://unrealarchive.org/unreal-tournament/packages/soldier-skins/index.html"
        );
    }

    #[test]
    fn unknown_games_get_a_search() {
        assert_eq!(
            package_url(None, "T_NK Tech"),
            "https://unrealarchive.org/search/index.html?q=T_NK%20Tech"
        );
        assert_eq!(
            package_url(Some(Game::Uc2), "Foo"),
            "https://unrealarchive.org/search/index.html?q=Foo"
        );
    }
}
