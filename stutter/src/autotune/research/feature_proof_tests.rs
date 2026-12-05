use serde_json::{Value, json};

use super::*;

fn verify(
    bytes: &[u8],
    factor: ResearchFactor,
    treatments: &[Treatment],
    processes: &[AttemptProcess],
) -> Result<(), &'static str> {
    super::verify(bytes, ProtonSource::Em, factor, treatments, processes)
}

fn processes() -> Vec<AttemptProcess> {
    (0..4)
        .map(|slot| AttemptProcess {
            slot,
            pid: stutter_core::ids::Pid::new(100 + slot),
            start_ticks: 50 + u64::from(slot),
            uid: 1000,
            started_unix: 1_000,
            completed_unix: 2_000,
        })
        .collect()
}

fn schedule() -> Vec<Treatment> {
    vec![Treatment::Off, Treatment::On, Treatment::On, Treatment::Off]
}

fn witness(module: Option<&str>) -> Value {
    json!({
        "modules": module.into_iter().collect::<Vec<_>>(), "devices": ["/dev/null"], "ancestors": ["steam"],
        "complete": true,
    })
}

fn record(edit: impl FnOnce(&mut Value)) -> Vec<u8> {
    let attempts: Vec<Value> = schedule()
        .iter()
        .enumerate()
        .map(|(slot, treatment)| {
            let on = *treatment == Treatment::On;
            json!({
                "slot": slot, "treatment": treatment, "pid": 100 + slot, "start_ticks": 50 + slot, "uid": 1000,
                "witness": witness(on.then_some("winewayland.drv")),
            })
        })
        .collect();
    let mut value = json!({ "schema": 1, "factor": "wine_wayland", "attempts": attempts });
    edit(&mut value);
    serde_json::to_vec(&value).unwrap()
}

fn check(bytes: &[u8]) -> Result<(), &'static str> {
    verify(
        bytes,
        ResearchFactor::WineWayland,
        &schedule(),
        &processes(),
    )
}

#[test]
fn the_backend_must_be_present_on_every_on_attempt_and_absent_on_every_off_attempt() {
    assert_eq!(check(&record(|_| {})), Ok(()));
    let refused = |edit: &dyn Fn(&mut Value), why: &'static str| {
        assert_eq!(check(&record(edit)), Err(why));
    };
    refused(
        &|v| v["attempts"][1]["witness"] = witness(None),
        "FeatureBackendAbsentWhereOn",
    );
    refused(
        &|v| v["attempts"][0]["witness"] = witness(Some("winewayland.drv")),
        "FeatureBackendPresentWhereOff",
    );
    refused(
        &|v| v["factor"] = "nt_sync".into(),
        "FeatureProofForAnotherFactor",
    );
    refused(
        &|v| {
            v["attempts"].as_array_mut().unwrap().pop();
        },
        "FeatureProofNotEveryAttempt",
    );
    refused(
        &|v| v["attempts"][2]["pid"] = 999.into(),
        "FeatureProofForAnotherProcess",
    );
    refused(
        &|v| v["attempts"][2]["treatment"] = "off".into(),
        "FeatureProofTreatmentMismatch",
    );
    assert_eq!(check(b"{"), Err("FeatureProofUnreadable"));
    // A factor whose backend is not modelled is never proven, whatever the record says.
    assert_eq!(
        verify(
            &record(|_| {}),
            ResearchFactor::Hdr,
            &schedule(),
            &processes()
        ),
        Err("FeatureBackendNotModelled")
    );
    // One treatment only proves nothing about the difference.
    let on_only = vec![Treatment::On; 4];
    let all_on: Vec<Value> = (0..4).map(|s| json!({ "slot": s, "treatment": "on", "pid": 100 + s, "start_ticks": 50 + s, "uid": 1000, "witness": witness(Some("winewayland.drv")) })).collect();
    let bytes =
        serde_json::to_vec(&json!({ "schema": 1, "factor": "wine_wayland", "attempts": all_on }))
            .unwrap();
    assert_eq!(
        verify(&bytes, ResearchFactor::WineWayland, &on_only, &processes()),
        Err("FeatureProofNeedsBothTreatments")
    );
}

#[test]
fn the_witness_is_read_from_the_kernels_view_of_a_real_process() {
    // This very process: it maps its own executable and libc, holds /dev/null open when it opens it, and has
    // ancestors; a process that does not exist cannot be read at all.
    let pid = std::process::id();
    let null = std::fs::File::open("/dev/null").unwrap();
    let witness = observe(pid, &[]).expect("our own process is readable");
    assert!(
        witness.modules.iter().any(|name| name.contains("libc")),
        "{:?}",
        witness.modules.len()
    );
    assert!(witness.devices.contains("/dev/null"));
    assert!(!witness.ancestors.is_empty());
    assert!(!witness.shows(Backend::Module("winewayland.drv")));
    drop(null);
    assert!(observe(u32::MAX - 1, &[]).is_none());
}

fn content_witness(mapped: Option<&str>, on: &str, off: &str) -> Value {
    json!({
        "modules": ["d3d12core.dll"], "devices": [], "ancestors": [], "complete": true,
        "mapped": mapped.map(|hash| json!({ "d3d12core.dll": [hash] })).unwrap_or(json!({})),
        "tool_on_sha256": on, "tool_off_sha256": off,
    })
}

fn content_record(edit: impl FnOnce(&mut Value)) -> Vec<u8> {
    let (on, off) = ("a".repeat(64), "b".repeat(64));
    let attempts: Vec<Value> = schedule()
        .iter()
        .enumerate()
        .map(|(slot, treatment)| {
            let mapped = if *treatment == Treatment::On { &on } else { &off };
            json!({
                "slot": slot, "treatment": treatment, "pid": 100 + slot, "start_ticks": 50 + slot, "uid": 1000,
                "witness": content_witness(Some(mapped), &on, &off),
            })
        })
        .collect();
    let mut value = json!({ "schema": 1, "factor": "vkd3d_low_latency", "attempts": attempts });
    edit(&mut value);
    serde_json::to_vec(&value).unwrap()
}

fn check_content(bytes: &[u8]) -> Result<(), &'static str> {
    verify(
        bytes,
        ResearchFactor::Vkd3dLowLatency,
        &schedule(),
        &processes(),
    )
}

#[test]
fn a_factor_told_apart_by_content_is_proven_by_which_build_the_process_mapped() {
    let (on, off) = ("a".repeat(64), "b".repeat(64));
    assert_eq!(check_content(&content_record(|_| {})), Ok(()));
    let refused = |edit: &dyn Fn(&mut Value), why: &'static str| {
        assert_eq!(check_content(&content_record(edit)), Err(why));
    };
    // An On attempt that mapped the standard build, or an Off attempt that mapped the low-latency one.
    refused(
        &|v| v["attempts"][1]["witness"] = content_witness(Some(&off), &on, &off),
        "FeatureBackendAbsentWhereOn",
    );
    refused(
        &|v| v["attempts"][0]["witness"] = content_witness(Some(&on), &on, &off),
        "FeatureProofOffBuildNotShown",
    );
    // Nothing mapped under the watched name shows neither build: unproven, never assumed to be the baseline.
    refused(
        &|v| v["attempts"][0]["witness"] = content_witness(None, &on, &off),
        "FeatureProofOffBuildNotShown",
    );
    // Both builds mapped is not one build.
    refused(
        &|v| {
            v["attempts"][1]["witness"]["mapped"] =
                json!({ "d3d12core.dll": [on.clone(), off.clone()] })
        },
        "FeatureBackendAbsentWhereOn",
    );
    // The tool's two builds must be known, distinct, and the same on every attempt.
    refused(
        &|v| {
            v["attempts"][2]["witness"]
                .as_object_mut()
                .unwrap()
                .remove("tool_on_sha256");
        },
        "FeatureProofToolBuildsUnknown",
    );
    refused(
        &|v| v["attempts"][2]["witness"]["tool_off_sha256"] = json!("c".repeat(64)),
        "FeatureProofToolBuildsUnknown",
    );
    let same = "a".repeat(64);
    refused(
        &|v| {
            for attempt in v["attempts"].as_array_mut().unwrap() {
                attempt["witness"]["tool_off_sha256"] = json!(same.clone());
            }
        },
        "FeatureProofToolBuildsUnknown",
    );
}

#[test]
fn either_side_of_the_pulse_driver_proves_the_audio_backend_and_its_absence_proves_the_baseline() {
    let witness = |module: Option<&str>| json!({ "modules": module.into_iter().collect::<Vec<_>>(), "devices": [], "ancestors": [], "complete": true });
    let record = |on_module: &str| {
        let attempts: Vec<Value> = schedule()
            .iter()
            .enumerate()
            .map(|(slot, treatment)| {
                let on = *treatment == Treatment::On;
                json!({ "slot": slot, "treatment": treatment, "pid": 100 + slot, "start_ticks": 50 + slot, "uid": 1000,
                        "witness": witness(on.then_some(on_module)) })
            })
            .collect();
        serde_json::to_vec(&json!({ "schema": 1, "factor": "audio_backend", "attempts": attempts }))
            .unwrap()
    };
    for module in ["winepulse.so", "winepulse.drv"] {
        assert_eq!(
            verify(
                &record(module),
                ResearchFactor::AudioBackend,
                &schedule(),
                &processes()
            ),
            Ok(()),
            "{module}"
        );
    }
    // The pipewire driver is the baseline's, not the factor's.
    assert_eq!(
        verify(
            &record("winepipewire.so"),
            ResearchFactor::AudioBackend,
            &schedule(),
            &processes()
        ),
        Err("FeatureBackendAbsentWhereOn")
    );
}

#[test]
fn a_watched_mapped_file_is_hashed_from_the_kernels_view_of_the_process() {
    // This process maps its C library: watching its name hashes the file the kernel shows mapped (the test binary
    // itself is above the size bound a hashed mapping may have).
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
    let path = maps
        .lines()
        .filter_map(|line| line.split_whitespace().nth(5))
        .find(|path| {
            path.rsplit('/')
                .next()
                .is_some_and(|name| name.starts_with("libc.so"))
        })
        .expect("the C library is mapped")
        .to_owned();
    let exe = std::path::PathBuf::from(&path);
    let name = exe
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_ascii_lowercase();
    let witness = observe(std::process::id(), &[name.as_str()]).unwrap();
    let hashes = witness
        .mapped
        .get(&name)
        .expect("the watched name is mapped");
    assert!(hashes.contains(&stutter_core::hash::sha256_hex(
        &std::fs::read(&exe).unwrap()
    )));
    // A name nobody asked to watch is not hashed.
    assert!(observe(std::process::id(), &[]).unwrap().mapped.is_empty());
}

/// What a process did not show proves its absence only from a scan that read it whole: an attempt treated Off whose scan
/// was cut at the bound (or recorded before the scan said so) cannot show the baseline free of the backend. An On attempt's
/// presence is positive evidence and needs no complete scan.
#[test]
fn an_off_attempt_whose_scan_was_not_complete_does_not_show_the_backend_absent() {
    assert_eq!(check(&record(|_| {})), Ok(()));
    let off_slot = schedule()
        .iter()
        .position(|t| *t == Treatment::Off)
        .expect("an off attempt");
    let on_slot = schedule()
        .iter()
        .position(|t| *t == Treatment::On)
        .expect("an on attempt");
    assert_eq!(
        check(&record(
            |v| v["attempts"][off_slot]["witness"]["complete"] = false.into()
        )),
        Err("FeatureProofScanIncomplete")
    );
    // A record from before the field existed reads as incomplete.
    assert_eq!(
        check(&record(|v| {
            v["attempts"][off_slot]["witness"]
                .as_object_mut()
                .unwrap()
                .remove("complete");
        })),
        Err("FeatureProofScanIncomplete")
    );
    // The On attempt shows the backend; its own scan being cut does not change that.
    assert_eq!(
        check(&record(
            |v| v["attempts"][on_slot]["witness"]["complete"] = false.into()
        )),
        Ok(())
    );
}

/// A real scan of a live process says it read the process whole, and a mapped file is hashed only when it is the very
/// inode the maps line names.
#[test]
fn a_real_scan_is_complete_and_a_mapped_file_is_hashed_only_by_its_own_inode() {
    let witness = observe(std::process::id(), &[]).unwrap();
    assert!(witness.complete);
    // A path that leads to some other file than the one mapped has no hash.
    assert_eq!(
        mapped_file_sha256(std::process::id(), "/proc/self/status", "1"),
        None
    );
}

#[test]
fn only_a_factor_with_a_modelled_witness_is_given_attempts() {
    use crate::autotune::research::{ResearchFactor, child_study::plan};
    let mut intent = crate::autotune::research::tests::intent();
    intent.tools.push(crate::autotune::research::ResearchTool {
        source: crate::autotune::research::ProtonSource::ValveStable,
        identity_sha256: "b".repeat(64),
    });
    intent.factors = vec![ResearchFactor::NtSync, ResearchFactor::Hdr];
    let decided: Vec<_> = plan(&intent)
        .unwrap()
        .iter()
        .filter_map(|study| Some((study.stage, unwitnessable(study)?)))
        .collect();
    assert_eq!(
        decided,
        [(
            crate::autotune::research::child_study::Stage::Feature(ResearchFactor::Hdr),
            "BlockedNoFunctionalWitness"
        )]
    );
}

#[test]
fn the_difference_between_treatments_lists_only_what_every_attempt_of_one_and_none_of_the_other_mapped()
 {
    let bytes = record(|value| {
        let attempts = value["attempts"].as_array_mut().unwrap();
        for (slot, attempt) in attempts.iter_mut().enumerate() {
            let on = schedule()[slot] == Treatment::On;
            let mut modules = vec![
                "ntdll.so",
                if on { "winewayland.drv" } else { "winex11.drv" },
            ];
            // Loaded late in one attempt: it tells nothing apart.
            if slot == 1 {
                modules.push("late.dll");
            }
            attempt["witness"]["modules"] = json!(modules);
        }
    });
    let record: Value = serde_json::from_slice(&bytes).unwrap();
    let difference = mapped_difference(&record).unwrap();
    assert_eq!(difference["only_on"], json!(["winewayland.drv"]));
    assert_eq!(difference["only_off"], json!(["winex11.drv"]));
    assert_eq!(difference["varying_within_a_treatment"], 1);
    assert_eq!(difference["every_scan_complete"], true);
    // One treatment alone, or no record at all, describes nothing.
    let mut one_sided = record.clone();
    one_sided["attempts"]
        .as_array_mut()
        .unwrap()
        .retain(|attempt| attempt["treatment"] == json!(Treatment::On));
    assert_eq!(mapped_difference(&one_sided), None);
    assert_eq!(mapped_difference(&json!({})), None);
}

fn replacement_record(edit: impl FnOnce(&mut Value)) -> Vec<u8> {
    let (tool, native) = ("a".repeat(64), "b".repeat(64));
    let attempts: Vec<Value> = schedule()
        .iter()
        .enumerate()
        .map(|(slot, treatment)| {
            // On maps the tool's replacement; Off maps the game's own file of the same name.
            let mapped = if *treatment == Treatment::On { &tool } else { &native };
            json!({
                "slot": slot, "treatment": treatment, "pid": 100 + slot, "start_ticks": 50 + slot, "uid": 1000,
                "witness": {
                    "modules": ["amdxcffx64.dll"], "devices": [], "ancestors": [], "complete": true,
                    "mapped": { "amdxcffx64.dll": [mapped] }, "tool_on_sha256": tool,
                },
            })
        })
        .collect();
    let mut value = json!({ "schema": 1, "factor": "fsr4", "attempts": attempts });
    edit(&mut value);
    serde_json::to_vec(&value).unwrap()
}

#[test]
fn a_replacement_is_shown_by_the_tools_own_copy_and_not_by_a_native_file_of_the_same_name() {
    let check = |bytes: &[u8]| verify(bytes, ResearchFactor::Fsr4, &schedule(), &processes());
    assert_eq!(check(&replacement_record(|_| {})), Ok(()));
    // An On attempt that mapped a file of that name with other content, as the native library is, shows no replacement.
    assert_eq!(
        check(&replacement_record(|v| {
            v["attempts"][1]["witness"]["mapped"] = json!({ "amdxcffx64.dll": ["c".repeat(64)] })
        })),
        Err("FeatureBackendAbsentWhereOn")
    );
    // An Off attempt that mapped the tool's copy is not the baseline.
    assert_eq!(
        check(&replacement_record(|v| {
            v["attempts"][0]["witness"]["mapped"] = json!({ "amdxcffx64.dll": ["a".repeat(64)] })
        })),
        Err("FeatureBackendPresentWhereOff")
    );
    // A tool that ships no such file has no copy to compare: the study is refused, not guessed.
    assert_eq!(
        check(&replacement_record(|v| {
            v["attempts"][2]["witness"]
                .as_object_mut()
                .unwrap()
                .remove("tool_on_sha256");
        })),
        Err("FeatureProofToolBuildsUnknown")
    );
    // A tool whose copy differs between attempts is not one tool.
    assert_eq!(
        check(&replacement_record(|v| {
            v["attempts"][2]["witness"]["tool_on_sha256"] = json!("d".repeat(64))
        })),
        Err("FeatureProofToolBuildsUnknown")
    );
}

#[test]
fn an_em_replacement_receipt_does_not_prove_a_different_source() {
    let bytes = replacement_record(|_| {});
    for (source, expected) in [
        (ProtonSource::Ge, "FeatureProofDynamicUpgradeUnattested"),
        (
            ProtonSource::CachyOs,
            "FeatureProofGameSpecificReplacementUnattested",
        ),
        (
            ProtonSource::CachyOsV3,
            "FeatureProofGameSpecificReplacementUnattested",
        ),
        (ProtonSource::ValveStable, "FeatureBackendNotModelled"),
    ] {
        assert_eq!(
            super::verify(
                &bytes,
                source,
                ResearchFactor::Fsr4,
                &schedule(),
                &processes()
            ),
            Err(expected)
        );
    }
}

#[test]
fn a_source_that_could_never_prove_a_replacement_is_blocked_before_any_attempt() {
    use super::ProtonSource::{CachyOs, CachyOsV3, Em, Ge, ValveStable};
    // The applicable fork family is not blocked; the others say exactly why.
    assert_eq!(source_blocker(Em, ResearchFactor::Fsr4), None);
    assert_eq!(
        source_blocker(Ge, ResearchFactor::Fsr4),
        Some("FeatureProofDynamicUpgradeUnattested")
    );
    for source in [CachyOs, CachyOsV3] {
        assert_eq!(
            source_blocker(source, ResearchFactor::Fsr4),
            Some("FeatureProofGameSpecificReplacementUnattested")
        );
    }
    assert_eq!(
        source_blocker(ValveStable, ResearchFactor::Fsr4),
        Some("FeatureBackendNotModelled")
    );
    // A factor with another kind of backend, or none, is not a replacement question at all.
    for source in [Ge, CachyOs, Em, ValveStable] {
        assert_eq!(source_blocker(source, ResearchFactor::NtSync), None);
        assert_eq!(
            source_blocker(source, ResearchFactor::Vkd3dLowLatency),
            None
        );
        assert_eq!(source_blocker(source, ResearchFactor::AntiLag2), None);
    }
    // `verify` reports the same reason, so selection and proof cannot disagree.
    assert_eq!(
        super::verify(b"", Ge, ResearchFactor::Fsr4, &[], &[]),
        Err("FeatureProofDynamicUpgradeUnattested")
    );
}
