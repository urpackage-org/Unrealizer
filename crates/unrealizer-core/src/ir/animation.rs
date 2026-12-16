// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Canonical animation IR: raw per-bone tracks and named float curves.
//!
//! Animations are always decompressed to raw
//! keyframes in IR; re-compression happens only when writing a target package.
//! Tracks are **local** (parent-relative) transforms, matching Unreal's raw
//! animation storage and glTF's node animation channels.

/// Per-bone keyframe track.
#[derive(Debug, Clone, PartialEq)]
pub struct IrBoneTrack {
    /// Index into `IrSkeleton.bones`.
    pub bone: usize,
    /// Time (or frame) of each key.
    pub times: Vec<f32>,
    /// Rotation key per sample, quaternion `(x, y, z, w)`.
    pub rotations: Vec<[f32; 4]>,
    /// Translation key per sample.
    pub translations: Vec<[f32; 3]>,
    /// Local scale per sample. An empty channel keeps the bind scale.
    pub scales: Vec<[f32; 3]>,
}

/// Whether a unitless scale can be omitted as identity.
pub fn is_identity_scale(s: [f32; 3]) -> bool {
    s.iter().all(|&v| (v - 1.0).abs() <= 1e-5)
}

impl IrBoneTrack {
    pub fn new(bone: usize) -> Self {
        IrBoneTrack {
            bone,
            times: Vec::new(),
            rotations: Vec::new(),
            translations: Vec::new(),
            scales: Vec::new(),
        }
    }

    pub fn key_count(&self) -> usize {
        self.times.len()
    }
}

/// An animation notify/event marker.
#[derive(Debug, Clone, PartialEq)]
pub struct IrAnimNotify {
    /// Time of the notify, in seconds.
    pub time: f32,
    /// Called function / notify name.
    pub function: String,
}

/// Interpolation from this key to the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IrCurveInterp {
    Constant,
    #[default]
    Linear,
    Cubic,
}

/// Time in seconds, with cubic tangents in value units per second.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IrCurveKey {
    pub time: f32,
    pub value: f32,
    pub arrive_tangent: f32,
    pub leave_tangent: f32,
    pub interp: IrCurveInterp,
}

/// A morph or auxiliary float curve in ascending time order.
#[derive(Debug, Clone, PartialEq)]
pub struct IrFloatCurve {
    pub name: String,
    pub flags: i32,
    pub keys: Vec<IrCurveKey>,
}

/// A named animation sequence over a skeleton.
#[derive(Debug, Clone, PartialEq)]
pub struct IrAnimSequence {
    pub name: String,
    /// Playback rate in frames per second (UE convention).
    pub rate: f32,
    /// Number of frames in the sequence.
    pub num_frames: i32,
    /// One track per animated bone (tracks with zero keys are omitted).
    pub tracks: Vec<IrBoneTrack>,
    pub curves: Vec<IrFloatCurve>,
    /// Notifies/events (times are converted to seconds).
    pub notifies: Vec<IrAnimNotify>,
}

impl IrAnimSequence {
    pub fn new(name: impl Into<String>) -> Self {
        IrAnimSequence {
            name: name.into(),
            rate: 30.0,
            num_frames: 0,
            tracks: Vec::new(),
            curves: Vec::new(),
            notifies: Vec::new(),
        }
    }
}
