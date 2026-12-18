//! How long until the controller decides, from what its history recorded. No deadline is invented:
//! an event that recorded none has none.

use super::history::{AutotuneHistoryEvent, ControllerPhase};

pub(super) fn decision_in_seconds_from_event(
    event: &AutotuneHistoryEvent,
    now_unix_nanos: u128,
) -> Option<u64> {
    if let Some(deadline) = deadline_from_scores(event) {
        if now_unix_nanos >= deadline {
            return Some(0);
        }

        return Some(nanos_to_ceil_seconds(
            deadline.saturating_sub(now_unix_nanos),
        ));
    }

    if let Some(remaining_ms) = parse_u64_after_key(&event.reason.clone(), "remaining_ms=") {
        return Some(ms_to_ceil_seconds(remaining_ms));
    }

    if let (Some(elapsed_ms), Some(required_ms)) = (
        parse_u64_after_key(&event.reason.clone(), "elapsed_ms="),
        parse_u64_after_key(&event.reason.clone(), "required_ms="),
    ) {
        return Some(ms_to_ceil_seconds(required_ms.saturating_sub(elapsed_ms)));
    }

    // No deadline was recorded: none is invented.
    None
}

fn deadline_from_scores(event: &AutotuneHistoryEvent) -> Option<u128> {
    let score = event.score_after.as_ref().or(event.score_before.as_ref())?;

    if matches!(event.phase, ControllerPhase::Measuring) {
        return Some(score.finished_unix_nanos);
    }

    None
}

fn parse_u64_after_key(text: &str, key: &str) -> Option<u64> {
    let (_, tail) = text.split_once(key)?;
    let digits = tail
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect::<String>();

    if digits.is_empty() {
        None
    } else {
        digits.parse::<u64>().ok()
    }
}

fn ms_to_ceil_seconds(ms: u64) -> u64 {
    ms.saturating_add(999) / 1_000
}

fn nanos_to_ceil_seconds(nanos: u128) -> u64 {
    nanos
        .saturating_add(999_999_999)
        .saturating_div(1_000_000_000)
        .min(u128::from(u64::MAX)) as u64
}
