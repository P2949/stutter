//! Typed per-run facts of a version-2 qualification run (A45-04). A legacy run carries none and is verified exactly as
//! before; a run that carries them is held to what they say, and once the owner's re-measurement exists the requirement
//! is switched on for every run (`REQUIRE_RUN_FACTS`).

use serde::{Deserialize, Serialize};

use super::gpu_qualification::{CONTINUOUS_STRATUM, Receipt, RunRecord};

/// Whether every run must carry its facts. Off while the receipt in use predates them; turned on, in the same change that
/// installs a receipt measured with them, so a run without them is then insufficient evidence.
pub const REQUIRE_RUN_FACTS: bool = false;
/// The longest gap between two exposure samples that still counts as one continuous exposure.
pub const MAX_EXPOSURE_GAP_SECONDS: u32 = 5;

/// The loaded interval of one run as its raw sample boundaries, from which the verifier derives the seconds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Exposure {
    pub first_sample_unix: u64,
    pub last_sample_unix: u64,
    pub samples: u32,
    pub largest_gap_seconds: u32,
    /// The raw sample timestamps, when the producer recorded them. Present, they are the evidence and the summary above
    /// must be exactly what they give; absent, only the arithmetic bound on the summary applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_unix: Option<Vec<u64>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunFacts {
    /// The configuration fingerprint read immediately before and immediately after the run.
    pub config_pre: String,
    pub config_post: String,
    pub exposure: Exposure,
    /// The kernel boot the journal anchor was read from; it must be the run's own boot.
    pub journal_boot_id: String,
    /// Every setting the run changed was read back equal to its value before the run.
    pub restore_readback_equal: bool,
}

/// The most raw timestamps one run may carry; a longer series is refused rather than read without bound.
pub const MAX_RAW_SAMPLES: usize = 200_000;

impl Exposure {
    /// Reconstructs the summary from the raw timestamps and requires it to be exactly the stated one: the count, the
    /// first and last, and the largest gap. Timestamps must strictly increase, so a repeated or reordered sample (a
    /// padded series) is refused.
    fn agrees_with(&self, raw: &[u64]) -> Result<(), &'static str> {
        if raw.len() > MAX_RAW_SAMPLES {
            return Err("a run's raw exposure samples exceed the bound");
        }
        if raw.windows(2).any(|pair| pair[1] <= pair[0]) {
            return Err("a run's raw exposure samples are not strictly increasing");
        }
        let (Some(first), Some(last)) = (raw.first(), raw.last()) else {
            return Err("a run's raw exposure samples are empty");
        };
        let largest = raw
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .max()
            .unwrap_or(0);
        if u64::try_from(raw.len()) != Ok(u64::from(self.samples))
            || *first != self.first_sample_unix
            || *last != self.last_sample_unix
            || largest != u64::from(self.largest_gap_seconds)
        {
            return Err("a run's exposure summary contradicts its raw samples");
        }
        Ok(())
    }

    /// The continuous seconds this exposure proves, or why it proves none.
    pub fn continuous_seconds(&self, run: &RunRecord) -> Result<u64, &'static str> {
        if let Some(raw) = &self.sample_unix {
            self.agrees_with(raw)?;
        }
        if self.samples < 2 || self.last_sample_unix <= self.first_sample_unix {
            return Err("a run's exposure has no sampled interval");
        }
        if self.first_sample_unix < run.started_unix || self.last_sample_unix > run.ended_unix {
            return Err("a run's exposure lies outside its launch window");
        }
        if self.largest_gap_seconds > MAX_EXPOSURE_GAP_SECONDS {
            return Err("a run's exposure has a gap, so it was not one continuous exposure");
        }
        // Samples that span the interval cannot be spaced closer than its span over its intervals: a claimed largest gap
        // below that is arithmetically impossible, so the summary contradicts itself (A47-02).
        let span = self.last_sample_unix - self.first_sample_unix;
        let intervals = u64::from(self.samples - 1);
        if u64::from(self.largest_gap_seconds).saturating_mul(intervals) < span {
            return Err(
                "a run's exposure sample count cannot span its interval within its claimed gap",
            );
        }
        Ok(span)
    }
}

/// The checks every present fact must pass, and the requirement that they are present when it is switched on. The
/// longest derived continuous exposure of a continuous-stratum run is returned, `None` when no such run carries facts.
pub fn check(receipt: &Receipt, require: bool) -> Result<Option<u64>, &'static str> {
    let mut longest = None;
    for run in &receipt.runs {
        let Some(facts) = run.facts.as_ref() else {
            if require {
                return Err("a run carries no typed facts");
            }
            continue;
        };
        if facts.config_pre != receipt.config_fingerprint
            || facts.config_post != receipt.config_fingerprint
        {
            return Err("a run's configuration changed across the run");
        }
        if facts.journal_boot_id != run.boot_id {
            return Err("a run's journal anchor is from another boot");
        }
        if !facts.restore_readback_equal {
            return Err("a run's restoration readback differs from its starting values");
        }
        let seconds = facts.exposure.continuous_seconds(run)?;
        if run.stratum == CONTINUOUS_STRATUM {
            longest = longest.max(Some(seconds));
        }
    }
    Ok(longest)
}

#[cfg(test)]
#[path = "gpu_qualification_facts_tests.rs"]
mod tests;
