//! The typed raw evidence of one launch: the game's own benchmark summary.

use serde::Deserialize;

#[derive(Deserialize)]
pub(super) struct SummaryFile {
    #[serde(rename = "RootType")]
    pub(super) root_type: String,
    #[serde(rename = "Data")]
    pub(super) data: SummaryData,
}

#[derive(Deserialize)]
pub(super) struct SummaryData {
    #[serde(rename = "gameVersion")]
    pub(super) game_version: String,
    #[serde(rename = "gpuName")]
    pub(super) gpu_name: String,
    #[serde(rename = "renderWidth")]
    pub(super) width: u32,
    #[serde(rename = "renderHeight")]
    pub(super) height: u32,
    #[serde(rename = "averageFps")]
    pub(super) average_fps: f64,
    #[serde(rename = "minFps")]
    pub(super) min_fps: f64,
    #[serde(rename = "maxFps")]
    pub(super) max_fps: f64,
    pub(super) time: f64,
    #[serde(rename = "frameNumber")]
    pub(super) frames: u64,
}
