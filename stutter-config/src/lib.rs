#![forbid(unsafe_code)]

//! Canonical configuration model and validation for the `stutter` workspace.
//!
//! This crate owns the authoritative configuration types and pure validation
//! logic. Runtime checks that require OS probing, eBPF availability, or
//! kernel feature detection remain in the main `stutter` crate.
//!
//! This crate must remain independent from the main `stutter` application crate.

pub mod config_model;
pub mod effective;
pub mod error;
pub mod monitor_layer;
pub mod schema;
pub mod source;
pub mod types;
pub mod validation;

pub use config_model::{
    AlertConfig, CpuPerfConfig, DEFAULT_DESKTOP_ALERT_TIMEOUT_MS, DEFAULT_FOREGROUND_POLL_MS,
    DEFAULT_LIVE_DIAGNOSIS_CLUSTER_WINDOW_MS, DEFAULT_MANGOHUD_ALIGNMENT_POLL_MS,
    DEFAULT_MANGOHUD_TAIL_IDLE_SLEEP_MS, DiagnosisConfig, DisplayPathConfig, DmaBufConfig,
    DrmFenceConfig, EbpfSizingConfig, FocusConfig, HwmonConfig, KmsTimingConfig, MangoHudConfig,
    MonitorConfig, OutputConfig, ProbeConfig, RecordingConfig, RecordingRetentionConfig,
    RemoteConfig, RuntimeSlicesConfig, SafetyConfig, StreamConfig, TargetConfig, TimingConfig,
    UiConfig, WatchConfig, WaylandPresentationConfig,
};
pub use error::ConfigError;
pub use types::{
    CsvStreamTarget, FocusSource, ForegroundSource, TARGET_PIDS_MAX, WaylandPresentationSource,
};
pub use validation::{validate_static_config, validate_target_max_tasks};
