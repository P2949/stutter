//! PLAN section 3.2, one row per one-factor advanced case, plus the cells the plan marks as needing catalog coverage
//! only. What this build can do for a case is read from its own code (whether a factor's backend has a witness), what
//! happened from the campaign's own feature studies. A row never says a feature works: a qualified feature study's
//! claim stays in that study's own row.

use ResearchFactor as F;
use serde_json::{Value, json};

use crate::autotune::research::{
    ResearchFactor, feature_proof, features, monitor_switch, native_settings,
};

/// `(test ids, the factor a study of this build switches for it)`; `None`: no study of this build runs the case.
const CASES: [(&str, Option<ResearchFactor>); 25] = [
    ("CP-W-GE/CA/C3/EM", Some(F::WineWayland)),
    ("CP-VLL-CA/C3", Some(F::Vkd3dLowLatency)),
    ("CP-NTSYNC-GE/CA/C3/EM", Some(F::NtSync)),
    ("CP-FSR-NATIVE", Some(F::NativeUpscaler)),
    ("CP-FSR-GE", Some(F::Fsr4)),
    ("CP-FSR-CA/C3/EM", Some(F::Fsr4)),
    ("CP-FG-NATIVE", Some(F::NativeFrameGeneration)),
    ("CP-MLFG-EM", Some(F::FrameGeneration)),
    ("CP-AL2", Some(F::AntiLag2)),
    ("CP-GAMESCOPE", Some(F::Gamescope)),
    ("CP-AUDIO-CA/C3", Some(F::AudioBackend)),
    ("CP-EM-INPUT", Some(F::InputBackend)),
    ("CP-EM-WAYLAND-UI", None),
    ("CP-GE-PAD", None),
    ("CP-GE-FULLSCREEN-FSR", None),
    ("CP-AGS-EM", None),
    ("CP-OPTISCALER-CA/C3", None),
    ("CP-HDR/GE-HDRFORCE/EM-HDR", Some(F::Hdr)),
    ("CP-VRR/CAP", None),
    ("CP-OBS-OVERHEAD", Some(F::StutterObservation)),
    ("CP-OBS-OVERHEAD/GPU-SAMPLING", Some(F::ObserveGpuSampling)),
    ("CP-OBS-OVERHEAD/DRM-FENCE", Some(F::ObserveDrmFence)),
    ("CP-OBS-OVERHEAD/KMS-TIMING", Some(F::ObserveKmsTiming)),
    ("CP-OBS-OVERHEAD/PMU", Some(F::ObserveCpuPerf)),
    ("CP-OBS-OVERHEAD/WAYLAND", None),
];

/// Why this build runs no study of a case that has no factor, so that no row is left merely absent.
fn why_no_study(cases: &str) -> &'static str {
    match cases {
        "CP-OBS-OVERHEAD/WAYLAND" => {
            "no producer: the presentation probe reads a cooperative client's log and a native game writes none"
        }
        "CP-EM-WAYLAND-UI" => {
            "no witness: pointer capture, window behaviour and IME need physical observation"
        }
        "CP-GE-PAD" => {
            "MissingInputHardware: needs a matching controller; no hardware is bought for it"
        }
        "CP-GE-FULLSCREEN-FSR" => {
            "no witness that the launch path applies Wine fullscreen FSR to this game"
        }
        "CP-AGS-EM" => {
            "no witness that the game uses a compatible AGS API; the flag alone is not support"
        }
        "CP-OPTISCALER-CA/C3" => {
            "the tool downloads its components into the prefix at launch, so the build under test cannot be frozen"
        }
        "CP-VRR/CAP" => {
            "no software-controllable verified setting; hardware toggles are not forced"
        }
        _ => "no reason recorded",
    }
}

fn has_qualifiable_build(factor: ResearchFactor) -> bool {
    use crate::autotune::research::ProtonSource::{
        CachyOs, CachyOsV3, Em, Ge, ValveExperimental, ValveStable,
    };
    !matches!(
        feature_proof::backend(factor),
        Some(feature_proof::Backend::Replacement { .. })
    ) || [ValveStable, ValveExperimental, CachyOs, CachyOsV3, Ge, Em]
        .into_iter()
        .any(|source| {
            features::factor_env(source, factor, true).is_ok()
                && feature_proof::source_blocker(source, factor).is_none()
        })
}

fn has_switch(factor: ResearchFactor) -> bool {
    features::ALL_SOURCES
        .iter()
        .any(|source| features::factor_env(*source, factor, true).is_ok())
}

/// The plan's own cells that are covered by catalog entry, never by running the game.
const CATALOG_ONLY: [(&str, &str); 5] = [
    (
        "PROTON_DXVK_LOWLATENCY / PROTON_D7VK_DDRAW",
        "needs D3D9/10/11 or DirectDraw; the game is D3D12",
    ),
    (
        "PROTON_DXVK_SAREK",
        "for older GPUs; not a test of this one",
    ),
    ("ZLUDA", "not in these tools"),
    ("NVIDIA-specific options", "the GPU is AMD"),
    (
        "DXVK_NO_HDR",
        "only a negative control for a proven HDR path",
    ),
];

/// The outcomes of the campaign's feature studies of `factor`, each with the build its own report measured.
fn observed(studies: &[&Value], children: &[Value], factor: ResearchFactor) -> Vec<Value> {
    let name = serde_json::to_value(factor).unwrap_or_default();
    let name = name.as_str().unwrap_or_default();
    studies
        .iter()
        .filter(|study| study["stage"]["stage"] == "feature" && study["stage"].get(name).is_some())
        .map(|study| {
            let build = children.iter().find_map(|child| {
                let name = child["study"].as_str()?;
                study["study_sha256"]
                    .as_str()?
                    .starts_with(name)
                    .then(|| child["report"]["control"].as_str())
                    .flatten()
                    .filter(|source| {
                        ["valve_stable", "valve_experimental", "cachy_os", "cachy_os_v3", "ge", "em"]
                            .contains(source)
                    })
                    .map(|source| json!(source))
            });
            json!({
                "build": build,
                "study_sha256": study["study_sha256"],
                "result": study["result"],
                "reason": study.get("reason").filter(|reason| !reason.is_null() && !reason.as_str().is_some_and(str::is_empty)).map(|_| "EvidenceUnavailable"),
            })
        })
        .collect()
}

/// Which builds the case applies to, which a study of this campaign measured and which none did: a study of one build
/// says nothing about the others.
fn builds(factor: ResearchFactor, campaign: &[Value]) -> (Vec<Value>, Vec<Value>) {
    let applicable: Vec<Value> = features::ALL_SOURCES
        .iter()
        .filter(|source| features::factor_env(**source, factor, true).is_ok())
        .filter_map(|source| serde_json::to_value(source).ok())
        .collect();
    applicable
        .into_iter()
        .partition(|build| campaign.iter().any(|study| study["build"] == *build))
}

pub(crate) fn matrix(studies: &[&Value], response: &Value) -> Value {
    let children = response["child_reports"]["children"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let rows: Vec<Value> = CASES
        .iter()
        .map(|&(cases, factor)| {
            let capability = match factor {
                None => "NoStudyInThisBuild",
                // Proven by the settings file of each side and the game's own report, not by a mapped backend.
                Some(factor) if native_settings::is_native(factor) => "StudyWithGameReport",
                Some(factor) if monitor_switch::monitors(factor) => "StudyWithMonitorRecord",
                Some(factor) if feature_proof::backend(factor).is_none() => {
                    "BlockedNoFunctionalWitness"
                }
                // A witness without a switch makes no study: Gamescope wraps the launch.
                Some(factor) if !has_switch(factor) => "BlockedNoSwitch",
                // A witness exists, but no build both takes the switch and can prove what it did.
                Some(factor) if !has_qualifiable_build(factor) => "BlockedNoQualifiableBuild",
                Some(_) => "StudyWithBackendWitness",
            };
            let campaign = factor
                .map(|factor| observed(studies, children, factor))
                .unwrap_or_default();
            let (studied, unstudied) = factor
                .map(|factor| builds(factor, &campaign))
                .unwrap_or_default();
            json!({
                "builds_studied": studied,
                "builds_not_studied": unstudied,
                "cases": cases,
                "factor": factor,
                "capability": capability,
                "why": factor.is_none().then(|| why_no_study(cases)),
                // Empty: this campaign planned no study of the case, which is not a result.
                "campaign_studies": campaign,
            })
        })
        .collect();
    json!({
        "rows": rows,
        "catalog_only": CATALOG_ONLY
            .iter()
            .map(|(cell, why)| json!({ "cell": cell, "disposition": "NotApplicable", "why": why }))
            .collect::<Vec<_>>(),
        "note": "a study switches one factor on one Proton build: a row naming several builds is covered only for the build the study ran; a backend witness shows the backend in use, not that the feature works or helps",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autotune::research::child_study::Stage;

    #[test]
    fn each_case_says_what_this_build_can_do_and_only_its_own_factors_studies() {
        let study = json!({
            "stage": serde_json::to_value(Stage::Feature(F::NtSync)).unwrap(),
            "study_sha256": "abc", "result": "unqualified", "reason": "FeatureActivationUnproven",
        });
        let child = json!({ "study": "abc", "report": { "control": "ge" } });
        let matrix = matrix(
            &[&study],
            &json!({ "child_reports": { "children": [child] } }),
        );
        let row = |cases: &str| {
            matrix["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["cases"] == cases)
                .unwrap()
                .clone()
        };
        // GE takes the FSR4 switch but cannot prove the upgrade; the others take no switch.
        assert_eq!(row("CP-FSR-GE")["capability"], "BlockedNoQualifiableBuild");
        assert_eq!(row("CP-GAMESCOPE")["capability"], "BlockedNoSwitch");
        let ntsync = row("CP-NTSYNC-GE/CA/C3/EM");
        assert_eq!(ntsync["capability"], "StudyWithBackendWitness");
        assert_eq!(
            ntsync["campaign_studies"][0]["result"], "unqualified",
            "{ntsync}"
        );
        // One build studied; the others the case applies to are named as not studied.
        assert_eq!(ntsync["builds_studied"], json!(["ge"]));
        assert!(
            ntsync["builds_not_studied"]
                .as_array()
                .is_some_and(|rest| !rest.is_empty() && !rest.contains(&json!("ge"))),
            "{ntsync}"
        );
        assert_eq!(row("CP-W-GE/CA/C3/EM")["campaign_studies"], json!([]));
        assert_eq!(row("CP-AL2")["capability"], "BlockedNoFunctionalWitness");
        assert_eq!(row("CP-FSR-NATIVE")["capability"], "StudyWithGameReport");
        // Every case without a study says why.
        for row in matrix["rows"].as_array().unwrap() {
            if row["capability"] == "NoStudyInThisBuild" {
                assert_ne!(row["why"], "no reason recorded", "{row}");
                assert!(row["why"].is_string(), "{row}");
            }
        }
        assert_eq!(matrix["rows"].as_array().unwrap().len(), 25);
        assert_eq!(
            row("CP-OBS-OVERHEAD/DRM-FENCE")["capability"],
            "StudyWithMonitorRecord"
        );
    }

    /// Per-source outcomes for the FSR4 replacement factor: each source is blocked for its own named reason, and a factor
    /// no source can prove is reported as having no qualifiable build rather than as studied (Q-07).
    #[test]
    fn every_source_has_its_own_reason_for_the_fsr4_replacement_and_none_qualifies() {
        use crate::autotune::research::ProtonSource::{
            CachyOs, CachyOsV3, Em, Ge, ValveExperimental, ValveStable,
        };
        let reason = |source| feature_proof::source_blocker(source, F::Fsr4);
        assert_eq!(reason(Ge), Some("FeatureProofDynamicUpgradeUnattested"));
        assert_eq!(
            reason(CachyOs),
            Some("FeatureProofGameSpecificReplacementUnattested")
        );
        assert_eq!(
            reason(CachyOsV3),
            Some("FeatureProofGameSpecificReplacementUnattested")
        );
        for source in [ValveStable, ValveExperimental] {
            assert_eq!(
                reason(source),
                Some("FeatureBackendNotModelled"),
                "{source:?}"
            );
        }
        // EM ships the replacement, so the backend does not block it, but it takes no environment switch, so it cannot be
        // studied either: the applicable source and the studiable source are different questions.
        assert_eq!(reason(Em), None);
        assert!(feature_proof::replacement_build(Em, F::Fsr4).is_some());
        assert!(features::factor_env(Em, F::Fsr4, true).is_err());
        assert!(!has_qualifiable_build(F::Fsr4));
    }
}
