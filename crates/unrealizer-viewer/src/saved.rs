// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! A file the user just saved. Its Output Log line opens the folder on
//! double-click and says what to do with the file next.

use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq)]
pub struct Saved {
    pub text: String,
    /// The file or folder that was written.
    pub path: PathBuf,
    /// One line on what to do with it next, shown under the log line.
    pub next: Option<&'static str>,
}

impl Saved {
    pub fn new(text: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        Saved {
            text: text.into(),
            path: path.into(),
            next: None,
        }
    }

    pub fn next(mut self, next: &'static str) -> Self {
        self.next = Some(next);
        self
    }

    /// The folder to open: the path itself when it is a folder, else its parent.
    pub fn folder(&self) -> PathBuf {
        if self.path.is_dir() {
            self.path.clone()
        } else {
            self.path
                .parent()
                .map(PathBuf::from)
                .unwrap_or_else(|| self.path.clone())
        }
    }
}

pub const NEXT_GLTF: &str = "Next: open the .gltf in Blender (File > Import > glTF 2.0), or drag it into Unreal Engine 5's Content Browser.";
pub const NEXT_TEXTURE: &str =
    "Next: edit it in any image editor, or use it as a texture in Blender or Unreal Engine 5.";
pub const NEXT_SOUND: &str =
    "Next: play it in any media player, or import it into Audacity or Unreal Engine 5.";
pub const NEXT_MAP: &str = "Next: follow the \"To play it\" steps under Build & export.";
pub const NEXT_MAP_PROJECT: &str =
    "Next: press 🗺 Export under Build & export when the map is ready to play.";
pub const NEXT_RECIPE: &str = "Next: share this file. It holds no game content; others load it with Presets & Recipes > 📂 Load.";
pub const NEXT_PRINT: &str =
    "Next: open it in your slicer (PrusaSlicer, Cura, Bambu Studio...) to print it.";
pub const NEXT_INSTALL_UT2004: &str = "Next: press 🔨 Compile (ucc make), then start the game.";
pub const NEXT_INSTALL_UE5: &str =
    "Next: open the project in Unreal Engine 5; the editor imports the new files.";
pub const NEXT_COMPILED: &str = "Next: start the game to try it.";
pub const NEXT_MOVIE: &str = "Next: upload the video, or open it in a video editor to add music.";
pub const NEXT_MOVIE_FILE: &str = "Next: render it with `unrealizer movie render <file> -o movie.mp4`, or Export in the Movie tab.";
pub const NEXT_RENDER: &str = "Next: share the picture. The .json beside it recreates the shot with Photo Mode or `unrealizer render`.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_is_the_parent_of_a_file() {
        let s = Saved::new("Saved", "/no/such/dir/MercFemaleA.png").next(NEXT_GLTF);
        assert_eq!(s.folder(), PathBuf::from("/no/such/dir"));
        assert_eq!(s.next, Some(NEXT_GLTF));
        let dir = std::env::temp_dir();
        assert_eq!(Saved::new("Exported", &dir).folder(), dir);
    }
}
