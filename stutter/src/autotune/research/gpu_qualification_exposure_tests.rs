use super::*;

/// A fixture receipt whose last run is one uninterrupted exposure of `seconds` of measured render in a window of
/// `window` seconds, in the given stratum.
fn receipt_with_exposure(fx: &Fixture, seconds: f64, window: u64, stratum: &str) -> Receipt {
    let mut sealed = receipt(fx);
    let last = sealed.runs.len() - 1;
    let mut run = run_record(fx, last, &summary(seconds, 58.0), NOW);
    run.ended_unix = run.started_unix + window;
    run.stratum = stratum.into();
    sealed.runs[last] = run;
    sealed.seal()
}

#[test]
fn a_hard_deadline_is_a_bound_and_not_a_claim_of_measured_exposure() {
    let fx = fixture();
    let sealed = receipt(&fx);
    let deadline = |seconds: u32| {
        let mut wanted = envelope();
        wanted.max_attempt_seconds = seconds;
        verify_with(&fx, &sealed, Some(&wanted), quiet)
    };
    // The receipt's runs are 90 s windows; an ordinary 600 s deadline is still a covered short attempt.
    assert_eq!(deadline(600), Status::Qualified);
    assert_eq!(deadline(SHORT_DEADLINE_MAX_SECONDS), Status::Qualified);
    assert_eq!(
        deadline(SHORT_DEADLINE_MAX_SECONDS + 1),
        Status::OutsideEnvelope
    );
    assert_eq!(deadline(0), Status::OutsideEnvelope);
}

/// A legacy receipt is preliminary evidence: whatever its summaries and labels say, no run in it was watched, so it
/// authorizes no long session (A48-03). The witnessed path is tested with the producer.
#[test]
fn a_legacy_receipt_never_authorizes_a_long_session() {
    let fx = fixture();
    let mut wanted = envelope();
    wanted.long_session = true;
    wanted.max_attempt_seconds = 200;
    // One at a time: both write the same evidence files.
    let refused = |sealed: &Receipt| verify_with(&fx, sealed, Some(&wanted), quiet);
    assert_eq!(refused(&receipt(&fx)), Status::OutsideEnvelope);
    let labelled = receipt_with_exposure(&fx, 600.0, 700, CONTINUOUS_STRATUM);
    assert_eq!(refused(&labelled), Status::OutsideEnvelope);
}

#[test]
fn an_authorized_tool_outside_the_measured_source_is_admitted_by_the_configuration_qualification() {
    let fx = fixture();
    let sealed = receipt(&fx);
    let mut wanted = envelope();
    wanted.proton_sources = vec!["proton-em-11".into()];
    assert_eq!(
        verify_with(&fx, &sealed, Some(&wanted), quiet),
        Status::Qualified
    );
}

/// A45-04: one raw capture cannot stand behind several runs, however the receipt labels them; distinct captures that
/// happen to measure alike are real data and still qualify.
#[test]
fn one_raw_capture_claimed_by_two_runs_is_not_two_runs() {
    let fx = fixture();
    let mut sealed = receipt(&fx);
    assert_eq!(
        verify_with(&fx, &sealed, Some(&envelope()), quiet),
        Status::Qualified
    );
    sealed.runs[1].evidence_file = sealed.runs[0].evidence_file.clone();
    sealed.runs[1].evidence_sha256 = sealed.runs[0].evidence_sha256.clone();
    let sealed = sealed.seal();
    assert_ne!(
        verify_with(&fx, &sealed, Some(&envelope()), quiet),
        Status::Qualified
    );
}
