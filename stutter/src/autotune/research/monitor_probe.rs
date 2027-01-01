//! One optional probe of the resident monitor as a study treatment (PLAN CP-OBS-OVERHEAD): the monitor runs on both
//! sides, with the probe set explicitly off or on whatever the preset says, so a side differs from the other in that probe
//! alone. The probe's own events prove it: some on the on side, none on the off side.

use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use super::ResearchFactor;
use crate::{config::model::MonitorConfig, session_events::MonitorEvent};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MonitorProbe {
    GpuSampling,
    DrmFence,
    KmsTiming,
    CpuPerf,
}

/// The probe a study is about and whether the monitor in question has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeArm {
    pub probe: MonitorProbe,
    pub on: bool,
}

/// What the monitor now running was started with; `None` is the session's own configuration.
pub type ArmCell = Arc<Mutex<Option<ProbeArm>>>;

impl MonitorProbe {
    pub(crate) fn of(factor: ResearchFactor) -> Option<Self> {
        match factor {
            ResearchFactor::ObserveGpuSampling => Some(Self::GpuSampling),
            ResearchFactor::ObserveDrmFence => Some(Self::DrmFence),
            ResearchFactor::ObserveKmsTiming => Some(Self::KmsTiming),
            ResearchFactor::ObserveCpuPerf => Some(Self::CpuPerf),
            _ => None,
        }
    }

    pub(crate) fn sees(self, event: &MonitorEvent) -> bool {
        match self {
            Self::GpuSampling => matches!(event, MonitorEvent::GpuEngineSample { .. }),
            Self::DrmFence => matches!(event, MonitorEvent::DrmFenceEvent { .. }),
            Self::KmsTiming => matches!(event, MonitorEvent::KmsFlipEvent { .. }),
            // The counters have no event of their own: they arrive in the interval records of the sampled tasks.
            Self::CpuPerf => matches!(
                event,
                MonitorEvent::Interval { records, .. }
                    if records.iter().any(|record| record.cpu_perf.is_some())
            ),
        }
    }
}

/// The configuration of a monitor started for `arm`.
pub(crate) fn configured(base: &Arc<MonitorConfig>, arm: &ArmCell) -> Arc<MonitorConfig> {
    let arm = *arm
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(ProbeArm { probe, on }) = arm else {
        return base.clone();
    };
    let mut config = MonitorConfig::clone(base);
    match probe {
        MonitorProbe::GpuSampling => config.probes.gpu_engine_sampling = on,
        MonitorProbe::DrmFence => config.probes.drm_fence_latency = on,
        MonitorProbe::KmsTiming => config.probes.kms_timing = on,
        MonitorProbe::CpuPerf => config.probes.cpu_perf = on,
    }
    Arc::new(config)
}
