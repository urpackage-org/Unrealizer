// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Keep glTF rotation keys on the shortest arc and bound sparse angular steps.

pub(crate) const MAX_ROTATION_STEP_RAD: f32 = 15.0_f32.to_radians();

fn dot(a: [f32; 4], b: [f32; 4]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]
}

pub(crate) fn quat_normalize_safe(q: [f32; 4]) -> [f32; 4] {
    let length = dot(q, q).sqrt();
    if length < 1e-8 || !length.is_finite() {
        return [0.0, 0.0, 0.0, 1.0];
    }
    q.map(|v| v / length)
}

pub(crate) fn quat_slerp_shortest(a: [f32; 4], mut b: [f32; 4], t: f32) -> [f32; 4] {
    let mut cosine = dot(a, b);
    if cosine < 0.0 {
        b = b.map(|v| -v);
        cosine = -cosine;
    }
    let theta = cosine.min(1.0).acos();
    let sine = theta.sin();
    let (wa, wb) = if cosine > 0.9995 || sine < 1e-6 {
        (1.0 - t, t)
    } else {
        (((1.0 - t) * theta).sin() / sine, (t * theta).sin() / sine)
    };
    quat_normalize_safe(std::array::from_fn(|i| wa * a[i] + wb * b[i]))
}

// The left endpoint is already in the output. Append each right endpoint once.
fn append_interval(
    (ta, a): (f32, [f32; 4]),
    (tb, b): (f32, [f32; 4]),
    max_angle_rad: f32,
    depth: u8,
    times: &mut Vec<f32>,
    rotations: &mut Vec<[f32; 4]>,
) {
    let angle = 2.0 * dot(a, b).abs().clamp(0.0, 1.0).acos();
    if max_angle_rad > 0.0 && angle > max_angle_rad && depth < 6 && tb - ta > 1e-4 {
        let tm = 0.5 * (ta + tb);
        // At large timestamps the midpoint can round to an endpoint.
        if ta < tm && tm < tb {
            let mid = (tm, quat_slerp_shortest(a, b, 0.5));
            append_interval((ta, a), mid, max_angle_rad, depth + 1, times, rotations);
            append_interval(mid, (tb, b), max_angle_rad, depth + 1, times, rotations);
            return;
        }
    }
    times.push(tb);
    rotations.push(b);
}

pub(crate) fn oversample_rotation_track(
    times: &[f32],
    rotations: &[[f32; 4]],
    max_angle_rad: f32,
) -> (Vec<f32>, Vec<[f32; 4]>) {
    let n = times.len().min(rotations.len());
    let mut out_times = Vec::with_capacity(n);
    let mut out_rotations = Vec::with_capacity(n);
    if n == 0 {
        return (out_times, out_rotations);
    }

    let mut prev = quat_normalize_safe(rotations[0]);
    out_times.push(times[0]);
    out_rotations.push(prev);
    for i in 1..n {
        let mut cur = quat_normalize_safe(rotations[i]);
        if dot(prev, cur) < 0.0 {
            cur = cur.map(|v| -v);
        }
        append_interval(
            (times[i - 1], prev),
            (times[i], cur),
            max_angle_rad,
            0,
            &mut out_times,
            &mut out_rotations,
        );
        prev = cur;
    }
    (out_times, out_rotations)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

    fn z_rotation(degrees: f32) -> [f32; 4] {
        let (s, c) = (0.5 * degrees.to_radians()).sin_cos();
        [0.0, 0.0, s, c]
    }

    #[test]
    fn antipodal_keys_stay_in_one_hemisphere() {
        let opposite = ID.map(|v| -v);
        let (times, keys) =
            oversample_rotation_track(&[0.0, 1.0], &[ID, opposite], MAX_ROTATION_STEP_RAD);
        assert_eq!(times, [0.0, 1.0]);
        assert_eq!(keys, [ID, ID]);
        assert_eq!(quat_slerp_shortest(ID, opposite, 0.5), ID);
    }

    #[test]
    fn sparse_arc_has_bounded_steps_and_exact_midpoint() {
        let (times, keys) =
            oversample_rotation_track(&[0.0, 1.0], &[ID, z_rotation(120.0)], MAX_ROTATION_STEP_RAD);
        assert!(times.len() > 2);
        assert_eq!(times.len(), keys.len());
        assert_eq!((times[0], times[times.len() - 1]), (0.0, 1.0));
        assert!(times.windows(2).all(|t| t[0] < t[1]));
        for pair in keys.windows(2) {
            let d = dot(pair[0], pair[1]);
            assert!(d >= 0.0 && 2.0 * d.min(1.0).acos() <= MAX_ROTATION_STEP_RAD);
        }
        let mid = times.iter().position(|&t| t == 0.5).unwrap();
        for (actual, expected) in keys[mid].into_iter().zip(z_rotation(60.0)) {
            assert!((actual - expected).abs() < 1e-5);
        }
    }

    #[test]
    fn single_and_degenerate_keys_are_normalized() {
        let q = [0.0, 0.0, 0.5, 0.5];
        let (times, keys) = oversample_rotation_track(&[0.0, 1.0], &[q], MAX_ROTATION_STEP_RAD);
        assert_eq!(times, [0.0]);
        assert_eq!(keys.len(), 1);
        assert!((dot(keys[0], keys[0]).sqrt() - 1.0).abs() < 1e-6);
        assert_eq!(quat_normalize_safe([0.0; 4]), ID);
        assert_eq!(oversample_rotation_track(&[], &[q], 0.0), (vec![], vec![]));
    }

    #[test]
    fn dense_keys_keep_their_times() {
        let times = [0.0, 0.1, 0.2];
        let rotations = [ID, z_rotation(10.0), z_rotation(20.0)];
        let (out, keys) = oversample_rotation_track(&times, &rotations, MAX_ROTATION_STEP_RAD);
        assert_eq!(out, times);
        assert_eq!(keys.len(), times.len());
    }

    #[test]
    fn subdivision_respects_angle_time_and_depth_guards() {
        let keys = [ID, z_rotation(120.0)];
        for (end, limit, count) in [(1.0, 0.0, 2), (1e-4, 0.01, 2), (1.0, 0.01, 65)] {
            let (times, rotations) = oversample_rotation_track(&[0.0, end], &keys, limit);
            assert_eq!(times.len(), count);
            assert_eq!(rotations.len(), count);
        }
    }
}
