//! `perf report --stdio` rows as typed diagnostic scores (split from diagnostics.rs for size).
use anyhow::ensure;

use super::{
    MAX_SAMPLES,
    diagnostics::{diagnostic, done},
    scores::ImportedScores,
};

/// `perf report --stdio` (or `--no-children`) rows: `  12.34%  command  shared_object  [.] symbol`.
/// Each row becomes the share of samples for that symbol. A share is a proportion of the recorded
/// samples, not a time or a count, and `perf` percentages that do not parse are skipped.
pub fn import_perf_report(text: &str) -> anyhow::Result<ImportedScores> {
    let mut scores = Vec::new();
    let mut malformed = 0u32;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let Some((percent, rest)) = line.split_once('%') else {
            continue;
        };
        let Some(share) = percent
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && (0.0..=100.0).contains(v))
        else {
            // A row that starts like a percentage but is not a possible share is counted, never silently dropped.
            if percent.trim().parse::<f64>().is_ok() {
                malformed += 1;
            }
            continue;
        };
        // After the percentage: command, shared object, then `[.]`/`[k]` and the symbol.
        let Some((head, symbol)) = rest.split_once("] ") else {
            malformed += 1;
            continue;
        };
        let mut head = head.split_whitespace();
        let (Some(command), Some(object)) = (head.next(), head.next()) else {
            malformed += 1;
            continue;
        };
        ensure!(scores.len() < MAX_SAMPLES, "too many rows");
        scores.push(diagnostic(
            "perf-report",
            format!("{command}:{object}:{}", symbol.trim()),
            share,
            "% of samples",
        ));
    }
    if malformed > 0 && !scores.is_empty() {
        scores.push(diagnostic(
            "perf-report",
            "malformed_rows".to_owned(),
            f64::from(malformed),
            "rows skipped",
        ));
    }
    done("perf-report", scores)
}
