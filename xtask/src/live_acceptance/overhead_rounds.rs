//! The per-round loop of the overhead suite, apart from the process it runs: counterbalanced rounds over the probe
//! sets, where a failed optional set is degraded (and then skipped) while a failed required baseline ends the suite.
use std::collections::BTreeMap;

use serde_json::{Value, json};
use stutter::api::tune_recommendation::counterbalanced_order;

use super::overhead::{CONFIGS, Sample};

pub(super) struct Rounds {
    pub samples: Vec<Vec<Sample>>,
    pub degraded: BTreeMap<&'static str, String>,
    pub order_log: Vec<Value>,
}

/// Runs `rounds` counterbalanced rounds, calling `attempt(round, position, id)` for each probe set still running.
/// A (no profiler) and B (scheduler core) are required baselines: a missing or invalid round fails the suite instead of
/// shrinking n. Any other probe set that fails is recorded as degraded and not attempted again.
pub(super) fn run_rounds(
    rounds: u32,
    seed: Option<u64>,
    mut attempt: impl FnMut(u32, usize, &'static str) -> anyhow::Result<Sample>,
) -> anyhow::Result<Rounds> {
    let mut samples: Vec<Vec<Sample>> = (0..CONFIGS.len()).map(|_| Vec::new()).collect();
    let mut degraded: BTreeMap<&'static str, String> = BTreeMap::new();
    let mut order_log = Vec::new();
    for round in 1..=rounds {
        let order = counterbalanced_order(CONFIGS.len(), round, seed);
        order_log.push(
            json!({"round":round,"order":order.iter().map(|i| CONFIGS[*i].0).collect::<Vec<_>>()}),
        );
        for (position, index) in order.into_iter().enumerate() {
            let (id, _) = CONFIGS[index];
            if degraded.contains_key(id) {
                continue;
            }
            match attempt(round, position, id) {
                Ok(sample) => samples[index].push(sample),
                Err(error) if id == "A" || id == "B" => {
                    return Err(
                        error.context(format!("required baseline {id} failed in round {round}"))
                    );
                }
                Err(error) => {
                    degraded.insert(id, format!("{error:#}"));
                }
            }
        }
    }
    Ok(Rounds {
        samples,
        degraded,
        order_log,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Sample {
        Sample {
            partly_profiled: false,
            throughput: 1.0,
            profiler_cpu_percent: None,
            profiler_rss_kib: None,
            event_rate: None,
            drops: None,
            write_errors: None,
            runnable_p99_ns: None,
            runnable_over_5ms_rate: None,
        }
    }

    fn counts(rounds: &Rounds) -> Vec<usize> {
        rounds.samples.iter().map(Vec::len).collect()
    }

    #[test]
    fn a_clean_suite_runs_every_probe_set_in_every_round() {
        let rounds = run_rounds(3, Some(7), |_, _, _| Ok(sample())).unwrap();
        assert_eq!(counts(&rounds), vec![3; CONFIGS.len()]);
        assert!(rounds.degraded.is_empty());
        assert_eq!(rounds.order_log.len(), 3);
    }

    #[test]
    fn an_optional_probe_set_that_fails_the_third_round_is_degraded_and_not_attempted_again() {
        let mut attempts = Vec::new();
        let rounds = run_rounds(4, Some(7), |round, _, id| {
            attempts.push((round, id));
            if id == "D" && round == 3 {
                anyhow::bail!("block I/O probe refused")
            }
            Ok(sample())
        })
        .unwrap();
        let d = CONFIGS.iter().position(|(id, _)| *id == "D").unwrap();
        assert_eq!(rounds.samples[d].len(), 2, "rounds 1 and 2 only");
        assert!(rounds.degraded["D"].contains("block I/O probe refused"));
        assert!(
            !attempts.contains(&(4, "D")),
            "a degraded set is not retried"
        );
        // Everything else still completed every round, so the failed set cannot shrink the baselines.
        for (index, (id, _)) in CONFIGS.iter().enumerate() {
            if *id != "D" {
                assert_eq!(rounds.samples[index].len(), 4, "{id}");
            }
        }
    }

    #[test]
    fn a_required_baseline_that_fails_any_round_ends_the_suite_instead_of_shrinking_n() {
        for (baseline, round) in [("A", 1), ("B", 2), ("A", 3)] {
            let error = run_rounds(3, Some(7), |at, _, id| {
                if id == baseline && at == round {
                    anyhow::bail!("workload died")
                }
                Ok(sample())
            })
            .err()
            .expect("a failed baseline fails the suite");
            let text = format!("{error:#}");
            assert!(
                text.contains(&format!(
                    "required baseline {baseline} failed in round {round}"
                )),
                "{text}"
            );
            assert!(text.contains("workload died"), "{text}");
        }
    }
}
