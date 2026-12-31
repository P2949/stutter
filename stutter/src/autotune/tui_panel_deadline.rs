//! How long until the controller decides, from what its history recorded. No deadline is invented:
//! an event that recorded none has none.

use super::history::AutotuneHistoryEvent;

pub(super) fn decision_in_seconds_from_event(event: &AutotuneHistoryEvent) -> Option<u64> {
    if let Some(remaining_ms) = parse_u64_after_key(&event.reason, "remaining_ms=") {
        return Some(ms_to_ceil_seconds(remaining_ms));
    }

    if let (Some(elapsed_ms), Some(required_ms)) = (
        parse_u64_after_key(&event.reason, "elapsed_ms="),
        parse_u64_after_key(&event.reason, "required_ms="),
    ) {
        return Some(ms_to_ceil_seconds(required_ms.saturating_sub(elapsed_ms)));
    }

    // No deadline was recorded: none is invented.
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
