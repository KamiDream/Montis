//! 曲目能量分析结果的本机缓存（BPM / 能量 / 能量曲线）。
//!
//! 数据写在 `~/.config/melody/analysis.json`，按歌曲 id 索引；
//! 再次播放同一首歌时可以直接拿到曲线，不必重新解码。

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use nm_audio::AudioFeatures;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TrackAnalysis {
    #[serde(default)]
    pub bpm: f32,
    #[serde(default)]
    pub energy: f32,
    #[serde(default)]
    pub curve: Vec<f32>,
}

impl From<AudioFeatures> for TrackAnalysis {
    fn from(features: AudioFeatures) -> Self {
        Self {
            bpm: features.bpm,
            energy: features.energy,
            curve: features.curve,
        }
    }
}

impl TrackAnalysis {
    /// 是否包含可用于智能排序的数据。
    pub fn has_data(&self) -> bool {
        self.bpm > 0.0 || self.energy > 0.0 || !self.curve.is_empty()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AnalysisStore {
    #[serde(default)]
    pub tracks: BTreeMap<u64, TrackAnalysis>,
}

impl AnalysisStore {
    pub fn load(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&text).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let text = serde_json::to_string(self)
            .map_err(|error| format!("序列化能量分析缓存失败：{error}"))?;
        std::fs::write(path, text).map_err(|error| format!("保存能量分析缓存失败：{error}"))
    }

    pub fn get(&self, id: u64) -> Option<&TrackAnalysis> {
        self.tracks.get(&id)
    }

    pub fn insert(&mut self, id: u64, analysis: TrackAnalysis) {
        self.tracks.insert(id, analysis);
    }
}
