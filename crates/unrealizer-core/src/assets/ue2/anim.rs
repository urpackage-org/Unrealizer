// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UE2 `UMeshAnimation` deserialization (UEViewer `UnAnim2.cpp` /
//! `UnMesh2.h`): raw per-bone keyframe tracks (`AnalogTrack`), grouped by
//! `MotionChunk` and sliced into sequences by `FMeshAnimSeq`.
//!
//! Unlike UE1, UE2 needs no axis flip (its keys are stored already flipped),
//! stores a leading `Version` field, serializes `FMeshAnimSeq` with an `f28`
//! prefix (version >= 115), a `Groups` array, and a per-notify object
//! reference (version >= 112).

use std::collections::{HashMap, HashSet};

use crate::assets::common::{
    export_class_name, export_reader, read_property_list_ue12, skip_state_frame, FQuat, PkgReader,
};
use crate::error::{ParseError, Result};
use crate::ir::fidelity::{FidelityReport, FidelitySeverity};
use crate::ir::{IrAnimNotify, IrAnimSequence, IrBoneTrack, IrSkeleton};
use crate::package::primitives::FVector;
use crate::package::{ExportEntry, ObjectRef, Package};

use super::{ensure_count, read_fname_text, read_object_ref, skip_property_list};

struct RawNamedBone {
    name: String,
    _flags: u32,
    _parent: i32,
}

struct RawAnalogTrack {
    _flags: u32,
    key_quat: Vec<FQuat>,
    key_pos: Vec<FVector>,
    key_time: Vec<f32>,
}

struct RawMotionChunk {
    track_time: f32,
    _start_bone: i32,
    _flags: u32,
    _bone_indices: Vec<i32>,
    anim_tracks: Vec<RawAnalogTrack>,
    _root_track: RawAnalogTrack,
}

struct RawAnimSeq {
    name: String,
    _start_frame: i32,
    num_frames: i32,
    rate: f32,
    notifies: Vec<(f32, String)>,
}

/// Parse a UE2 `UMeshAnimation` export into animation IR, mapped onto the given
/// skeleton by bone name.
pub(crate) fn parse_animations(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
    skeleton: &IrSkeleton,
) -> Result<Vec<IrAnimSequence>> {
    parse_animations_inner(pkg, export, data, skeleton, None)
}

pub(crate) fn parse_animations_reporting(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
    skeleton: &IrSkeleton,
    report: &mut FidelityReport,
) -> Result<Vec<IrAnimSequence>> {
    parse_animations_inner(pkg, export, data, skeleton, Some(report))
}

fn parse_animations_inner(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
    skeleton: &IrSkeleton,
    mut report: Option<&mut FidelityReport>,
) -> Result<Vec<IrAnimSequence>> {
    let mut r = export_reader(pkg, export, data)?;
    skip_property_list(&mut r, pkg)?;

    // UE2+ adds a leading Version field (absent from UE1).
    let _version = r.read_i32()?;
    let ref_bones = read_ref_bones(&mut r, pkg)?;
    let moves = if pkg.header.uses_int32_indices() && r.version >= 147 {
        read_uc2_moves(&mut r, &export.object_name)?
    } else {
        read_moves(&mut r)?
    };
    let anim_seqs = read_anim_seqs(&mut r, pkg, data)?;
    let bones_by_name = index_bones_by_name(skeleton, &ref_bones);

    let mut sequences = Vec::with_capacity(anim_seqs.len());
    let mut first_ambiguous = None;
    for (i, seq) in anim_seqs.iter().enumerate() {
        let Some(motion) = moves.get(i) else {
            continue;
        };
        match build_sequence(seq, motion, &ref_bones, skeleton, &bones_by_name) {
            Ok(clip) => sequences.push(clip),
            Err(AmbiguousBoneMapping(bone)) => {
                let message = format!("ambiguous UE2 bone mapping for `{bone}` in `{}`", seq.name);
                let Some(report) = report.as_deref_mut() else {
                    return Err(ParseError::InvalidData { offset: 0, message });
                };
                report.loss(
                    FidelitySeverity::Lossy,
                    "animation",
                    format!(
                        "Skipped {} sequence {}: {message}",
                        export.object_name,
                        i + 1
                    ),
                );
                first_ambiguous.get_or_insert(ParseError::InvalidData { offset: 0, message });
            }
        }
    }
    if sequences.is_empty() {
        if let Some(err) = first_ambiguous {
            return Err(err);
        }
    }
    Ok(sequences)
}

fn read_ref_bones(r: &mut PkgReader<'_>, pkg: &Package) -> Result<Vec<RawNamedBone>> {
    let count = ensure_count(r.read_array_count()?, "ref bones")?;
    let mut out = Vec::with_capacity(crate::assets::common::safe_vec_capacity(
        count,
        r.remaining(),
        9,
    ));
    for _ in 0..count {
        out.push(RawNamedBone {
            name: read_fname_text(r, pkg)?,
            _flags: r.read_u32()?,
            _parent: r.read_i32()?,
        });
        // UC2 appends a vector (>= 130) and a byte (>= 132) the engine drops.
        if pkg.header.uses_int32_indices() {
            if r.version >= 130 {
                r.read_fvector()?;
            }
            if r.version >= 132 {
                r.read_u8()?;
            }
        }
    }
    Ok(out)
}

fn read_moves(r: &mut PkgReader<'_>) -> Result<Vec<RawMotionChunk>> {
    let count = ensure_count(r.read_array_count()?, "moves")?;
    let mut out = Vec::with_capacity(crate::assets::common::safe_vec_capacity(
        count,
        r.remaining(),
        28,
    ));
    for _ in 0..count {
        let _root_speed = r.read_fvector()?;
        let track_time = r.read_f32()?;
        let _start_bone = r.read_i32()?;
        let _flags = r.read_u32()?;
        let bone_count = ensure_count(r.read_array_count()?, "bone indices")?;
        let mut bone_indices = Vec::with_capacity(crate::assets::common::safe_vec_capacity(
            bone_count,
            r.remaining(),
            4,
        ));
        for _ in 0..bone_count {
            bone_indices.push(r.read_i32()?);
        }
        let track_count = ensure_count(r.read_array_count()?, "anim tracks")?;
        let mut anim_tracks = Vec::with_capacity(crate::assets::common::safe_vec_capacity(
            track_count,
            r.remaining(),
            8,
        ));
        for _ in 0..track_count {
            anim_tracks.push(read_analog_track(r)?);
        }
        let root_track = read_analog_track(r)?;
        // UE2.5 "flex" tracks replace the analog tracks when Flags >= 3.
        let anim_tracks = if _flags >= 3 {
            read_inline_flex_tracks(r)?
        } else {
            anim_tracks
        };
        out.push(RawMotionChunk {
            track_time,
            _start_bone,
            _flags,
            _bone_indices: bone_indices,
            anim_tracks,
            _root_track: root_track,
        });
    }
    Ok(out)
}

fn read_analog_track(r: &mut PkgReader<'_>) -> Result<RawAnalogTrack> {
    if r.pkg().header.uses_uc1_names() {
        return read_uc1_analog_track(r);
    }
    let _flags = r.read_u32()?;
    let quat_count = ensure_count(r.read_array_count()?, "key quat")?;
    let mut key_quat = Vec::with_capacity(quat_count);
    for _ in 0..quat_count {
        key_quat.push(r.read_fquat()?);
    }
    let pos_count = ensure_count(r.read_array_count()?, "key pos")?;
    let mut key_pos = Vec::with_capacity(pos_count);
    for _ in 0..pos_count {
        key_pos.push(r.read_fvector()?);
    }
    let time_count = ensure_count(r.read_array_count()?, "key time")?;
    let mut key_time = Vec::with_capacity(time_count);
    for _ in 0..time_count {
        key_time.push(r.read_f32()?);
    }
    Ok(RawAnalogTrack {
        _flags,
        key_quat,
        key_pos,
        key_time,
    })
}

// ---------------------------------------------------------------------------
// UE2.5 flex tracks and the UC2 (UE2X) split motion stream
// ---------------------------------------------------------------------------

/// `FQuatFixed48NoW`: three u16 components, `(v - 32767) / 32767`, W rebuilt.
fn quat48(x: u16, y: u16, z: u16) -> FQuat {
    let f = |v: u16| (v as f32 - 32767.0) / 32767.0;
    quat_no_w(f(x), f(y), f(z))
}

/// A quaternion stored without W (UEViewer `RESTORE_QUAT_W`).
fn quat_no_w(x: f32, y: f32, z: f32) -> FQuat {
    let w = (1.0 - x * x - y * y - z * z).max(0.0).sqrt();
    FQuat { x, y, z, w }
}

fn read_quat48(r: &mut PkgReader<'_>) -> Result<FQuat> {
    Ok(quat48(r.read_u16()?, r.read_u16()?, r.read_u16()?))
}

fn empty_track() -> RawAnalogTrack {
    RawAnalogTrack {
        _flags: 0,
        key_quat: Vec::new(),
        key_pos: Vec::new(),
        key_time: Vec::new(),
    }
}

/// UC2 from version 130 replaced type 4 (rotation-only) by type 3.
fn flex_track_type(r: &PkgReader<'_>, t: i32) -> i32 {
    if t == 4 && r.pkg().header.uses_int32_indices() && r.version >= 130 {
        3
    } else {
        t
    }
}

/// `TArray<FlexTrackBasePtr>` serialized inline (UE2.5, versions < 147).
fn read_inline_flex_tracks(r: &mut PkgReader<'_>) -> Result<Vec<RawAnalogTrack>> {
    let count = ensure_count(r.read_array_count()?, "flex tracks")?;
    let mut out = Vec::with_capacity(count.min(1024));
    for _ in 0..count {
        let raw_type = r.read_i32()?;
        let mut t = empty_track();
        match flex_track_type(r, raw_type) {
            0 | 5 | 6 | 7 => {}
            1 => {
                t.key_quat
                    .push(quat_no_w(r.read_f32()?, r.read_f32()?, r.read_f32()?));
                if r.pkg().header.uses_int32_indices() && r.version >= 130 {
                    let n = ensure_count(r.read_array_count()?, "key pos")?;
                    for _ in 0..n {
                        t.key_pos.push(r.read_fvector()?);
                    }
                } else {
                    t.key_pos.push(r.read_fvector()?);
                }
            }
            3 => {
                let n = ensure_count(r.read_array_count()?, "key quat")?;
                for _ in 0..n {
                    t.key_quat.push(read_quat48(r)?);
                }
                let n = ensure_count(r.read_array_count()?, "key pos")?;
                for _ in 0..n {
                    t.key_pos.push(r.read_fvector()?);
                }
                let n = ensure_count(r.read_array_count()?, "key time")?;
                for _ in 0..n {
                    t.key_time.push(r.read_i16()? as f32);
                }
            }
            4 => {
                let n = ensure_count(r.read_array_count()?, "key quat")?;
                for _ in 0..n {
                    t.key_quat.push(read_quat48(r)?);
                }
                let n = ensure_count(r.read_array_count()?, "key time")?;
                for _ in 0..n {
                    t.key_time.push(r.read_i16()? as f32);
                }
                t.key_pos.push(r.read_fvector()?);
            }
            other => {
                return Err(crate::error::ParseError::Unsupported(format!(
                    "unknown animation flex track type {other} at offset {}",
                    r.pos()
                )))
            }
        }
        out.push(t);
    }
    Ok(out)
}

fn read_uc2_count(r: &mut PkgReader<'_>, stride: u32, label: &str) -> Result<u32> {
    let offset = r.pos();
    let byte_len = r.read_u32()?;
    if !byte_len.is_multiple_of(stride) {
        return Err(crate::error::ParseError::InvalidData {
            offset,
            message: format!(
                "UC2 {label} byte count {byte_len} is not divisible by element size {stride}"
            ),
        });
    }
    Ok(byte_len / stride)
}

fn expect_uc2_bytes(r: &mut PkgReader<'_>, expected: u32, label: &str) -> Result<()> {
    let offset = r.pos();
    let byte_len = r.read_u32()?;
    if byte_len != expected {
        return Err(crate::error::ParseError::InvalidData {
            offset,
            message: format!(
                "UC2 {label} byte count {byte_len} does not match expected size {expected}"
            ),
        });
    }
    Ok(())
}

/// UC2 (version >= 147) moves: a byte buffer holding every key, then the
/// motion chunk headers, then per track the byte size of each key array
/// (UEViewer `UMeshAnimation::SerializeUE2XMoves`).
fn read_uc2_moves(r: &mut PkgReader<'_>, anim_name: &str) -> Result<Vec<RawMotionChunk>> {
    let data_size = ensure_count(r.read_i32()?, "animation buffer")?;
    let external = r.pkg().header.licensee_version == 1 && r.read_i32()? != 0;
    let buffer = if external {
        load_uc2_external_buffer(r.pkg().source_dir.as_deref(), anim_name, data_size)?
    } else {
        r.read_bytes(data_size)?.to_vec()
    };

    struct Header {
        track_time: f32,
        start_bone: i32,
        flags: u32,
        anim_tracks: usize,
        flex_types: Vec<i32>,
    }
    let count = ensure_count(r.read_array_count()?, "moves")?;
    let mut headers = Vec::with_capacity(count.min(1024));
    for _ in 0..count {
        let _root_speed = r.read_fvector()?;
        let track_time = r.read_f32()?;
        let start_bone = r.read_i32()?;
        let flags = r.read_u32()?;
        if r.version < 149 {
            let n = r.read_array_count()?;
            super::skip_fixed(r, n, 4)?;
        }
        let anim_tracks = ensure_count(r.read_array_count()?, "anim tracks")?;
        super::skip_fixed(r, anim_tracks as i32, 4)?; // AnalogTrack: Flags only
        let _root_flags = r.read_u32()?;
        let mut flex_types = Vec::new();
        if flags >= 3 {
            let n = ensure_count(r.read_array_count()?, "flex tracks")?;
            for _ in 0..n {
                let t = r.read_i32()?;
                flex_types.push(flex_track_type(r, t));
            }
        }
        headers.push(Header {
            track_time,
            start_bone,
            flags,
            anim_tracks,
            flex_types,
        });
    }

    let mut data = crate::binary::BinaryReader::with_endianness(&buffer, r.reader().endianness());
    let mut out = Vec::with_capacity(headers.len());
    for h in headers {
        // Each raw array: its byte size from the package, its items from the buffer.
        let mut tracks = Vec::with_capacity((h.anim_tracks + h.flex_types.len()).min(1024));
        for _ in 0..h.anim_tracks {
            let mut t = empty_track();
            for _ in 0..read_uc2_count(r, 16, "key quat")? {
                t.key_quat.push(FQuat {
                    x: data.read_f32()?,
                    y: data.read_f32()?,
                    z: data.read_f32()?,
                    w: data.read_f32()?,
                });
            }
            for _ in 0..read_uc2_count(r, 12, "key pos")? {
                t.key_pos.push(read_buf_vector(&mut data)?);
            }
            for _ in 0..read_uc2_count(r, 4, "key time")? {
                t.key_time.push(data.read_f32()?);
            }
            tracks.push(t);
        }
        // Root track: three empty array sizes (quat, pos, time).
        expect_uc2_bytes(r, 0, "root track key quat")?;
        expect_uc2_bytes(r, 0, "root track key pos")?;
        expect_uc2_bytes(r, 0, "root track key time")?;
        for ty in &h.flex_types {
            let mut t = empty_track();
            match ty {
                0 => {}
                1 => {
                    expect_uc2_bytes(r, 12, "flex type 1 quat")?;
                    t.key_quat.push(quat_no_w(
                        data.read_f32()?,
                        data.read_f32()?,
                        data.read_f32()?,
                    ));
                    for _ in 0..read_uc2_count(r, 12, "flex type 1 key pos")? {
                        t.key_pos.push(read_buf_vector(&mut data)?);
                    }
                }
                3 => {
                    for _ in 0..read_uc2_count(r, 6, "flex type 3 key quat")? {
                        t.key_quat.push(read_buf_quat48(&mut data)?);
                    }
                    for _ in 0..read_uc2_count(r, 12, "flex type 3 key pos")? {
                        t.key_pos.push(read_buf_vector(&mut data)?);
                    }
                    for _ in 0..read_uc2_count(r, 2, "flex type 3 key time")? {
                        t.key_time.push(data.read_i16()? as f32);
                    }
                }
                5 => {
                    for _ in 0..read_uc2_count(r, 6, "flex type 5 key quat")? {
                        t.key_quat.push(read_buf_quat48(&mut data)?);
                    }
                    for _ in 0..read_uc2_count(r, 2, "flex type 5 key time")? {
                        t.key_time.push(data.read_i16()? as f32);
                    }
                }
                6 => {
                    expect_uc2_bytes(r, 6, "flex type 6 quat")?;
                    t.key_quat.push(read_buf_quat48(&mut data)?);
                    expect_uc2_bytes(r, 12, "flex type 6 pos")?;
                    t.key_pos.push(read_buf_vector(&mut data)?);
                }
                7 => {
                    expect_uc2_bytes(r, 6, "flex type 7 quat")?;
                    t.key_quat.push(read_buf_quat48(&mut data)?);
                }
                other => {
                    return Err(crate::error::ParseError::Unsupported(format!(
                        "unknown UC2 animation track type {other} at offset {}",
                        r.pos()
                    )))
                }
            }
            tracks.push(t);
        }
        out.push(RawMotionChunk {
            track_time: h.track_time,
            _start_bone: h.start_bone,
            _flags: h.flags,
            _bone_indices: Vec::new(),
            anim_tracks: tracks,
            _root_track: empty_track(),
        });
    }
    Ok(out)
}

fn load_uc2_external_buffer(
    source_dir: Option<&std::path::Path>,
    anim_name: &str,
    data_size: usize,
) -> Result<Vec<u8>> {
    let Some(source_dir) = source_dir else {
        return Err(crate::error::ParseError::Uc2ExternalAnimation);
    };
    let resource_name = format!("{anim_name}_anim");
    let bytes = match super::xpr::find_anim_bundle(source_dir, anim_name) {
        Ok(bytes) => bytes,
        Err(crate::error::ParseError::MissingExport { .. }) => {
            return Err(crate::error::ParseError::Uc2ExternalAnimation);
        }
        Err(err) => {
            return Err(crate::error::ParseError::Uc2ExternalAnimationUnreadable(
                format!("{resource_name}: {err}"),
            ));
        }
    };
    let bundle = super::xpr::Bundle::parse(&bytes).map_err(|err| {
        crate::error::ParseError::Uc2ExternalAnimationUnreadable(format!("{resource_name}: {err}"))
    })?;
    let buf = bundle
        .array(&resource_name, 1)
        .map_err(|err| {
            crate::error::ParseError::Uc2ExternalAnimationUnreadable(format!(
                "{resource_name}: {err}"
            ))
        })?
        .ok_or_else(|| {
            crate::error::ParseError::Uc2ExternalAnimationUnreadable(format!(
                "XPR1 bundle is missing animation resource {resource_name}"
            ))
        })?;
    if buf.len() != data_size {
        return Err(crate::error::ParseError::Uc2ExternalAnimationUnreadable(
            format!(
                "{resource_name} size mismatch: expected {data_size}, got {}",
                buf.len()
            ),
        ));
    }
    Ok(buf.to_vec())
}

fn read_buf_vector(d: &mut crate::binary::BinaryReader<'_>) -> Result<FVector> {
    Ok(FVector {
        x: d.read_f32()?,
        y: d.read_f32()?,
        z: d.read_f32()?,
    })
}

fn read_buf_quat48(d: &mut crate::binary::BinaryReader<'_>) -> Result<FQuat> {
    Ok(quat48(d.read_u16()?, d.read_u16()?, d.read_u16()?))
}

/// Unreal Championship packs keys as shorts: quaternions scaled by 16383,
/// positions by 100 (UEViewer `AnalogTrack::SerializeUC1`).
fn read_uc1_analog_track(r: &mut PkgReader<'_>) -> Result<RawAnalogTrack> {
    let _flags = r.read_u32()?;
    let quat_count = ensure_count(r.read_array_count()?, "key quat")?;
    let mut key_quat = Vec::with_capacity(quat_count.min(4096));
    for _ in 0..quat_count {
        let s = 1.0 / 16383.0;
        key_quat.push(FQuat {
            x: r.read_i16()? as f32 * s,
            y: r.read_i16()? as f32 * s,
            z: r.read_i16()? as f32 * s,
            w: r.read_i16()? as f32 * s,
        });
    }
    let pos_count = ensure_count(r.read_array_count()?, "key pos")?;
    let mut key_pos = Vec::with_capacity(pos_count.min(4096));
    for _ in 0..pos_count {
        key_pos.push(FVector {
            x: r.read_i16()? as f32 / 100.0,
            y: r.read_i16()? as f32 / 100.0,
            z: r.read_i16()? as f32 / 100.0,
        });
    }
    let time_count = ensure_count(r.read_array_count()?, "key time")?;
    let mut key_time = Vec::with_capacity(time_count.min(4096));
    for _ in 0..time_count {
        key_time.push(r.read_f32()?);
    }
    Ok(RawAnalogTrack {
        _flags,
        key_quat,
        key_pos,
        key_time,
    })
}

fn read_anim_seqs(r: &mut PkgReader<'_>, pkg: &Package, data: &[u8]) -> Result<Vec<RawAnimSeq>> {
    let count = ensure_count(r.read_array_count()?, "anim seqs")?;
    let mut out = Vec::with_capacity(crate::assets::common::safe_vec_capacity(
        count,
        r.remaining(),
        16,
    ));
    for _ in 0..count {
        // UE2 reads f28 before the sequence name (version >= 115).
        let _f28 = if r.version >= 115 { r.read_f32()? } else { 0.0 };
        let name = read_fname_text(r, pkg)?;
        let _groups = read_fname_array(r, pkg)?;
        let start_frame = r.read_i32()?;
        let num_frames = r.read_i32()?;
        let notifies = read_notifies(r, pkg, data)?;
        let rate = r.read_f32()?;
        out.push(RawAnimSeq {
            name,
            _start_frame: start_frame,
            num_frames,
            rate,
            notifies,
        });
    }
    Ok(out)
}

fn read_fname_array(r: &mut PkgReader<'_>, pkg: &Package) -> Result<Vec<String>> {
    let count = ensure_count(r.read_array_count()?, "groups")?;
    let mut out = Vec::with_capacity(crate::assets::common::safe_vec_capacity(
        count,
        r.remaining(),
        1,
    ));
    for _ in 0..count {
        out.push(read_fname_text(r, pkg)?);
    }
    Ok(out)
}

fn read_notifies(r: &mut PkgReader<'_>, pkg: &Package, data: &[u8]) -> Result<Vec<(f32, String)>> {
    let count = ensure_count(r.read_array_count()?, "notifies")?;
    let mut out = Vec::with_capacity(crate::assets::common::safe_vec_capacity(
        count,
        r.remaining(),
        5,
    ));
    for _ in 0..count {
        let time = r.read_f32()?;
        // UC2 licensee 1 keeps only the notify object.
        let object_only = pkg.header.uses_int32_indices() && pkg.header.licensee_version == 1;
        let mut function = if object_only {
            String::new()
        } else {
            read_fname_text(r, pkg)?
        };
        if r.version >= 112 {
            let reference = read_object_ref(r)?;
            if function.is_empty() || function.eq_ignore_ascii_case("None") {
                if let Some(name) = script_notify_name(pkg, data, reference) {
                    function = name;
                }
            }
        }
        out.push((time, function));
    }
    Ok(out)
}

/// A missing or unreadable optional object must not drop the whole animation.
fn script_notify_name(pkg: &Package, data: &[u8], reference: i32) -> Option<String> {
    let ObjectRef::Export(index) = ObjectRef::from_raw(reference) else {
        return None;
    };
    let export = pkg.exports.get(index as usize)?;
    if !export_class_name(pkg, export).eq_ignore_ascii_case("AnimNotify_Script") {
        return None;
    }
    let mut r = export_reader(pkg, export, data).ok()?;
    skip_state_frame(&mut r, export).ok()?;
    let props = read_property_list_ue12(&mut r, pkg).ok()?;
    let name = props
        .iter()
        .find(|p| p.type_id == 6 && p.name.eq_ignore_ascii_case("NotifyName"))?;
    let [index, _] = PkgReader::new(&name.value, pkg).read_fname_index().ok()?;
    Some(pkg.names.get(index as usize)?.name.clone())
}

#[derive(Default)]
struct BoneCandidates {
    targets: Vec<usize>,
    source_count: usize,
}

fn index_bones_by_name(
    skeleton: &IrSkeleton,
    sources: &[RawNamedBone],
) -> HashMap<String, BoneCandidates> {
    let mut by_name = HashMap::<String, BoneCandidates>::new();
    for (index, bone) in skeleton.bones.iter().enumerate() {
        by_name
            .entry(bone.name.to_ascii_lowercase())
            .or_default()
            .targets
            .push(index);
    }
    for bone in sources {
        if let Some(entry) = by_name.get_mut(&bone.name.to_ascii_lowercase()) {
            entry.source_count += 1;
        }
    }
    by_name
}

#[derive(Debug)]
struct AmbiguousBoneMapping(String);

fn build_sequence(
    seq: &RawAnimSeq,
    motion: &RawMotionChunk,
    ref_bones: &[RawNamedBone],
    skeleton: &IrSkeleton,
    bones_by_name: &HashMap<String, BoneCandidates>,
) -> std::result::Result<IrAnimSequence, AmbiguousBoneMapping> {
    let mut out = IrAnimSequence::new(seq.name.clone());
    out.rate = seq.rate;
    out.num_frames = seq.num_frames;

    // Notifies are stored as 0..1 fractions; convert to seconds.
    let duration = seq.num_frames as f32 / seq.rate.max(0.001);
    for (time, function) in &seq.notifies {
        out.notifies.push(IrAnimNotify {
            time: time * duration,
            function: function.clone(),
        });
    }

    // KeyTime is in frames; scale by NumFrames/TrackTime then convert to
    // seconds (mirrors UEViewer ConvertAnims + ExportAnimations).
    let time_scale = if motion.track_time > 0.0 {
        seq.num_frames as f32 / motion.track_time
    } else {
        1.0
    };

    let has_keys = |track: &RawAnalogTrack| !track.key_quat.is_empty() || !track.key_pos.is_empty();
    let active = ref_bones
        .iter()
        .zip(&motion.anim_tracks)
        .enumerate()
        .filter(|(_, (_, track))| has_keys(track));
    let same_position = |i: usize, name: &str| {
        skeleton
            .bones
            .get(i)
            .is_some_and(|bone| bone.name.eq_ignore_ascii_case(name))
    };
    // Reserve positional matches first, including ones later in the track list.
    // Inactive duplicates can reserve a slot when the target has room for the whole group.
    let mut used: HashSet<usize> = ref_bones
        .iter()
        .enumerate()
        .filter_map(|(i, bone)| {
            if !same_position(i, &bone.name) {
                return None;
            }
            let reserve = motion.anim_tracks.get(i).is_some_and(has_keys)
                || bones_by_name
                    .get(&bone.name.to_ascii_lowercase())
                    .is_some_and(|group| {
                        group.source_count > 1 && group.targets.len() == group.source_count
                    });
            reserve.then_some(i)
        })
        .collect();
    for (j, (ref_bone, track)) in active {
        let name = &ref_bone.name;
        let Some(group) = bones_by_name.get(&name.to_ascii_lowercase()) else {
            continue;
        };
        let bone = if same_position(j, name) {
            j
        } else {
            if group.targets.len() > group.source_count {
                return Err(AmbiguousBoneMapping(name.clone()));
            }
            let mut available = group
                .targets
                .iter()
                .copied()
                .filter(|idx| !used.contains(idx));
            let Some(index) = available.next() else {
                return Err(AmbiguousBoneMapping(name.clone()));
            };
            if available.next().is_some() {
                return Err(AmbiguousBoneMapping(name.clone()));
            }
            used.insert(index);
            index
        };

        let key_count = track.key_time.len();
        let data_count = track.key_quat.len().max(track.key_pos.len());
        let count = if key_count > 0 {
            key_count
        } else {
            data_count.max(1)
        };
        let mut times = Vec::with_capacity(count);
        let mut rotations = Vec::with_capacity(count);
        let mut translations = Vec::with_capacity(count);

        for k in 0..count {
            let time_sec = if key_count > 0 {
                track.key_time[k] * time_scale / seq.rate.max(0.001)
            } else if count > 1 {
                // Uniformly sampled track with omitted KeyTime (common in UC2
                // flex tracks and UE2 uniform tracks): distribute keys across
                // the sequence duration.
                let span_frames = if seq.num_frames > 1 {
                    (seq.num_frames - 1) as f32
                } else {
                    (count - 1) as f32
                };
                let frame = k as f32 * span_frames / (count - 1) as f32;
                frame / seq.rate.max(0.001)
            } else {
                0.0
            };
            times.push(time_sec);
            if !track.key_quat.is_empty() {
                let q = track.key_quat[k.min(track.key_quat.len() - 1)];
                // UE2 stores child keys conjugated relative to Standard IR.
                rotations.push(if bone > 0 {
                    [-q.x, -q.y, -q.z, q.w]
                } else {
                    [q.x, q.y, q.z, q.w]
                });
            }
            if !track.key_pos.is_empty() {
                let p = track.key_pos[k.min(track.key_pos.len() - 1)];
                translations.push([p.x, p.y, p.z]);
            }
        }

        out.tracks.push(IrBoneTrack {
            bone,
            times,
            rotations,
            translations,
            scales: Vec::new(),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::IrBone;

    #[test]
    fn script_notify_resolves_export_and_keeps_inline_functions() {
        use crate::package::{build_minimal_ue1_package, EngineGeneration, NameTableEntry};
        let mut pkg = Package::parse(&build_minimal_ue1_package()).unwrap();
        pkg.header.generation = EngineGeneration::Ue2;
        pkg.header.version = 128;
        pkg.names = [
            "None",
            "NotifyName",
            "PlayFootStepLeft",
            "PlayFootStepRight",
        ]
        .into_iter()
        .map(|name| NameTableEntry {
            name: name.into(),
            ..Default::default()
        })
        .collect();
        pkg.imports[0].object_name = "AnimNotify_Script".into();
        let data = [1, 6, 2, 0]; // NotifyName, one-byte NameProperty, left, terminator
        pkg.exports[0].serial_size = data.len() as i64;
        pkg.exports[0].serial_offset = 0;
        let mut bytes = vec![2];
        bytes.extend(0.25f32.to_le_bytes());
        bytes.extend([0, 1]);
        bytes.extend(0.75f32.to_le_bytes());
        bytes.extend([3, 0]);
        let events = read_notifies(&mut PkgReader::new(&bytes, &pkg), &pkg, &data).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0], (0.25, "PlayFootStepLeft".into()));
        assert_eq!(events[1], (0.75, "PlayFootStepRight".into()));
        assert_eq!(script_notify_name(&pkg, &[], 1), None);
    }

    #[test]
    fn ue2_track_mapping_preserves_matching_duplicates_and_rejects_ambiguity() {
        let empty_track = || RawAnalogTrack {
            _flags: 0,
            key_quat: Vec::new(),
            key_pos: Vec::new(),
            key_time: Vec::new(),
        };
        let mut motion = RawMotionChunk {
            track_time: 1.0,
            _start_bone: 0,
            _flags: 0,
            _bone_indices: Vec::new(),
            anim_tracks: (0..3)
                .map(|_| RawAnalogTrack {
                    key_pos: vec![FVector {
                        x: 0.0,
                        y: 0.0,
                        z: 0.0,
                    }],
                    ..empty_track()
                })
                .collect(),
            _root_track: empty_track(),
        };
        let seq = RawAnimSeq {
            name: "Idle".into(),
            _start_frame: 0,
            num_frames: 1,
            rate: 30.0,
            notifies: Vec::new(),
        };
        let source: Vec<_> = ["Root", "Spine", "Spine"]
            .into_iter()
            .map(|name| RawNamedBone {
                name: name.into(),
                _flags: 0,
                _parent: 0,
            })
            .collect();
        let build = |names: &[&str], motion: &RawMotionChunk, source: &[RawNamedBone]| {
            let mut skeleton = IrSkeleton::new();
            for name in names {
                skeleton.add_bone(IrBone::new(*name, -1));
            }
            build_sequence(
                &seq,
                motion,
                source,
                &skeleton,
                &index_bones_by_name(&skeleton, source),
            )
        };
        let bones = |clip: IrAnimSequence| {
            clip.tracks
                .into_iter()
                .map(|track| track.bone)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            bones(build(&["Root", "Spine", "spine"], &motion, &source).unwrap()),
            [0, 1, 2]
        );
        assert_eq!(
            bones(build(&["Root", "Spine", "Extra", "spine"], &motion, &source).unwrap()),
            [0, 1, 3]
        );
        assert_eq!(
            bones(build(&["Root", "Extra", "Spine", "spine"], &motion, &source).unwrap()),
            [0, 3, 2]
        );
        for target in [
            &["Root", "ExtraA", "ExtraB", "Spine", "Spine"][..],
            &["Root", "Extra", "Spine", "Spine", "Spine"],
            &["Root", "Extra", "Spine"],
        ] {
            assert!(matches!(
                build(target, &motion, &source),
                Err(AmbiguousBoneMapping(bone)) if bone == "Spine"
            ));
        }
        assert_eq!(
            bones(build(&["Root", "Spine", "Spine"], &motion, &source[..2]).unwrap()),
            [0, 1]
        );
        let first_spine = std::mem::replace(&mut motion.anim_tracks[1], empty_track());
        assert_eq!(
            bones(build(&["Root", "Spine", "Extra", "spine"], &motion, &source).unwrap()),
            [0, 3]
        );
        assert_eq!(
            bones(build(&["Root", "Spine"], &motion, &source).unwrap()),
            [0, 1]
        );
        motion.anim_tracks[1] = first_spine;
        motion.anim_tracks[2] = empty_track();
        assert_eq!(
            bones(build(&["Extra", "Root", "spine"], &motion, &source).unwrap()),
            [1, 2]
        );
    }

    #[test]
    fn ue2_animation_reporting_keeps_unambiguous_clips() {
        use crate::package::{build_minimal_ue1_package, EngineGeneration, NameTableEntry};

        let mut pkg = Package::parse(&build_minimal_ue1_package()).unwrap();
        pkg.header.generation = EngineGeneration::Ue2;
        pkg.header.version = 128;
        pkg.names = ["None", "Root", "Spine", "Left", "Idle", "Right"]
            .into_iter()
            .map(|name| NameTableEntry {
                name: name.into(),
                ..Default::default()
            })
            .collect();
        pkg.imports[0].object_name = "MeshAnimation".into();
        pkg.exports[0].object_name = "TestAnim".into();
        let mut skeleton = IrSkeleton::new();
        skeleton.add_bone(IrBone::new("Root", -1));
        skeleton.add_bone(IrBone::new("Spine", 0));

        let fixture = |ambiguous: &[bool]| {
            let mut data = vec![0; 5]; // None property terminator and animation version
            data.push(3); // reference bone count
            for name in [1, 2, 2] {
                data.push(name);
                data.extend([0; 8]); // flags and parent
            }
            data.push(ambiguous.len() as u8); // move count
            for &has_duplicate in ambiguous {
                data.extend([0; 24]); // root speed, track time, start bone, flags
                data.extend([0, 3]); // no bone indices, three tracks
                for active in [true, true, has_duplicate] {
                    data.extend([0; 5]); // flags and no rotations
                    data.push(u8::from(active));
                    if active {
                        data.extend([0; 12]); // one position key
                    }
                    data.push(0); // no key times
                }
                data.extend([0; 7]); // empty root track
            }
            data.push(ambiguous.len() as u8); // sequence count
            for name in 3..(3 + ambiguous.len() as u8) {
                data.extend([0; 4]); // f28
                data.extend([name, 0]); // sequence name and no groups
                data.extend(0i32.to_le_bytes()); // start frame
                data.extend(1i32.to_le_bytes()); // frame count
                data.push(0); // no notifies
                data.extend(30f32.to_le_bytes()); // rate
            }
            data
        };

        let data = fixture(&[true, false, true]);
        pkg.exports[0].serial_offset = 0;
        pkg.exports[0].serial_size = data.len() as i64;
        let export = &pkg.exports[0];
        let mut report = FidelityReport::default();
        let clips =
            parse_animations_reporting(&pkg, export, &data, &skeleton, &mut report).unwrap();
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].name, "Idle");
        assert_eq!(clips[0].tracks.len(), 2);
        assert_eq!(
            report.dropped,
            [
                "Skipped TestAnim sequence 1: ambiguous UE2 bone mapping for `Spine` in `Left`",
                "Skipped TestAnim sequence 3: ambiguous UE2 bone mapping for `Spine` in `Right`",
            ]
        );
        assert!(matches!(
            parse_animations(&pkg, export, &data, &skeleton),
            Err(ParseError::InvalidData { message, .. }) if message.contains("`Left`")
        ));

        let mut linked = FidelityReport::default();
        let clips = super::super::read_animation_set_reporting(
            &pkg,
            &data,
            "TestAnim",
            &skeleton,
            &mut linked,
        )
        .unwrap();
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].name, "Idle");
        assert_eq!(linked.dropped, report.dropped);
        assert!(matches!(
            super::super::read_animation_set(&pkg, &data, "TestAnim", &skeleton),
            Err(ParseError::InvalidData { message, .. }) if message.contains("`Left`")
        ));

        let data = fixture(&[true, true]);
        pkg.exports[0].serial_size = data.len() as i64;
        let mut report = FidelityReport::default();
        assert!(matches!(
            parse_animations_reporting(&pkg, &pkg.exports[0], &data, &skeleton, &mut report),
            Err(ParseError::InvalidData { message, .. }) if message.contains("`Left`")
        ));
        assert_eq!(report.dropped.len(), 2);

        let truncated = &data[..data.len() - 1];
        pkg.exports[0].serial_size = truncated.len() as i64;
        let mut report = FidelityReport::default();
        assert!(parse_animations_reporting(
            &pkg,
            &pkg.exports[0],
            truncated,
            &skeleton,
            &mut report,
        )
        .is_err());
        assert!(report.dropped.is_empty());
    }

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let id = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "unrealizer-anim-test-{label}-{}-{nanos}-{id}",
                std::process::id()
            ));
            std::fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn make_xpr_anim(name: &str, data: &[u8]) -> Vec<u8> {
        let table_size = 16usize;
        let mut header = vec![0u8; table_size];
        header[..4].copy_from_slice(&1u32.to_le_bytes());
        let name_off = header.len() as u32;
        header[4..8].copy_from_slice(&name_off.to_le_bytes());
        header.extend_from_slice(name.as_bytes());
        header.push(0);
        header.resize(header.len().next_multiple_of(16), 0);
        let desc_off = header.len() as u32;
        header[8..12].copy_from_slice(&desc_off.to_le_bytes());
        header.extend_from_slice(&(data.len() as u32).to_le_bytes());
        header.extend_from_slice(&0u32.to_le_bytes());
        header.extend_from_slice(&u32::MAX.to_le_bytes());
        let hdr_size = (header.len() + 12) as u32;
        let mut file = b"XPR1".to_vec();
        file.extend_from_slice(&(hdr_size + data.len() as u32).to_le_bytes());
        file.extend_from_slice(&hdr_size.to_le_bytes());
        file.extend_from_slice(&header);
        file.extend_from_slice(data);
        file
    }

    fn make_uc2_anim_fixture(external: bool) -> (Package, IrSkeleton, Vec<u8>, Vec<u8>) {
        use crate::package::{build_minimal_ue1_package, EngineGeneration, NameTableEntry};
        let mut pkg = Package::parse(&build_minimal_ue1_package()).unwrap();
        pkg.header.generation = EngineGeneration::Ue2;
        pkg.header.version = 149;
        pkg.header.licensee_version = 1;
        pkg.names = ["None", "Root", "Idle"]
            .into_iter()
            .map(|name| NameTableEntry {
                name: name.into(),
                ..Default::default()
            })
            .collect();
        pkg.exports[0].object_name = "TestWeapon".into();

        let mut skeleton = IrSkeleton::new();
        skeleton.add_bone(IrBone::new("Root", -1));

        let mut key_buf = Vec::new();
        // Two quat48 keys (identity, then slight yaw)
        for q in [[32767u16, 32767, 32767], [32767, 32767, 40000]] {
            for c in q {
                key_buf.extend_from_slice(&c.to_le_bytes());
            }
        }
        // Two FVector position keys
        for p in [[1.0f32, 2.0, 3.0], [4.0, 5.0, 6.0]] {
            for c in p {
                key_buf.extend_from_slice(&c.to_le_bytes());
            }
        }
        // Two i16 frame timestamps
        key_buf.extend_from_slice(&0i16.to_le_bytes());
        key_buf.extend_from_slice(&2i16.to_le_bytes());

        let mut data = Vec::new();
        data.push(0); // UC2 v>=148 property tag kind (0 = FName)
        data.extend_from_slice(&0i32.to_le_bytes()); // None property terminator
        data.extend_from_slice(&0i32.to_le_bytes()); // Version
                                                     // ref_bones (1)
        data.extend_from_slice(&1i32.to_le_bytes());
        data.extend_from_slice(&1i32.to_le_bytes()); // "Root"
        data.extend_from_slice(&0u32.to_le_bytes()); // flags
        data.extend_from_slice(&(-1i32).to_le_bytes()); // parent
        data.extend_from_slice(&[0u8; 12]); // UC2 v>=130 vec
        data.push(0); // UC2 v>=132 byte
                      // UC2 moves header
        data.extend_from_slice(&(key_buf.len() as i32).to_le_bytes());
        data.extend_from_slice(&(i32::from(external)).to_le_bytes());
        if !external {
            data.extend_from_slice(&key_buf);
        }
        data.extend_from_slice(&1i32.to_le_bytes()); // 1 move
        data.extend_from_slice(&[0u8; 12]); // root speed
        data.extend_from_slice(&2.0f32.to_le_bytes()); // track_time
        data.extend_from_slice(&0i32.to_le_bytes()); // start_bone
        data.extend_from_slice(&3u32.to_le_bytes()); // flags >= 3 (flex tracks)
        data.extend_from_slice(&0i32.to_le_bytes()); // anim_tracks count
        data.extend_from_slice(&0u32.to_le_bytes()); // root_flags
        data.extend_from_slice(&1i32.to_le_bytes()); // flex_types count
        data.extend_from_slice(&3i32.to_le_bytes()); // flex type 3
                                                     // Root track empty sizes (3 u32)
        data.extend_from_slice(&[0u8; 12]);
        // Flex type 3 byte sizes: quat (12), pos (24), time (4)
        data.extend_from_slice(&12u32.to_le_bytes());
        data.extend_from_slice(&24u32.to_le_bytes());
        data.extend_from_slice(&4u32.to_le_bytes());
        // anim_seqs (1)
        data.extend_from_slice(&1i32.to_le_bytes());
        data.extend_from_slice(&0.0f32.to_le_bytes()); // f28
        data.extend_from_slice(&2i32.to_le_bytes()); // "Idle"
        data.extend_from_slice(&0i32.to_le_bytes()); // groups
        data.extend_from_slice(&0i32.to_le_bytes()); // start_frame
        data.extend_from_slice(&2i32.to_le_bytes()); // num_frames
        data.extend_from_slice(&0i32.to_le_bytes()); // notifies
        data.extend_from_slice(&1.0f32.to_le_bytes()); // rate

        pkg.exports[0].serial_offset = 0;
        pkg.exports[0].serial_size = data.len() as i64;
        (pkg, skeleton, data, key_buf)
    }

    #[test]
    fn external_uc2_animation_matches_inline_keyframes() {
        let (inline_pkg, skeleton, inline_data, key_buf) = make_uc2_anim_fixture(false);
        let inline_seqs =
            parse_animations(&inline_pkg, &inline_pkg.exports[0], &inline_data, &skeleton).unwrap();

        let root = TempDir::new("ext-ok");
        let anims = root.0.join("XboxAnimations");
        let textures = root.0.join("XboxTextures");
        std::fs::create_dir_all(&anims).unwrap();
        std::fs::create_dir_all(&textures).unwrap();
        std::fs::write(
            textures.join("TestWeapon_a_uma.xpr"),
            make_xpr_anim("TestWeapon_anim", &key_buf),
        )
        .unwrap();

        let (mut ext_pkg, _, ext_data, _) = make_uc2_anim_fixture(true);
        ext_pkg.source_dir = Some(anims);
        let ext_seqs =
            parse_animations(&ext_pkg, &ext_pkg.exports[0], &ext_data, &skeleton).unwrap();

        assert_eq!(ext_seqs.len(), inline_seqs.len());
        let (a, b) = (&inline_seqs[0], &ext_seqs[0]);
        assert_eq!(a.name, b.name);
        assert_eq!(a.num_frames, b.num_frames);
        assert_eq!(a.rate.to_bits(), b.rate.to_bits());
        assert_eq!(a.tracks.len(), b.tracks.len());
        let (ta, tb) = (&a.tracks[0], &b.tracks[0]);
        assert_eq!(ta.bone, tb.bone);
        assert_eq!(
            ta.times.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            tb.times.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
        );
        assert_eq!(
            ta.rotations
                .iter()
                .map(|q| q.map(f32::to_bits))
                .collect::<Vec<_>>(),
            tb.rotations
                .iter()
                .map(|q| q.map(f32::to_bits))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            ta.translations
                .iter()
                .map(|p| p.map(f32::to_bits))
                .collect::<Vec<_>>(),
            tb.translations
                .iter()
                .map(|p| p.map(f32::to_bits))
                .collect::<Vec<_>>()
        );
    }

    fn uc2_package_with_common_animation(animation: &[u8]) -> Vec<u8> {
        use crate::binary::BinaryWriter;
        use crate::package::primitives::write_fstring_fixed;
        use crate::package::PACKAGE_FILE_TAG;

        let names = [
            "None",
            "Root",
            "Idle",
            "SkeletalMesh",
            "MeshAnimation",
            "Body",
            "Test_Common",
        ];
        let mut name_table = BinaryWriter::new();
        for name in names {
            write_fstring_fixed(&mut name_table, name);
            name_table.write_u32(0);
        }

        let mut mesh = vec![1, 0, 0, 0, 0]; // End of properties.
        mesh.extend([0; 40]); // Bounds and sphere.
        mesh.extend(2_i32.to_le_bytes()); // ULodMesh version.
        mesh.extend([0; 100]); // Empty mesh header and reference bones.
        mesh.extend(0_i32.to_le_bytes()); // No linked animation, so the common set is merged.
        mesh.extend([0; 88]); // Empty LOD and base arrays, plus AuthKey.

        let name_offset = 56;
        let import_offset = name_offset + name_table.position() as i32;
        let export_offset = import_offset + 2 * 14;
        let mesh_offset = export_offset + 2 * 26;
        let anim_offset = mesh_offset + mesh.len() as i32;
        let mut package = BinaryWriter::new();
        package.write_u32(PACKAGE_FILE_TAG);
        package.write_u16(151);
        package.write_u16(1);
        for field in [
            0,
            names.len() as i32,
            name_offset,
            2,
            export_offset,
            2,
            import_offset,
        ] {
            package.write_i32(field);
        }
        package.write_bytes(&[0; 20]); // GUID and generation count.
        package.write_bytes(name_table.as_slice());
        for class in [3, 4] {
            package.write_i32(0); // Class package.
            package.write_i32(0); // Class name.
            package.write_i16(0); // Outer.
            package.write_i32(class); // Object name.
        }
        for (class, name, offset, data) in [
            (-1, 5, mesh_offset, mesh.as_slice()),
            (-2, 6, anim_offset, animation),
        ] {
            package.write_i32(class);
            package.write_i32(0); // Super.
            package.write_i16(0); // Outer.
            package.write_i32(name);
            package.write_u32(0); // Object flags.
            package.write_i32(data.len() as i32);
            package.write_i32(offset);
        }
        package.write_bytes(&mesh);
        package.write_bytes(animation);
        package.into_bytes()
    }

    #[test]
    fn uc2_port_reports_a_truncated_optional_common_set() {
        let root = TempDir::new("port-truncated-common");
        let path = root.0.join("Body.ukx");
        // Valid property terminator, but the animation version is missing.
        std::fs::write(&path, uc2_package_with_common_animation(&[1, 0, 0, 0, 0])).unwrap();
        let port =
            crate::ut2004_port::load_uc2_source(&path, Some("Body"), None, true, &[]).unwrap();
        assert_eq!(port.closure.character.name, "Body");
        assert!(port.closure.character.animations.is_empty());
        assert_eq!(port.closure.report.dropped.len(), 1);
        assert!(port.closure.report.dropped[0]
            .starts_with("Skipped Test_Common: unexpected end of input"));
        assert_eq!(port.notes, port.closure.report.dropped);
    }

    #[test]
    fn uc2_port_loads_and_reports_external_common_animations() {
        use crate::ut2004_port::load_uc2_source;

        let root = TempDir::new("port-common");
        let anims = root.0.join("XboxAnimations");
        let textures = root.0.join("XboxTextures");
        std::fs::create_dir(&anims).unwrap();
        std::fs::create_dir(&textures).unwrap();
        let package_path = anims.join("Body.ukx");
        let xpr_path = textures.join("Test_Common_a_uma.xpr");
        let (_, _, ext_data, key_buf) = make_uc2_anim_fixture(true);
        std::fs::write(&package_path, uc2_package_with_common_animation(&ext_data)).unwrap();
        let load = || load_uc2_source(&package_path, Some("Body"), None, true, &[]).unwrap();

        let missing = load();
        assert!(missing.closure.character.animations.is_empty());
        assert_eq!(
            missing.closure.report.dropped,
            ["Skipped Test_Common: animation keys are stored in an Xbox .xpr file"]
        );
        assert_eq!(missing.notes, missing.closure.report.dropped);

        std::fs::write(&xpr_path, b"invalid XPR").unwrap();
        let broken = load();
        assert!(broken.closure.character.animations.is_empty());
        assert!(broken.closure.report.dropped.iter().any(
            |note| note.contains("Skipped Test_Common: Xbox .xpr animation could not be read")
        ));
        assert_eq!(broken.notes, broken.closure.report.dropped);

        std::fs::write(&xpr_path, make_xpr_anim("Test_Common_anim", &key_buf)).unwrap();
        let restored = load();
        assert!(restored.closure.report.dropped.is_empty());
        assert!(restored
            .closure
            .character
            .animations
            .iter()
            .any(|clip| clip.name == "Idle" && clip.num_frames == 2));
    }

    #[test]
    fn external_uc2_animation_falls_back_when_missing_companion_or_source_dir() {
        let (pkg, skeleton, data, _) = make_uc2_anim_fixture(true);
        assert!(matches!(
            parse_animations(&pkg, &pkg.exports[0], &data, &skeleton),
            Err(crate::error::ParseError::Uc2ExternalAnimation)
        ));

        let empty = TempDir::new("ext-missing");
        let (mut pkg, _, data, _) = make_uc2_anim_fixture(true);
        pkg.source_dir = Some(empty.0.clone());
        assert!(matches!(
            parse_animations(&pkg, &pkg.exports[0], &data, &skeleton),
            Err(crate::error::ParseError::Uc2ExternalAnimation)
        ));
    }

    #[test]
    fn external_uc2_animation_rejects_size_mismatch_and_corrupt_xpr() {
        let root = TempDir::new("ext-bad");
        let anims = root.0.join("XboxAnimations");
        let textures = root.0.join("XboxTextures");
        std::fs::create_dir_all(&anims).unwrap();
        std::fs::create_dir_all(&textures).unwrap();

        let (mut pkg, skeleton, data, key_buf) = make_uc2_anim_fixture(true);
        pkg.source_dir = Some(anims.clone());

        let xpr_path = textures.join("TestWeapon_a_uma.xpr");
        std::fs::write(
            &xpr_path,
            make_xpr_anim("TestWeapon_anim", &key_buf[..key_buf.len() - 1]),
        )
        .unwrap();
        assert!(matches!(
            parse_animations(&pkg, &pkg.exports[0], &data, &skeleton),
            Err(crate::error::ParseError::Uc2ExternalAnimationUnreadable(msg))
                if msg.contains("size mismatch")
        ));

        std::fs::write(&xpr_path, b"XPR1\xff\xff\xff\xff\xff\xff\xff\xff").unwrap();
        assert!(matches!(
            parse_animations(&pkg, &pkg.exports[0], &data, &skeleton),
            Err(crate::error::ParseError::Uc2ExternalAnimationUnreadable(_))
        ));
    }

    #[test]
    fn uc2_moves_reject_non_divisible_array_byte_counts() {
        let (pkg, skeleton, mut data, _) = make_uc2_anim_fixture(false);
        // Flex type 3 quat byte count is right before pos (4), time (4), and anim_seqs (32 bytes).
        let quat_len_at = data.len() - 32 - 12;
        data[quat_len_at..quat_len_at + 4].copy_from_slice(&13u32.to_le_bytes());
        assert!(matches!(
            parse_animations(&pkg, &pkg.exports[0], &data, &skeleton),
            Err(crate::error::ParseError::InvalidData { message, .. })
                if message.contains("not divisible")
        ));
    }
}
