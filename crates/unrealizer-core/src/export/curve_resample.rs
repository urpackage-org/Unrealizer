// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Evaluate Unreal float curves and bake cubic segments for linear playback.

use crate::ir::{IrCurveInterp, IrFloatCurve};

pub(crate) fn sample_float_curve(curve: &IrFloatCurve, t: f32) -> f32 {
    let keys = &curve.keys;
    let i = keys.partition_point(|key| key.time <= t);
    if i == 0 {
        return keys.first().map_or(0.0, |key| key.value);
    }
    let a = keys[i - 1];
    let Some(b) = keys.get(i) else {
        return a.value;
    };
    let dt = b.time - a.time;
    let u = (t - a.time) / dt;
    match a.interp {
        IrCurveInterp::Constant => a.value,
        IrCurveInterp::Linear => a.value + u * (b.value - a.value),
        IrCurveInterp::Cubic => {
            let u2 = u * u;
            let u3 = u2 * u;
            let h00 = 2.0 * u3 - 3.0 * u2 + 1.0;
            let h10 = u3 - 2.0 * u2 + u;
            let h01 = 3.0 * u2 - 2.0 * u3;
            let h11 = u3 - u2;
            h00 * a.value + h10 * dt * a.leave_tangent + h01 * b.value + h11 * dt * b.arrive_tangent
        }
    }
}

const MAX_RESAMPLE_STEPS: usize = 4096;

pub(crate) fn resample_float_curve(curve: &IrFloatCurve, rate: f32) -> (Vec<f32>, Vec<f32>) {
    let rate = if rate.is_finite() && rate > 0.0 {
        rate
    } else {
        30.0
    };
    let mut times = Vec::new();
    let mut values = Vec::new();
    for (i, key) in curve.keys.iter().enumerate() {
        if !key.time.is_finite() || !key.value.is_finite() {
            continue;
        }
        times.push(key.time);
        values.push(key.value);
        if key.interp != IrCurveInterp::Cubic {
            continue;
        }
        let Some(next) = curve.keys.get(i + 1) else {
            break;
        };
        if !next.time.is_finite() || !next.value.is_finite() || next.time <= key.time {
            continue;
        }
        let span = next.time - key.time;
        let raw_steps = (span * rate).ceil();
        let steps = if raw_steps.is_finite() && raw_steps > 1.0 {
            (raw_steps as usize).min(MAX_RESAMPLE_STEPS)
        } else {
            1
        };
        for frame in 1..steps {
            let t = key.time + (frame as f32 / steps as f32) * span;
            if t >= next.time {
                break;
            }
            times.push(t);
            values.push(sample_float_curve(curve, t));
        }
    }
    (times, values)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::IrCurveKey;

    #[test]
    fn hermite_scales_both_slopes_by_segment_duration() {
        let start = IrCurveKey {
            time: 1.0,
            value: 0.0,
            arrive_tangent: 0.0,
            leave_tangent: 3.0,
            interp: IrCurveInterp::Cubic,
        };
        let mut curve = IrFloatCurve {
            name: "Blink".into(),
            flags: 0,
            keys: vec![
                start,
                IrCurveKey {
                    time: 3.0,
                    value: 2.0,
                    arrive_tangent: -1.0,
                    ..start
                },
            ],
        };
        assert_eq!(sample_float_curve(&curve, 0.0), 0.0);
        assert_eq!(sample_float_curve(&curve, 4.0), 2.0);
        assert_eq!(sample_float_curve(&curve, 2.0), 2.0);
        assert_eq!(
            resample_float_curve(&curve, 1.0),
            (vec![1.0, 2.0, 3.0], vec![0.0, 2.0, 2.0])
        );

        for (interp, midpoint) in [(IrCurveInterp::Constant, 0.0), (IrCurveInterp::Linear, 1.0)] {
            curve.keys[0].interp = interp;
            assert_eq!(sample_float_curve(&curve, 2.0), midpoint);
            assert_eq!(sample_float_curve(&curve, 3.0), 2.0);
            assert_eq!(
                resample_float_curve(&curve, 30.0),
                (vec![1.0, 3.0], vec![0.0, 2.0])
            );
        }
    }
}
