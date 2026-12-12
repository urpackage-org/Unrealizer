// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Short mutation fuzz of the package and container readers, on stable Rust.
//!
//! Seeds: one minimal package per engine generation, plus every file under
//! `test-assets/` smaller than 4 MB when that folder is present. Each round
//! mutates a seed (bit flips, boundary integers, truncation, splices) and
//! feeds it through `test_support::fuzz`. A panic saves the input to
//! `target/fuzz-crashes/` and fails the test.
//!
//! `UNREALIZER_FUZZ_SECS` sets the time budget (default 3 s) and
//! `UNREALIZER_FUZZ_SEED` the starting seed. Deep runs use the cargo-fuzz
//! targets in `fuzz/` (nightly), which call the same entry points.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use unrealizer_core::package::fixtures::{
    minimal_compact_package, minimal_ue3_package, minimal_ue4_5_package,
};
use unrealizer_core::test_support::{fuzz, test_assets_dir};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
}

fn seeds() -> Vec<(String, Vec<u8>)> {
    let mut out = vec![
        (
            "ue1-tex".into(),
            minimal_compact_package(68, false, "Texture", "T"),
        ),
        (
            "ue1-mesh".into(),
            minimal_compact_package(61, false, "LodMesh", "L"),
        ),
        (
            "ue2-mesh".into(),
            minimal_compact_package(128, false, "SkeletalMesh", "K"),
        ),
        (
            "ue2-static".into(),
            minimal_compact_package(126, false, "StaticMesh", "S"),
        ),
        (
            "ue3-min".into(),
            minimal_ue3_package(500, "SkeletalMesh", "M"),
        ),
        ("ue3-tex".into(), minimal_ue3_package(868, "Texture2D", "T")),
        (
            "ue4-min".into(),
            minimal_ue4_5_package(-7, 522, 0, "StaticMesh", "S"),
        ),
        (
            "ue5-min".into(),
            minimal_ue4_5_package(-8, 522, 1012, "SkeletalMesh", "K"),
        ),
    ];
    if let Some(root) = test_assets_dir(env!("CARGO_MANIFEST_DIR")) {
        let mut files = Vec::new();
        walk(&root, &mut files);
        files.sort();
        for path in files {
            let Ok(meta) = path.metadata() else { continue };
            if meta.len() == 0 || meta.len() > 4 << 20 {
                continue;
            }
            if let Ok(bytes) = std::fs::read(&path) {
                out.push((path.display().to_string(), bytes));
            }
        }
    }
    out
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // Don't follow symlinked folders: a local test-assets/archive link can
        // point at a whole game archive and load gigabytes of seeds.
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_symlink() && path.is_dir() {
            continue;
        }
        if kind.is_dir() {
            walk(&path, out);
        } else {
            out.push(path);
        }
    }
}

const INTERESTING: [u32; 10] = [
    0,
    1,
    0x7f,
    0x80,
    0xff,
    0xffff,
    0x7fff_ffff,
    0x8000_0000,
    0xffff_ffff,
    0x1000_0000,
];

fn mutate(rng: &mut Rng, seed: &[u8], other: &[u8]) -> Vec<u8> {
    let mut data = seed.to_vec();
    let rounds = 1 + rng.below(8);
    for _ in 0..rounds {
        if data.is_empty() {
            data.push(rng.next() as u8);
            continue;
        }
        let at = rng.below(data.len());
        match rng.below(6) {
            0 => data[at] ^= 1 << rng.below(8),
            1 => data[at] = rng.next() as u8,
            2 => {
                let v = INTERESTING[rng.below(INTERESTING.len())].to_le_bytes();
                let end = (at + 4).min(data.len());
                data[at..end].copy_from_slice(&v[..end - at]);
            }
            3 => data.truncate(at),
            4 => {
                // Splice a slice of another seed in.
                if !other.is_empty() {
                    let from = rng.below(other.len());
                    let len = rng.below((other.len() - from).min(256)) + 1;
                    let end = (at + len).min(data.len());
                    data.splice(at..end, other[from..from + len].iter().copied());
                }
            }
            _ => {
                // Repeat a chunk: grows counts past the data behind them.
                let len = rng.below((data.len() - at).min(64)) + 1;
                let chunk = data[at..at + len].to_vec();
                data.splice(at..at, chunk);
            }
        }
    }
    data
}

#[test]
fn mutated_packages_and_containers_never_panic() {
    let secs: f64 = std::env::var("UNREALIZER_FUZZ_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3.0);
    let start_seed: u64 = std::env::var("UNREALIZER_FUZZ_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0x5EED_1234_ABCD_0001);
    let seeds = seeds();
    let mut rng = Rng(start_seed | 1);
    let budget = Duration::from_secs_f64(secs);
    let start = Instant::now();
    let mut rounds = 0u64;

    // Every seed unmutated first, then mutations until the budget runs out.
    for (_, bytes) in &seeds {
        check(bytes, "unmutated seed");
    }
    while start.elapsed() < budget {
        let (name, seed) = &seeds[rng.below(seeds.len())];
        let other = &seeds[rng.below(seeds.len())].1;
        let input = mutate(&mut rng, seed, other);
        check(&input, name);
        rounds += 1;
    }
    eprintln!(
        "fuzz smoke: {rounds} inputs from {} seeds in {:.1}s",
        seeds.len(),
        start.elapsed().as_secs_f64()
    );
}

fn check(input: &[u8], seed_name: &str) {
    let result = std::panic::catch_unwind(|| {
        fuzz::package(input);
        fuzz::containers(input);
    });
    if result.is_err() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/fuzz-crashes");
        let _ = std::fs::create_dir_all(&dir);
        let hash = input.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
            (h ^ *b as u64).wrapping_mul(0x100_0000_01b3)
        });
        let path = dir.join(format!("crash-{hash:016x}.bin"));
        let _ = std::fs::write(&path, input);
        panic!(
            "a reader panicked on a mutation of {seed_name}; input saved to {}",
            path.display()
        );
    }
}
