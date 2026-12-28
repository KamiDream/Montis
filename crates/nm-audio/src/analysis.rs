//! 曲目能量分析：BPM 估算、整体能量与能量曲线。
//!
//! 分析在后台线程里解码整首音频，按 20ms 一帧统计 RMS 包络：
//! * 能量曲线取包络的固定点数采样，并归一化到本曲峰值；
//! * BPM 用包络的正向差分（起音强度）做自相关，在 60~180 之间取峰值；
//! * 整体能量用平均 RMS 映射到 0~1，供智能 DJ 做邻近匹配。

use rodio::Source;

use crate::player::decode_source;

/// 能量曲线固定点数。
pub const CURVE_POINTS: usize = 128;
/// RMS 包络帧率（20ms 一帧）。
const ENVELOPE_FPS: f32 = 50.0;

/// 一首曲目的分析结果。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AudioFeatures {
    /// 估算的 BPM（60~180）；无法判断时为 0。
    pub bpm: f32,
    /// 整体能量（0~1）。
    pub energy: f32,
    /// 能量曲线（[`CURVE_POINTS`] 个点，0~1）。
    pub curve: Vec<f32>,
}

/// 解码并分析整首音频；解码失败或太短时返回 `None`。
pub fn analyze_bytes(bytes: Vec<u8>) -> Option<AudioFeatures> {
    let source = decode_source(bytes).ok()?;
    let channels = source.channels().max(1) as usize;
    let sample_rate = source.sample_rate().max(1) as usize;
    let window_samples = (sample_rate / 50).max(1) * channels;

    let mut rms = Vec::new();
    let mut sum_sq = 0.0f64;
    let mut window_sum = 0.0f64;
    let mut window_count = 0usize;
    for sample in source {
        if !sample.is_finite() {
            continue;
        }
        let value = f64::from(sample);
        sum_sq += value * value;
        window_sum += value * value;
        window_count += 1;
        if window_count >= window_samples {
            rms.push((window_sum / window_count as f64).sqrt() as f32);
            window_sum = 0.0;
            window_count = 0;
        }
    }
    if window_count > 0 {
        rms.push((window_sum / window_count as f64).sqrt() as f32);
    }

    // 太短的音频（不足半秒）不做 BPM 估算。
    if rms.len() < (ENVELOPE_FPS as usize / 2).max(8) {
        return None;
    }

    let mut features = analyze_rms(&rms)?;
    // 整体能量直接按整首的平均功率算，比包络均值更准确。
    let total_samples = rms.len() * window_samples;
    if total_samples > 0 {
        let rms_total = (sum_sq / total_samples as f64).sqrt() as f32;
        features.energy = (rms_total * 4.5).clamp(0.0, 1.0);
    }
    Some(features)
}

/// 从 RMS 包络计算特征；拆出来便于用合成包络做单元测试。
fn analyze_rms(rms: &[f32]) -> Option<AudioFeatures> {
    if rms.len() < 8 {
        return None;
    }
    let mean = rms.iter().sum::<f32>() / rms.len() as f32;
    let peak = rms.iter().copied().fold(0.0f32, f32::max);

    let mut curve = Vec::with_capacity(CURVE_POINTS);
    let denominator = (rms.len().saturating_sub(1)).max(1) as f32;
    for index in 0..CURVE_POINTS {
        let position = index as f32 / (CURVE_POINTS.saturating_sub(1).max(1)) as f32;
        let sample = if rms.len() == 1 {
            rms[0]
        } else {
            let exact = position * denominator;
            let lo = exact.floor() as usize;
            let hi = (lo + 1).min(rms.len() - 1);
            let k = exact - lo as f32;
            rms[lo] + (rms[hi] - rms[lo]) * k
        };
        let normalized = if peak > 1e-4 { sample / peak } else { 0.0 };
        curve.push(normalized.clamp(0.0, 1.0));
    }

    Some(AudioFeatures {
        bpm: estimate_bpm(rms),
        energy: (mean * 4.5).clamp(0.0, 1.0),
        curve,
    })
}

/// 用起音强度自相关估算 BPM（60~180）。
fn estimate_bpm(rms: &[f32]) -> f32 {
    if rms.len() < 64 {
        return 0.0;
    }
    let onset: Vec<f32> = rms
        .windows(2)
        .map(|pair| (pair[1] - pair[0]).max(0.0))
        .collect();
    if onset.iter().all(|value| *value <= 1e-5) {
        return 0.0;
    }

    let min_lag = ((ENVELOPE_FPS * 60.0 / 180.0).round() as usize).max(1);
    let max_lag = ((ENVELOPE_FPS * 60.0 / 60.0).round() as usize).min(onset.len() / 2);
    if min_lag >= max_lag {
        return 0.0;
    }

    let mut scores = vec![0.0f32; max_lag + 2];
    let mut best_lag = 0usize;
    let mut best_score = 0.0f32;
    for lag in min_lag..=max_lag {
        let mut sum = 0.0f32;
        let mut count = 0usize;
        for index in lag..onset.len() {
            sum += onset[index] * onset[index - lag];
            count += 1;
        }
        if count == 0 {
            continue;
        }
        let score = sum / count as f32;
        // 稍微偏向 90~150 的中速区间，减少半拍 / 双拍误判。
        let bpm = 60.0 * ENVELOPE_FPS / lag as f32;
        let weight = 1.0 + 0.15 * (1.0 - ((bpm - 120.0).abs() / 60.0).min(1.0));
        let weighted = score * weight;
        scores[lag] = weighted;
        if weighted > best_score {
            best_score = weighted;
            best_lag = lag;
        }
    }
    if best_lag == 0 || best_score <= 1e-9 {
        return 0.0;
    }

    // 用左右两个滞后点做抛物线插值，减少整数帧带来的抖动。
    let lag = if best_lag > min_lag && best_lag < max_lag {
        let left = scores[best_lag - 1];
        let center = scores[best_lag];
        let right = scores[best_lag + 1];
        let denominator = left - 2.0 * center + right;
        if denominator.abs() > 1e-9 {
            let delta = 0.5 * (left - right) / denominator;
            best_lag as f32 + delta.clamp(-0.5, 0.5)
        } else {
            best_lag as f32
        }
    } else {
        best_lag as f32
    };

    (60.0 * ENVELOPE_FPS / lag).clamp(60.0, 180.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn click_envelope(bpm: f32, seconds: f32) -> Vec<f32> {
        let frames = (seconds * ENVELOPE_FPS) as usize;
        let period = (60.0 / bpm * ENVELOPE_FPS).round() as usize;
        let mut rms = vec![0.0f32; frames];
        let mut index = 0usize;
        while index < frames {
            rms[index] = 0.9;
            if index + 1 < frames {
                rms[index + 1] = 0.25;
            }
            index += period.max(1);
        }
        rms
    }

    #[test]
    fn estimates_bpm_from_a_click_track() {
        let rms = click_envelope(120.0, 12.0);
        let features = analyze_rms(&rms).expect("features");
        assert!((features.bpm - 120.0).abs() < 6.0, "bpm = {}", features.bpm);
    }

    #[test]
    fn curve_has_fixed_points_and_is_normalized() {
        let rms = click_envelope(100.0, 8.0);
        let features = analyze_rms(&rms).expect("features");
        assert_eq!(features.curve.len(), CURVE_POINTS);
        assert!(features.curve.iter().all(|v| (0.0..=1.0).contains(v)));
        let peak = features.curve.iter().copied().fold(0.0f32, f32::max);
        assert!((peak - 1.0).abs() < 0.01);
        assert!((0.0..=1.0).contains(&features.energy));
    }

    #[test]
    fn silence_has_no_tempo() {
        let features = analyze_rms(&vec![0.0f32; 300]).expect("features");
        assert_eq!(features.bpm, 0.0);
        assert_eq!(features.energy, 0.0);
        assert!(features.curve.iter().all(|value| *value == 0.0));
    }
}
