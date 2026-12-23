use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::{input::OnlineDataQualityInput, policy::OnlineDataQualityPolicy};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum OnlineDataQuality {
    High,
    Medium { reasons: Vec<QualityReason> },
    Low { reasons: Vec<QualityReason> },
}

/// One finding about the data: what kind it is, and the measured detail for a person.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct QualityReason {
    pub code: OnlineDataQualityReasonCode,
    pub text: String,
}

impl QualityReason {
    pub fn new(code: OnlineDataQualityReasonCode, text: impl Into<String>) -> Self {
        Self {
            code,
            text: text.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum OnlineDataQualityReasonCode {
    InsufficientSamples,
    TargetMissing,
    FocusLowConfidence,
    DropCountersHigh,
    WorkloadChanged,
    ThermalDegraded,
    FrameDataInvalid,
    FrameCountMismatch,
    MeasurementUncertain,
}

impl OnlineDataQualityReasonCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InsufficientSamples => "insufficient_samples",
            Self::TargetMissing => "target_missing",
            Self::FocusLowConfidence => "focus_low_confidence",
            Self::DropCountersHigh => "drop_counters_high",
            Self::WorkloadChanged => "workload_changed",
            Self::ThermalDegraded => "thermal_degraded",
            Self::FrameDataInvalid => "frame_data_invalid",
            Self::FrameCountMismatch => "frame_count_mismatch",
            Self::MeasurementUncertain => "measurement_uncertain",
        }
    }
}

impl OnlineDataQuality {
    pub fn reasons(&self) -> &[QualityReason] {
        match self {
            Self::High => &[],
            Self::Medium { reasons } | Self::Low { reasons } => reasons,
        }
    }

    /// Every reason's text, for a message.
    pub fn reason_text(&self) -> String {
        let texts: Vec<&str> = self.reasons().iter().map(|r| r.text.as_str()).collect();
        texts.join("; ")
    }

    pub fn is_high(&self) -> bool {
        matches!(self, Self::High)
    }

    pub fn is_medium(&self) -> bool {
        matches!(self, Self::Medium { .. })
    }

    pub fn is_low(&self) -> bool {
        matches!(self, Self::Low { .. })
    }

    pub fn blocks_action(&self) -> bool {
        self.is_low()
    }

    pub fn reason_codes(&self) -> Vec<OnlineDataQualityReasonCode> {
        self.reasons()
            .iter()
            .map(|reason| reason.code)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub fn reason_code_strings(&self) -> Vec<String> {
        self.reason_codes()
            .into_iter()
            .map(|code| code.as_str().to_owned())
            .collect()
    }

    pub fn primary_reason_code(&self) -> Option<OnlineDataQualityReasonCode> {
        self.reasons().first().map(|reason| reason.code)
    }

    pub fn evaluate(input: OnlineDataQualityInput<'_>) -> Self {
        input.evaluate_with_policy(&OnlineDataQualityPolicy::default())
    }
}

impl Default for OnlineDataQuality {
    fn default() -> Self {
        Self::Low {
            reasons: vec![QualityReason::new(
                OnlineDataQualityReasonCode::MeasurementUncertain,
                "no online data has been evaluated",
            )],
        }
    }
}
