use super::*;
use crate::autotune::research::gpu_qualification::RunRecord;

fn run(stratum: &str) -> RunRecord {
    RunRecord {
        id: "r0".into(),
        stratum: stratum.into(),
        boot_id: "255a1b3b-5f48-4bcb-b296-8a1ba23e2583".into(),
        started_unix: 1_000,
        ended_unix: 1_900,
        clean: true,
        evidence_file: "run-0.json".into(),
        evidence_sha256: String::new(),
        facts: None,
    }
}

fn facts() -> RunFacts {
    RunFacts {
        config_pre: "fp".into(),
        config_post: "fp".into(),
        exposure: Exposure {
            first_sample_unix: 1_010,
            last_sample_unix: 1_850,
            samples: 800,
            largest_gap_seconds: 2,
        },
        journal_boot_id: "255a1b3b-5f48-4bcb-b296-8a1ba23e2583".into(),
        restore_readback_equal: true,
    }
}

fn receipt_with(run: RunRecord) -> Receipt {
    use crate::autotune::research::gpu_qualification::tests as fixtures;
    let fx = fixtures::fixture();
    let mut receipt = fixtures::receipt_at(&fx, &fixtures::summary(60.0, 58.0), 2_000_000);
    receipt.config_fingerprint = "fp".into();
    receipt.runs = vec![run];
    receipt
}

/// A legacy run (no facts) is accepted until the requirement is switched on; a run that carries facts is held to them.
#[test]
fn a_run_with_facts_must_show_one_configuration_one_boot_a_continuous_exposure_and_an_equal_readback()
 {
    let mut legacy = run("native-benchmark");
    assert_eq!(check(&receipt_with(legacy.clone()), false), Ok(None));
    assert!(check(&receipt_with(legacy.clone()), true).is_err());

    legacy.stratum = CONTINUOUS_STRATUM.into();
    legacy.facts = Some(facts());
    assert_eq!(check(&receipt_with(legacy.clone()), true), Ok(Some(840)));

    let with = |change: &dyn Fn(&mut RunFacts)| {
        let mut r = legacy.clone();
        change(r.facts.as_mut().unwrap());
        check(&receipt_with(r), true)
    };
    assert!(with(&|f| f.config_post = "other".into()).is_err());
    assert!(with(&|f| f.journal_boot_id = "boot-b".into()).is_err());
    assert!(with(&|f| f.restore_readback_equal = false).is_err());
    assert!(with(&|f| f.exposure.largest_gap_seconds = MAX_EXPOSURE_GAP_SECONDS + 1).is_err());
    assert!(with(&|f| f.exposure.samples = 1).is_err());
    assert!(with(&|f| f.exposure.last_sample_unix = 2_000).is_err());
    assert!(with(&|f| f.exposure.first_sample_unix = 900).is_err());
}

/// Two samples hundreds of seconds apart cannot have a two-second largest gap: the summary contradicts itself and
/// proves no exposure, however plausible each field is alone (A47-02).
#[test]
fn an_exposure_whose_sample_count_cannot_span_its_interval_proves_nothing() {
    let mut r = run(CONTINUOUS_STRATUM);
    let mut f = facts();
    f.exposure.samples = 2;
    f.exposure.largest_gap_seconds = 2;
    r.facts = Some(f.clone());
    assert!(check(&receipt_with(r.clone()), true).is_err());
    // The same two samples are honest only when the claimed gap is the whole span, which is no continuous exposure.
    f.exposure.largest_gap_seconds = 840;
    r.facts = Some(f);
    assert!(check(&receipt_with(r.clone()), true).is_err());
    // Enough samples at the allowed gap do span it: 840 s at 5 s needs 168 intervals.
    let mut ok = facts();
    ok.exposure.samples = 169;
    ok.exposure.largest_gap_seconds = 5;
    r.facts = Some(ok.clone());
    assert_eq!(check(&receipt_with(r.clone()), true), Ok(Some(840)));
    ok.exposure.samples = 100;
    r.facts = Some(ok);
    assert!(check(&receipt_with(r), true).is_err());
}

/// A receipt whose continuous-stratum runs carry no facts derives no typed exposure, so the old reconstruction stands
/// alone; one that carries them reports the longest it derived, which then caps long-session admission.
#[test]
fn only_a_continuous_run_with_facts_reports_a_typed_exposure() {
    let mut other = run("native-benchmark");
    other.facts = Some(facts());
    assert_eq!(check(&receipt_with(other), true), Ok(None));
    let mut continuous = run(CONTINUOUS_STRATUM);
    continuous.facts = Some(facts());
    assert_eq!(check(&receipt_with(continuous), true), Ok(Some(840)));
}
