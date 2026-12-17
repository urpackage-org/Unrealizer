// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Float curves from FRawCurveTracks and the built-in animation curve codecs.

use super::props::{Prop, Props};
use crate::binary::BinaryReader;
use crate::ir::animation::{IrCurveInterp, IrCurveKey, IrFloatCurve};
use std::collections::HashMap;

// The tagged reader keeps duplicate properties in order. Accept a property map
// as well, without cloning the (potentially large) RawCurveData subtree.
pub(crate) trait CurveProperties {
    fn raw_curve_data(&self) -> Option<&Prop>;
}

impl CurveProperties for Props {
    fn raw_curve_data(&self) -> Option<&Prop> {
        self.get("RawCurveData")
    }
}

impl CurveProperties for HashMap<String, Prop> {
    fn raw_curve_data(&self) -> Option<&Prop> {
        self.get("RawCurveData")
    }
}

pub(crate) fn extract_raw_curves(props: &impl CurveProperties) -> Vec<IrFloatCurve> {
    props
        .raw_curve_data()
        .and_then(Prop::as_struct)
        .map(extract_tracks)
        .unwrap_or_default()
}

pub(super) fn extract_tracks(tracks: &Props) -> Vec<IrFloatCurve> {
    let Some(curves) = tracks.get("FloatCurves") else {
        return Vec::new();
    };
    curves
        .as_array()
        .iter()
        .filter_map(|item| {
            let fields = item.as_struct()?;
            let name = ["CurveName", "Name", "LastObservedName"]
                .iter()
                .find_map(|field| {
                    let prop = fields.get(field)?;
                    prop.as_str()
                        .or_else(|| prop.as_struct()?.get("DisplayName")?.as_str())
                        .filter(|s| !s.is_empty() && *s != "None")
                })?;
            let flags = fields
                .get("CurveTypeFlags")
                .and_then(Prop::as_i64)
                .unwrap_or(0) as i32;
            let curve = fields.get("FloatCurve")?.as_struct()?;
            let keys = curve
                .get("Keys")?
                .as_array()
                .iter()
                .filter_map(|prop| raw_key(prop, curve))
                .collect::<Vec<_>>();
            (!keys.is_empty()).then(|| IrFloatCurve {
                name: name.to_owned(),
                flags,
                keys,
            })
        })
        .collect()
}

fn raw_key(prop: &Prop, curve: &Props) -> Option<IrCurveKey> {
    let Prop::Native(kind, v) = prop else {
        return None;
    };
    match (kind.as_str(), v.as_slice()) {
        ("RichCurveKey", &[time, value, arrive, _, leave, _, mode]) => {
            if !time.is_finite() || !value.is_finite() {
                return None;
            }
            Some(IrCurveKey {
                time: time as f32,
                value: value as f32,
                arrive_tangent: if arrive.is_finite() {
                    arrive as f32
                } else {
                    0.0
                },
                leave_tangent: if leave.is_finite() { leave as f32 } else { 0.0 },
                // ERichCurveInterpMode: 0=Linear, 1=Constant, 2=Cubic, 3=None.
                interp: match mode as u8 {
                    1 => IrCurveInterp::Constant,
                    2 => IrCurveInterp::Cubic,
                    _ => IrCurveInterp::Linear,
                },
            })
        }
        ("SimpleCurveKey", &[time, value]) => {
            if !time.is_finite() || !value.is_finite() {
                return None;
            }
            let interp = match curve.get("InterpMode") {
                Some(Prop::Int(1)) => IrCurveInterp::Constant,
                Some(Prop::Name(s)) if s.ends_with("Constant") => IrCurveInterp::Constant,
                _ => IrCurveInterp::Linear,
            };
            Some(key(time as f32, value as f32, interp))
        }
        _ => None,
    }
}

fn key(time: f32, value: f32, interp: IrCurveInterp) -> IrCurveKey {
    IrCurveKey {
        time,
        value,
        arrive_tangent: 0.0,
        leave_tangent: 0.0,
        interp,
    }
}

pub(crate) fn decode_compressed_curves(
    codec_path: &str,
    curve_names: &[(String, i32)],
    byte_stream: &[u8],
    duration: f32,
) -> Vec<IrFloatCurve> {
    if byte_stream.is_empty() || curve_names.is_empty() {
        return Vec::new();
    }
    let codec = codec_path.to_ascii_lowercase();
    let result = if codec.contains("animcurvecompressioncodec_uniformindexable") {
        uniform(curve_names, byte_stream, duration)
    } else if codec.contains("animcurvecompressioncodec_uniformlysampled") {
        // bUseCompressedBuffer can be serialized as a byte or an archive bool.
        let samples = match byte_stream {
            [0 | 1, 0, 0, 0, samples @ ..] if samples.len() % 4 == 0 => samples,
            [0 | 1, samples @ ..] => samples,
            _ => return Vec::new(),
        };
        uniform(curve_names, samples, duration)
    } else if codec.contains("animcurvecompressioncodec_compressedrichcurve") {
        rich_curves(curve_names, byte_stream)
    } else {
        None
    };
    result.unwrap_or_default()
}

fn uniform(names: &[(String, i32)], bytes: &[u8], duration: f32) -> Option<Vec<IrFloatCurve>> {
    let mut r = BinaryReader::new(bytes);
    let n = usize::try_from(r.read_i32().ok()?).ok()?;
    let rate = r.read_f32().ok()?;
    if n == 0 || n.checked_mul(names.len())?.checked_mul(4)? != r.remaining() {
        return None;
    }
    let step = if rate.is_finite() && rate > 0.0 {
        rate.recip()
    } else {
        duration / (n - 1).max(1) as f32
    };
    let mut curves = Vec::new();
    for (name, flags) in names {
        let mut keys = Vec::with_capacity(n);
        for i in 0..n {
            keys.push(key(
                i as f32 * step,
                r.read_f32().ok()?,
                IrCurveInterp::Linear,
            ));
        }
        curves.push(IrFloatCurve {
            name: name.clone(),
            flags: *flags,
            keys,
        });
    }
    Some(curves)
}

fn rich_curves(names: &[(String, i32)], bytes: &[u8]) -> Option<Vec<IrFloatCurve>> {
    // FCurveDesc[NumCurves] precedes all key blocks. Offsets are stream-relative.
    let header = names.len().checked_mul(12)?;
    let mut desc = BinaryReader::new(bytes.get(..header)?);
    let mut curves = Vec::new();
    let mut end = header;
    for (name, flags) in names {
        let format = desc.read_u8().ok()?;
        let time_format = desc.read_u8().ok()?;
        desc.skip(2).ok()?; // pre/post infinity extrapolation
        let count_or_value = desc.read_u32().ok()?;
        let offset = desc.read_u32().ok()? as usize;
        let keys = match format {
            0 => continue,
            1 => vec![key(
                0.0,
                f32::from_bits(count_or_value),
                IrCurveInterp::Constant,
            )],
            2..=5 if offset >= end && count_or_value > 0 => {
                let mut data = BinaryReader::new(bytes.get(offset..)?);
                let keys = rich_keys(&mut data, format, time_format, count_or_value as usize)?;
                end = offset + data.position() as usize;
                keys
            }
            _ => return None,
        };
        curves.push(IrFloatCurve {
            name: name.clone(),
            flags: *flags,
            keys,
        });
    }
    Some(curves)
}

fn rich_keys(
    r: &mut BinaryReader,
    format: u8,
    time_format: u8,
    n: usize,
) -> Option<Vec<IrCurveKey>> {
    // Mixed stores one compression mode per key. Weighted adds a weight mode.
    let mode_stride = match format {
        4 => 1,
        5 => 2,
        _ => 0,
    };
    let modes = r.read_bytes(n.checked_mul(mode_stride)?).ok()?;
    let width = match time_format {
        0 => 2,
        1 => 4,
        _ => return None,
    };
    r.skip(modes.len().next_multiple_of(width) - modes.len())
        .ok()?;
    let mut times = BinaryReader::new(r.read_bytes(n.checked_mul(width)?).ok()?);
    let (min, range) = if time_format == 0 {
        let pos = r.position() as usize;
        r.skip(pos.next_multiple_of(4) - pos).ok()?;
        (r.read_f32().ok()?, r.read_f32().ok()?)
    } else {
        (0.0, 0.0)
    };
    let stride = match format {
        2 => 4,
        5 => 20,
        _ => 12,
    };
    if n > r.remaining() / stride {
        return None;
    }
    let mut keys = Vec::with_capacity(n);
    for i in 0..n {
        let time = if time_format == 0 {
            min + (times.read_u16().ok()? as f32 / 65535.0) * range
        } else {
            times.read_f32().ok()?
        };
        let mode = if mode_stride == 0 {
            format
        } else {
            modes[i * mode_stride]
        };
        let interp = match mode {
            1 => IrCurveInterp::Constant,
            2 => IrCurveInterp::Linear,
            3 | 5 => IrCurveInterp::Cubic,
            _ => return None,
        };
        let mut k = key(time, r.read_f32().ok()?, interp);
        if format != 2 {
            k.arrive_tangent = r.read_f32().ok()?;
            k.leave_tangent = r.read_f32().ok()?;
        }
        if format == 5 {
            r.skip(8).ok()?; // IR carries slopes but has no tangent weights.
        }
        keys.push(k);
    }
    Some(keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn floats(bytes: &mut Vec<u8>, values: &[f32]) {
        bytes.extend(values.iter().flat_map(|v| v.to_le_bytes()));
    }

    #[test]
    fn uniform_indexable_is_curve_major() {
        let mut bytes = 3i32.to_le_bytes().to_vec();
        floats(&mut bytes, &[2., 1., 2., 3., 4., 5., 6.]);
        let names = [("A".into(), 0), ("B".into(), 8)];
        let curves = decode_compressed_curves(
            "/Script/Engine.AnimCurveCompressionCodec_UniformIndexable",
            &names,
            &bytes,
            1.,
        );
        assert_eq!(curves.len(), 2);
        assert_eq!(curves[0].keys[2].value, 3.);
        assert_eq!(curves[1].flags, 8);
        assert_eq!(curves[1].keys[1].time, 0.5);
        assert_eq!(curves[1].keys[1].value, 5.);
        assert!(matches!(curves[1].keys[1].interp, IrCurveInterp::Linear));
    }

    #[test]
    fn uniformly_sampled_reads_buffer_flag_and_uses_duration_without_rate() {
        for flag in [vec![1], vec![0; 4]] {
            let mut bytes = flag;
            bytes.extend(2i32.to_le_bytes());
            floats(&mut bytes, &[0., 3., 7., 4., 8.]);
            let curves = decode_compressed_curves(
                "AnimCurveCompressionCodec_UniformlySampled",
                &[("A".into(), 0), ("B".into(), 0)],
                &bytes,
                1.5,
            );
            assert_eq!(curves[1].keys[1].time, 1.5);
            assert_eq!(curves[1].keys[0].value, 4.);
        }
    }

    const RICH: &str = "AnimCurveCompressionCodec_CompressedRichCurve";

    #[test]
    fn rich_constant_linear_and_quantized_cubic() {
        let mut bytes = vec![1, 0, 0, 0];
        floats(&mut bytes, &[-2.]);
        bytes.extend(36u32.to_le_bytes());
        bytes.extend([2, 1, 0, 0, 2, 0, 0, 0, 36, 0, 0, 0]);
        bytes.extend([3, 0, 0, 0, 3, 0, 0, 0, 52, 0, 0, 0]);
        floats(&mut bytes, &[0.25, 1., 9., 10.]);
        bytes.extend([0, 0, 0, 128, 255, 255, 0, 0]); // u16 times + alignment
        floats(&mut bytes, &[0.5, 2., 1., 2., 3., 4., 5., 6., 7., 8., 9.]);
        let names = [("A".into(), 0), ("B".into(), 0), ("C".into(), 0)];
        let curves = decode_compressed_curves(RICH, &names, &bytes, 3.);
        assert_eq!(curves[0].keys[0].value, -2.);
        assert!(matches!(curves[0].keys[0].interp, IrCurveInterp::Constant));
        assert_eq!(curves[1].keys[0].time, 0.25);
        assert_eq!(curves[1].keys[1].value, 10.);
        assert!(matches!(curves[1].keys[0].interp, IrCurveInterp::Linear));
        let last = &curves[2].keys[2];
        assert!(matches!(last.interp, IrCurveInterp::Cubic));
        assert_eq!(
            (
                last.time,
                last.value,
                last.arrive_tangent,
                last.leave_tangent
            ),
            (2.5, 7., 8., 9.)
        );
        for len in 0..bytes.len() {
            assert!(decode_compressed_curves(RICH, &names, &bytes[..len], 3.).is_empty());
        }
    }

    #[test]
    fn mixed_and_weighted_keep_modes_and_slopes() {
        for format in [4, 5] {
            let mut bytes = vec![format, 1, 0, 0, 2, 0, 0, 0, 12, 0, 0, 0];
            bytes.extend(if format == 4 {
                [1, 3, 0, 0]
            } else {
                [1, 0, 3, 2]
            });
            floats(&mut bytes, &[0., 1.]);
            for v in [2., 4.] {
                floats(&mut bytes, &[v, -1., 3.]);
                if format == 5 {
                    floats(&mut bytes, &[0.2, 0.3]);
                }
            }
            let curves = decode_compressed_curves(RICH, &[("A".into(), 0)], &bytes, 1.);
            assert!(matches!(curves[0].keys[0].interp, IrCurveInterp::Constant));
            assert!(matches!(curves[0].keys[1].interp, IrCurveInterp::Cubic));
            assert_eq!(curves[0].keys[1].value, 4.);
            assert_eq!(curves[0].keys[1].leave_tangent, 3.);
        }
    }

    #[test]
    fn empty_unknown_and_invalid_counts_are_ignored() {
        let names = [("A".into(), 0)];
        for codec in [
            "",
            "Other",
            RICH,
            "AnimCurveCompressionCodec_UniformIndexable",
        ] {
            assert!(decode_compressed_curves(codec, &names, &[], 1.).is_empty());
            assert!(decode_compressed_curves(codec, &names, &[255; 12], 1.).is_empty());
        }
    }

    #[test]
    fn raw_curve_data_preserves_name_flags_and_tangents() {
        let keys = Prop::Array(vec![
            Prop::Native("RichCurveKey".into(), vec![0.5, 1., 2., 0.1, 3., 0.2, 2.]),
            Prop::Native("SimpleCurveKey".into(), vec![1., 0.]),
        ]);
        let curve = Prop::Struct(
            "FloatCurve".into(),
            Props(vec![
                ("Name".into(), Prop::Name("Blink".into())),
                ("CurveTypeFlags".into(), Prop::Int(4)),
                (
                    "FloatCurve".into(),
                    Prop::Struct("RichCurve".into(), Props(vec![("Keys".into(), keys)])),
                ),
            ]),
        );
        let tracks = Prop::Struct(
            "RawCurveTracks".into(),
            Props(vec![("FloatCurves".into(), Prop::Array(vec![curve]))]),
        );
        let props = HashMap::from([("RawCurveData".to_string(), tracks)]);
        let curves = extract_raw_curves(&props);
        assert_eq!(curves[0].name, "Blink");
        assert_eq!(curves[0].flags, 4);
        let k = &curves[0].keys[0];
        assert_eq!(
            (k.time, k.value, k.arrive_tangent, k.leave_tangent),
            (0.5, 1., 2., 3.)
        );
        assert!(matches!(k.interp, IrCurveInterp::Cubic));
        assert!(matches!(curves[0].keys[1].interp, IrCurveInterp::Linear));
    }
}
