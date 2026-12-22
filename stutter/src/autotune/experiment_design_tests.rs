use super::*;
use crate::autotune::statistics::{
    bonferroni_confidence, paired_interval, student_t_cdf, t_quantile,
};

fn design(stopping: StoppingRule) -> ExperimentDesign {
    ExperimentDesign {
        schema_version: EXPERIMENT_SCHEMA_VERSION,
        objective: "GameRunnableLatency".into(),
        metric: "runnable_p99_ms".into(),
        unit: "ms".into(),
        candidate: "cpu_affinity_profile".into(),
        context_fingerprint: "ctx".into(),
        min_effect_percent: 10.0,
        equivalence_margin_percent: 3.0,
        seed: 42,
        block_ids: (0..40).map(|index| format!("block-{index}")).collect(),
        stopping,
        warmup_seconds: 5,
        washout_seconds: 5,
    }
}

fn fixed() -> ExperimentDesign {
    design(StoppingRule::FixedN {
        blocks: 8,
        confidence: 0.95,
    })
}

fn sequential() -> ExperimentDesign {
    design(StoppingRule::Sequential {
        looks: 4,
        blocks_per_look: 4,
        alpha: 0.05,
    })
}

#[test]
fn the_t_quantile_matches_published_values() {
    for (df, expected) in [(1.0, 12.706), (5.0, 2.5706), (10.0, 2.2281), (30.0, 2.0423)] {
        let value = t_quantile(0.975, df).unwrap();
        assert!((value - expected).abs() < 2e-3, "df {df}: {value}");
    }
    assert!((student_t_cdf(0.0, 7.0) - 0.5).abs() < 1e-9);
    assert!((student_t_cdf(1.3, 9.0) + student_t_cdf(-1.3, 9.0) - 1.0).abs() < 1e-9);
    assert!(t_quantile(1.0, 5.0).is_none() && t_quantile(0.5, 0.5).is_none());
}

#[test]
fn the_interval_of_a_known_sample_and_its_refusals() {
    let interval = paired_interval(&[1.0, 2.0, 3.0, 4.0, 5.0], 0.95).unwrap();
    assert!((interval.mean - 3.0).abs() < 1e-12);
    assert!((interval.low - 1.037).abs() < 5e-3 && (interval.high - 4.963).abs() < 5e-3);
    assert!(paired_interval(&[1.0], 0.95).is_none());
    assert!(paired_interval(&[1.0, f64::NAN], 0.95).is_none());
    assert_eq!(bonferroni_confidence(0.05, 5), Some(0.99));
    assert!(bonferroni_confidence(0.05, 0).is_none());
}

#[test]
fn a_design_is_validated_before_any_measurement() {
    assert_eq!(fixed().validate(), Ok(()));
    assert_eq!(sequential().validate(), Ok(()));
    let mut vague = fixed();
    vague.min_effect_percent = 2.0;
    assert_eq!(vague.validate(), Err(DesignError::EffectNotAboveMargin));
    let mut single_look = design(StoppingRule::Sequential {
        looks: 1,
        blocks_per_look: 4,
        alpha: 0.05,
    });
    assert_eq!(single_look.validate(), Err(DesignError::BadStoppingRule));
    single_look.stopping = StoppingRule::FixedN {
        blocks: 1,
        confidence: 0.95,
    };
    assert_eq!(single_look.validate(), Err(DesignError::TooFewBlocks));
    let mut duplicate = fixed();
    duplicate.block_ids[1] = "block-0".into();
    assert_eq!(duplicate.validate(), Err(DesignError::DuplicateBlockId));
    let mut short = fixed();
    short.block_ids.truncate(3);
    assert_eq!(
        short.validate(),
        Err(DesignError::BlockIdsDoNotCoverThePlan)
    );
    assert_ne!(
        fixed().digest(),
        design(StoppingRule::FixedN {
            blocks: 9,
            confidence: 0.95
        })
        .digest()
    );
}

#[test]
fn a_fixed_design_is_analysed_once_at_its_planned_size_and_never_early() {
    let design = fixed();
    let gains = [14.0, 15.0, 13.0, 16.0, 14.5, 15.5, 13.5, 14.2];
    assert_eq!(
        design.analyse(&gains[..5], 1, false),
        Err(AnalysisRefused::EarlyLookAtFixedN)
    );
    assert_eq!(
        design.analyse(&gains, 2, false),
        Err(AnalysisRefused::EarlyLookAtFixedN)
    );
    let analysis = design.analyse(&gains, 1, false).unwrap();
    assert_eq!(analysis.decision, Decision::Beneficial);
    // The same blocks from a drifted scenario are invalid, not a result.
    assert_eq!(
        design.analyse(&gains, 1, true).unwrap().decision,
        Decision::InvalidExperiment
    );
}

#[test]
fn outcomes_are_distinct_beneficial_equivalent_harmful_uncertain() {
    let design = fixed();
    let around =
        |center: f64| -> Vec<f64> { (0..8).map(|i| center + (i as f64 - 3.5) * 0.2).collect() };
    assert_eq!(
        design.analyse(&around(15.0), 1, false).unwrap().decision,
        Decision::Beneficial
    );
    assert_eq!(
        design.analyse(&around(0.0), 1, false).unwrap().decision,
        Decision::Equivalent
    );
    assert_eq!(
        design.analyse(&around(-12.0), 1, false).unwrap().decision,
        Decision::Harmful
    );
    let noisy = [30.0, -10.0, 25.0, -5.0, 28.0, -8.0, 22.0, 1.0];
    assert_eq!(
        design.analyse(&noisy, 1, false).unwrap().decision,
        Decision::Uncertain
    );
}

#[test]
fn a_sequential_design_pays_for_every_look_and_refuses_extra_ones() {
    let design = sequential();
    let gains: Vec<f64> = (0..16).map(|i| 14.0 + f64::from(i % 4) * 0.5).collect();
    let first = design.analyse(&gains[..4], 1, false).unwrap();
    assert!(
        (first.confidence - 0.9875).abs() < 1e-12,
        "per-look confidence is 1 - alpha/looks"
    );
    assert_eq!(first.blocks, 4);
    assert_eq!(
        design.analyse(&gains, 5, false),
        Err(AnalysisRefused::LooksExhausted)
    );
    assert_eq!(
        design.analyse(&gains[..3], 1, false),
        Err(AnalysisRefused::TooFewBlocks)
    );
    let last = design.analyse(&gains, 4, false).unwrap();
    assert_eq!(last.blocks, 16);
    assert_eq!(last.decision, Decision::Beneficial);
}

/// Deterministic standard-normal draws (xorshift64* and Box-Muller).
struct Normal(u64);

impl Normal {
    fn uniform(&mut self) -> f64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
    }

    fn draw(&mut self) -> f64 {
        let (a, b) = (self.uniform().max(1e-12), self.uniform());
        (-2.0 * a.ln()).sqrt() * (2.0 * std::f64::consts::PI * b).cos()
    }
}

#[test]
fn repeated_unadjusted_peeking_manufactures_significance_and_the_adjusted_design_does_not() {
    // No real effect at all: every block improvement is noise around zero.
    let mut rng = Normal(0x9E37_79B9_7F4A_7C15);
    let (trials, looks, per_look) = (4000, 5, 4);
    let (mut peeking, mut adjusted) = (0, 0);
    let adjusted_confidence = bonferroni_confidence(0.05, looks).unwrap();
    for _ in 0..trials {
        let blocks: Vec<f64> = (0..looks * per_look).map(|_| rng.draw() * 8.0).collect();
        let mut peeked = false;
        let mut paid = false;
        for look in 1..=looks as usize {
            let seen = &blocks[..look * per_look as usize];
            // A naive analyst stops the first time the unadjusted 95% interval excludes zero.
            let naive = paired_interval(seen, 0.95).unwrap();
            peeked |= naive.low > 0.0 || naive.high < 0.0;
            let careful = paired_interval(seen, adjusted_confidence).unwrap();
            paid |= careful.low > 0.0 || careful.high < 0.0;
        }
        peeking += usize::from(peeked);
        adjusted += usize::from(paid);
    }
    let (peeking_rate, adjusted_rate) = (
        peeking as f64 / trials as f64,
        adjusted as f64 / trials as f64,
    );
    assert!(
        peeking_rate > 0.10,
        "unadjusted peeking should well exceed 5 percent: {peeking_rate}"
    );
    assert!(
        adjusted_rate < 0.06,
        "the adjusted design must hold its 5 percent budget: {adjusted_rate}"
    );
}

/// Runs a sequential design the way an honest experiment would: analyse at each look in order and
/// stop at the first look that decides.
fn honest_run(design: &ExperimentDesign, gains: &[f64]) -> ExperimentEvidence {
    let looks = match design.stopping {
        StoppingRule::Sequential { looks, .. } => looks,
        StoppingRule::FixedN { .. } => 1,
    };
    let mut analyses = Vec::new();
    for look in 1..=looks {
        let analysis = design.analyse(gains, look, false).unwrap();
        let decided = analysis.decision != Decision::Uncertain;
        analyses.push(analysis);
        if decided {
            break;
        }
    }
    let decision = analyses.last().unwrap().decision;
    ExperimentEvidence {
        design_digest: design.digest(),
        analyses,
        decision,
        overhead_note: "none measured".into(),
    }
}

/// Four noisy early blocks, then steady large gains: the first look cannot decide.
fn late_gains() -> Vec<f64> {
    let mut gains = vec![14.0, 2.0, 16.0, 3.0];
    gains.extend((0..12).map(|i| 14.0 + f64::from(i % 4) * 0.5));
    gains
}

#[test]
fn evidence_must_name_the_exact_design_and_never_exceed_its_looks() {
    let design = sequential();
    let evidence = honest_run(&design, &late_gains());
    assert!(
        evidence.analyses.len() >= 2,
        "the first look must not decide"
    );
    assert!(evidence.consistent_with(&design));
    let mut other = design.clone();
    other.min_effect_percent = 9.0;
    assert!(
        !evidence.consistent_with(&other),
        "a changed threshold is a different design"
    );
    let mut too_many = evidence.clone();
    too_many.analyses = vec![evidence.analyses[0].clone(); 5];
    assert!(!too_many.consistent_with(&design));
    let mut wrong_decision = evidence;
    wrong_decision.decision = Decision::Harmful;
    assert!(!wrong_decision.consistent_with(&design));
}

#[test]
fn a_matching_digest_with_forged_analyses_is_not_verified_evidence() {
    let design = sequential();
    let honest = honest_run(&design, &late_gains());
    assert!(honest.consistent_with(&design));

    // Skipping the early looks: only the deciding look is shown.
    let mut skipped = honest.clone();
    skipped.analyses = vec![honest.analyses.last().unwrap().clone()];
    assert!(
        !skipped.consistent_with(&design),
        "look numbers must run 1, 2, ..."
    );

    // A decision that the recorded interval does not support.
    let mut forged = honest.clone();
    let last = forged.analyses.last_mut().unwrap();
    last.decision = Decision::Beneficial;
    last.interval = (-5.0, 0.0, 5.0);
    forged.decision = Decision::Beneficial;
    assert!(
        !forged.consistent_with(&design),
        "Beneficial needs the interval to clear the effect"
    );

    // An early look that already decided cannot be followed by more looks.
    let mut continued = honest.clone();
    let mut extra = honest.analyses.last().unwrap().clone();
    extra.look += 1;
    continued.analyses.push(extra);
    assert!(!continued.consistent_with(&design));

    // The wrong block count or confidence for its look.
    let mut blocks = honest.clone();
    blocks.analyses.last_mut().unwrap().blocks += 1;
    assert!(!blocks.consistent_with(&design));
    let mut confidence = honest.clone();
    confidence.analyses.last_mut().unwrap().confidence = 0.5;
    assert!(!confidence.consistent_with(&design));

    // A non-finite or reversed interval.
    let mut nan = honest.clone();
    nan.analyses.last_mut().unwrap().interval = (f64::NAN, 1.0, 2.0);
    assert!(!nan.consistent_with(&design));
    let mut reversed = honest.clone();
    reversed.analyses.last_mut().unwrap().interval = (5.0, 4.0, 3.0);
    assert!(!reversed.consistent_with(&design));

    // Empty evidence names a digest but proves nothing.
    let mut empty = honest;
    empty.analyses.clear();
    assert!(!empty.consistent_with(&design));
}

#[test]
fn a_drifted_block_set_is_recorded_as_invalid_and_stays_consistent() {
    let design = fixed();
    let gains = vec![14.0; 8];
    let analysis = design.analyse(&gains, 1, true).unwrap();
    assert_eq!(analysis.decision, Decision::InvalidExperiment);
    let evidence = ExperimentEvidence {
        design_digest: design.digest(),
        analyses: vec![analysis],
        decision: Decision::InvalidExperiment,
        overhead_note: String::new(),
    };
    assert!(evidence.consistent_with(&design));
}

#[test]
fn impossible_plans_and_non_finite_thresholds_are_refused_not_wrapped() {
    // looks * blocks_per_look overflows u32.
    let huge = design(StoppingRule::Sequential {
        looks: 70_000,
        blocks_per_look: 70_000,
        alpha: 0.05,
    });
    assert_eq!(huge.validate(), Err(DesignError::PlanOverflow));
    // Analysing a design whose plan overflows is refused rather than computing a wrapped count.
    assert_eq!(
        huge.analyse(&[1.0, 2.0], 70_000, false),
        Err(AnalysisRefused::ImpossiblePlan)
    );

    for (effect, margin) in [
        (f64::NAN, 3.0),
        (10.0, f64::NAN),
        (f64::INFINITY, 3.0),
        (10.0, f64::INFINITY),
        (f64::NEG_INFINITY, 3.0),
    ] {
        let mut bad = fixed();
        bad.min_effect_percent = effect;
        bad.equivalence_margin_percent = margin;
        assert_eq!(
            bad.validate(),
            Err(DesignError::NonFiniteThreshold),
            "{effect} {margin}"
        );
    }
    // A sound design is unaffected.
    assert!(fixed().validate().is_ok());
    assert!(sequential().validate().is_ok());
}

#[test]
fn ruling_out_the_benefit_floor_is_not_proven_equivalence() {
    // Estimate about +4%, interval reaching beyond the +/-3% margin and below the 10% floor:
    // no meaningful benefit is demonstrated, but equivalence is not either.
    let gains = [4.0, 9.0, -1.0, 7.0, 0.0, 8.0, 1.0, 3.0];
    let analysis = fixed().analyse(&gains, 1, false).unwrap();
    assert!(analysis.interval.2 < 10.0 && analysis.interval.2 >= 3.0);
    assert_eq!(analysis.decision, Decision::Uncertain);
    let evidence = ExperimentEvidence {
        design_digest: fixed().digest(),
        analyses: vec![analysis],
        decision: Decision::Uncertain,
        overhead_note: String::new(),
    };
    assert!(evidence.consistent_with(&fixed()));
}

#[test]
fn equivalence_needs_the_whole_interval_inside_the_margin() {
    let tight = [0.5, -0.4, 0.2, 0.1, -0.2, 0.3, 0.0, -0.1];
    assert_eq!(
        fixed().analyse(&tight, 1, false).unwrap().decision,
        Decision::Equivalent
    );
}

/// PLAN CX-13: a confidence outside (0, 1) gives no interval, and an extreme correction is not cut off at a fixed bound.
#[test]
fn a_confidence_outside_the_unit_interval_is_refused_and_far_tails_are_exact() {
    for confidence in [0.0, 1.0, -0.5, 1.5, f64::NAN] {
        assert!(
            paired_interval(&[1.0, 2.0, 3.0], confidence).is_none(),
            "{confidence}"
        );
    }
    // One degree of freedom is Cauchy, whose quantile is cot(pi * (1 - p)).
    for tail in [0.025, 1e-5, 1e-9] {
        let expected = 1.0 / (std::f64::consts::PI * tail).tan();
        let value = t_quantile(1.0 - tail, 1.0).unwrap();
        assert!(
            (value / expected - 1.0).abs() < 1e-6,
            "{tail}: {value} {expected}"
        );
        let mirrored = t_quantile(tail, 1.0).unwrap();
        assert!(
            (mirrored / -expected - 1.0).abs() < 1e-6,
            "{tail}: {mirrored}"
        );
    }
    assert_eq!(t_quantile(0.5, 7.0).map(|t| t.abs() < 1e-12), Some(true));
}

#[test]
fn extreme_finite_inputs_never_produce_a_nonfinite_interval() {
    assert!(paired_interval(&[f64::MAX, f64::MAX], 0.95).is_none());
    assert!(paired_interval(&[f64::MAX, -f64::MAX, f64::MAX], 0.95).is_none());
    assert!(paired_interval(&[f64::MIN_POSITIVE, f64::MIN_POSITIVE], 0.95).is_some());
    let identical = paired_interval(&[2.0, 2.0, 2.0], 0.95).unwrap();
    assert_eq!((identical.low, identical.high), (2.0, 2.0));
}

#[test]
fn a_budget_too_small_to_represent_is_refused() {
    assert!(bonferroni_confidence(1e-300, 1).is_none());
    assert!(bonferroni_confidence(f64::MIN_POSITIVE, 3).is_none());
    assert!(bonferroni_confidence(0.05, 0).is_none());
    assert_eq!(bonferroni_confidence(0.05, 5), Some(0.99));
}

/// CX-13: an interval is never invented. A confidence outside (0, 1), a quantile outside its domain and an overflowing
/// input all refuse; a very strict multiplicity correction still finds its critical value instead of being cut off.
#[test]
fn an_invalid_confidence_or_domain_refuses_and_an_extreme_quantile_is_still_found() {
    let blocks = [1.0, 2.0, 3.0, 4.0];
    for confidence in [0.0, 1.0, -0.5, 1.5, f64::NAN, f64::INFINITY] {
        assert!(
            paired_interval(&blocks, confidence).is_none(),
            "{confidence}"
        );
    }
    assert!(paired_interval(&[f64::MAX, -f64::MAX], 0.95).is_none());
    for (p, df) in [(0.0, 5.0), (1.0, 5.0), (f64::NAN, 5.0), (0.9, 0.5)] {
        assert!(t_quantile(p, df).is_none(), "{p} {df}");
    }
    let strict = t_quantile(1.0 - 1e-9, 3.0).expect("an extreme but usable quantile");
    assert!(strict > t_quantile(0.995, 3.0).unwrap());
    let symmetric = t_quantile(1e-9, 3.0).unwrap();
    assert!((symmetric + strict).abs() < 1e-6 * strict);
    assert_eq!(bonferroni_confidence(0.05, 0), None);
    assert_eq!(bonferroni_confidence(1.0, 3), None);
}

/// An extreme multiplicity correction pushes the critical value far past any fixed bracket; it must still be the true
/// quantile (df 1 is the Cauchy `tan`, df 2 has the closed form `(2p-1)/sqrt(2p(1-p))`), never a truncated bound.
#[test]
fn an_extreme_multiplicity_quantile_is_the_true_one_not_a_truncated_bound() {
    let tail = 1e-9_f64;
    let p = 1.0 - tail;
    let cauchy = t_quantile(p, 1.0).unwrap();
    let exact_cauchy = 1.0 / (std::f64::consts::PI * tail).tan();
    assert!(
        (cauchy / exact_cauchy - 1.0).abs() < 1e-4,
        "{cauchy} vs {exact_cauchy}"
    );
    let two = t_quantile(p, 2.0).unwrap();
    let exact_two = (2.0 * p - 1.0) / (2.0 * p * (1.0 - p)).sqrt();
    assert!((two / exact_two - 1.0).abs() < 1e-4, "{two} vs {exact_two}");
    // The lower tail mirrors it, and the quantile grows with the multiplicity.
    assert!((t_quantile(tail, 2.0).unwrap() + two).abs() < 1e-6 * two);
    let mut last = 0.0;
    for looks in [1_u32, 10, 1_000, 1_000_000] {
        let confidence = bonferroni_confidence(0.05, looks).unwrap();
        let interval = paired_interval(&[1.0, 2.0, 3.0, 4.5], confidence).unwrap();
        let width = interval.high - interval.low;
        assert!(width > last, "{looks} looks: {width} after {last}");
        last = width;
    }
}

/// A loss that clears the equivalence margin is harmful even though it is smaller than the useful effect: with a useful
/// effect of 5% and a margin of 3%, a firm -4% is a regression, a firm -2% is equivalent and a loss whose interval
/// still reaches back inside the margin is only uncertain.
#[test]
fn a_firm_loss_beyond_the_margin_is_harmful_even_below_the_useful_effect() {
    let mut design = fixed();
    design.min_effect_percent = 5.0;
    design.equivalence_margin_percent = 3.0;
    design.validate().unwrap();
    let around = |center: f64, spread: f64| -> Vec<f64> {
        (0..8).map(|i| center + (i as f64 - 3.5) * spread).collect()
    };
    let decide = |values: Vec<f64>| design.analyse(&values, 1, false).unwrap();
    let harmful = decide(around(-4.0, 0.1));
    assert!(harmful.interval.2 <= -3.0, "{:?}", harmful.interval);
    assert_eq!(harmful.decision, Decision::Harmful);
    assert_eq!(decide(around(-2.0, 0.1)).decision, Decision::Equivalent);
    let reaching = decide(around(-4.0, 1.5));
    assert!(reaching.interval.2 > -3.0, "{:?}", reaching.interval);
    assert_eq!(reaching.decision, Decision::Uncertain);
    // A small gain is neither useful nor a loss.
    assert_eq!(decide(around(4.0, 0.1)).decision, Decision::Uncertain);
}
