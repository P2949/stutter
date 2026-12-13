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

#[test]
fn a_long_session_needs_proven_uninterrupted_exposure_and_grows_by_at_most_double() {
    let fx = fixture();
    let long = |sealed: &Receipt, seconds: u32| {
        let mut wanted = envelope();
        wanted.long_session = true;
        wanted.max_attempt_seconds = seconds;
        verify_with(&fx, sealed, Some(&wanted), quiet)
    };
    // Five short benchmarks sum to more than five minutes but never to one continuous exposure.
    assert_eq!(long(&receipt(&fx), 1_200), Status::OutsideEnvelope);
    // A run labelled continuous whose measured render does not fill its window is not one either.
    let hollow = receipt_with_exposure(&fx, 100.0, 700, CONTINUOUS_STRATUM);
    assert_eq!(long(&hollow, 200), Status::OutsideEnvelope);
    // A genuine ten-minute uninterrupted exposure authorizes a twenty-minute session, and no more.
    let proven = receipt_with_exposure(&fx, 600.0, 700, CONTINUOUS_STRATUM);
    assert_eq!(long(&proven, 1_200), Status::Qualified);
    assert_eq!(long(&proven, 1_201), Status::OutsideEnvelope);
    assert_eq!(long(&proven, 0), Status::OutsideEnvelope);
    // The same exposure labelled as an ordinary benchmark proves nothing about a long session.
    let mislabelled = receipt_with_exposure(&fx, 600.0, 700, "native-benchmark");
    assert_eq!(long(&mislabelled, 1_200), Status::OutsideEnvelope);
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
