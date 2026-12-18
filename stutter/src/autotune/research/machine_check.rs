//! Classification of the kernel's machine-check log lines (A45-15). Read-only evidence for the owner: a corrected error is
//! history to report, a recurring one on the same CPU and bank is worth attention, an uncorrected or context-corrupt one
//! is a platform interruption. None of them is a hardware diagnosis, and none blocks anything by itself.

use std::collections::BTreeMap;

use serde::Serialize;

const STATUS_OVER: u64 = 1 << 62;
const STATUS_UC: u64 = 1 << 61;
const STATUS_PCC: u64 = 1 << 57;

/// A bank on a CPU recurs once it logged this many events.
pub const RECURRENCE: u32 = 3;

/// Events newer than this are current platform health; older ones are history (A46-09).
pub const CURRENT_WINDOW_SECONDS: u64 = 7 * 24 * 3600;

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct BankSummary {
    pub processor: u32,
    pub bank: u32,
    pub corrected: u32,
    /// Uncorrected, processor-context-corrupt or overflowed.
    pub severe: u32,
    /// Events inside the current window (zero when the log carries no timestamps).
    pub current: u32,
    /// Latest event time, when the log carried one.
    pub last_unix: Option<u64>,
}

/// Whether unattended CPU-pressure experiments may start. The machine-check history is never deleted or
/// reinterpreted; only an owner decision outside this code lifts a withholding.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub enum CpuPressureDisposition {
    #[default]
    Allowed,
    /// A recurring or severe machine check exists (current or historical).
    Withheld,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct MachineChecks {
    pub banks: Vec<BankSummary>,
    /// Some bank logged `RECURRENCE` or more events.
    pub recurring: bool,
    /// Some event was uncorrected, context-corrupt or overflowed.
    pub severe: bool,
    /// Some bank logged `RECURRENCE` or more events inside the current window.
    pub current_recurring: bool,
    /// A severe event, or any event without a time, cannot be called historical.
    pub current_severe: bool,
    /// Machine-check records this code could not read. What they reported is unknown, so no review covers them.
    pub unrecognized: u32,
    /// The firmware they were read on, when the probe can say.
    pub platform: Option<PlatformIdentity>,
    /// Every record read, in journal order.
    pub events: Vec<EventIdentity>,
    pub cpu_pressure: CpuPressureDisposition,
}

/// `1797230160.123456 host kernel: mce: ...` from `-o short-unix`.
fn timestamp(line: &str) -> Option<u64> {
    let (seconds, _) = line.split_whitespace().next()?.split_once('.')?;
    seconds.parse().ok()
}

/// `mce: [Hardware Error]: CPU 3: Machine Check: 0 Bank 0: 9400004000040150`; a raised #MC says `Machine Check
/// Exception:`. The last field is whether it was raised.
fn parse(line: &str) -> Option<(u32, u32, u64, bool)> {
    let rest = line.split("[Hardware Error]: CPU ").nth(1)?;
    let (cpu, rest) = rest.split_once(": Machine Check")?;
    let (exception, rest) = match rest.strip_prefix(" Exception") {
        Some(rest) => (true, rest),
        None => (false, rest),
    };
    let rest = rest.strip_prefix(": ")?;
    let (_, rest) = rest.split_once(" Bank ")?;
    let (bank, status) = rest.split_once(": ")?;
    Some((
        cpu.trim().parse().ok()?,
        bank.trim().parse().ok()?,
        u64::from_str_radix(status.split_whitespace().next()?, 16).ok()?,
        exception,
    ))
}

/// One machine-check record as the owner reviews it, all taken from its line of
/// `journalctl -k -b all -o short-unix`: the leading timestamp as printed, the CPU, the bank and the status word.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventIdentity {
    pub time: String,
    pub processor: u32,
    pub bank: u32,
    /// Hexadecimal, as the line prints it.
    pub status: String,
    /// Whether the line says `Machine Check Exception`, a raised #MC, and not `Machine Check`: a different record of equal
    /// time, processor, bank and status. A review written without it covers only the plain record (A49 4.3).
    #[serde(default)]
    pub exception: bool,
}

/// The firmware a review was made under: `/sys/class/dmi/id/bios_version` and the `microcode` line of `/proc/cpuinfo`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PlatformIdentity {
    pub bios_version: String,
    pub microcode: String,
}

impl PlatformIdentity {
    pub fn of_host() -> Option<Self> {
        let bios = std::fs::read_to_string("/sys/class/dmi/id/bios_version").ok()?;
        let cpu = std::fs::read_to_string("/proc/cpuinfo").ok()?;
        let microcode = cpu
            .lines()
            .find_map(|line| line.strip_prefix("microcode")?.split_once(':'))?;
        Some(Self {
            bios_version: bios.trim().to_string(),
            microcode: microcode.1.trim().to_string(),
        })
    }
}

/// The records the owner reviewed when they judged the machine-check history acceptable for pressure experiments, and
/// the firmware they judged it under. The application only ever reads this file: it never writes, edits, generates or
/// infers a review (A47-01, A48-01).
#[derive(Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Baseline {
    pub schema_version: u32,
    pub reviewed_unix: u64,
    pub bios_version: String,
    pub microcode: String,
    pub events: Vec<EventIdentity>,
}

pub const BASELINE_SCHEMA: u32 = 2;

impl MachineChecks {
    /// Whether CPU-pressure experiments stay withheld. Without a review, a recurring or severe history withholds them.
    /// With one, every retained record must be one the owner listed, under the same firmware: counts are never compared,
    /// so a journal that forgot old records cannot make room for a new one.
    pub fn withholds_cpu_pressure(&self, baseline: Option<&Baseline>, now_unix: u64) -> bool {
        if self.unrecognized > 0 {
            return true;
        }
        // A severe event inside the current window withholds whatever was reviewed: a review is of history, and a fresh
        // one has had no time to be history.
        if self.current_severe {
            return true;
        }
        let Some(baseline) = baseline else {
            return self.recurring || self.severe;
        };
        let same_platform = self.platform.as_ref().is_some_and(|p| {
            (&p.bios_version, &p.microcode) == (&baseline.bios_version, &baseline.microcode)
        });
        if baseline.schema_version != BASELINE_SCHEMA
            || baseline.reviewed_unix > now_unix
            || !same_platform
        {
            return true;
        }
        let mut unused: Vec<&EventIdentity> = baseline.events.iter().collect();
        !self.events.iter().all(|event| {
            let dated = event
                .time
                .split_once('.')
                .and_then(|(seconds, _)| seconds.parse::<u64>().ok())
                .is_some_and(|at| at <= baseline.reviewed_unix);
            let listed = unused.iter().position(|reviewed| *reviewed == event);
            dated && listed.map(|index| unused.swap_remove(index)).is_some()
        })
    }
}

pub fn classify(text: &str, now_unix: u64) -> MachineChecks {
    let mut banks: BTreeMap<(u32, u32), BankSummary> = BTreeMap::new();
    let mut current_severe = false;
    let mut unrecognized = 0;
    let mut events = Vec::new();
    for line in text.lines() {
        let Some((cpu, bank, status, exception)) = parse(line) else {
            unrecognized += u32::from(line.contains("[Hardware Error]: CPU "));
            continue;
        };
        let at = timestamp(line);
        let token = |text: Option<&str>| text.unwrap_or_default().to_string();
        events.push(EventIdentity {
            time: token(at.and(line.split_whitespace().next())),
            processor: cpu,
            bank,
            status: format!("{status:016x}"),
            exception,
        });
        // An event without a time cannot be shown to be old.
        let current = at.is_none_or(|t| now_unix.saturating_sub(t) <= CURRENT_WINDOW_SECONDS);
        let entry = banks.entry((cpu, bank)).or_insert_with(|| BankSummary {
            processor: cpu,
            bank,
            ..BankSummary::default()
        });
        let severe = exception || status & (STATUS_UC | STATUS_PCC | STATUS_OVER) != 0;
        if severe {
            entry.severe += 1;
            current_severe |= current;
        } else {
            entry.corrected += 1;
        }
        entry.current += u32::from(current);
        entry.last_unix = entry.last_unix.max(at);
    }
    let banks: Vec<BankSummary> = banks.into_values().collect();
    let recurring = banks.iter().any(|b| b.corrected + b.severe >= RECURRENCE);
    let severe = banks.iter().any(|b| b.severe > 0);
    MachineChecks {
        recurring,
        severe,
        current_recurring: banks.iter().any(|b| b.current >= RECURRENCE),
        current_severe,
        unrecognized,
        events,
        platform: None,
        cpu_pressure: if recurring || severe || unrecognized > 0 {
            CpuPressureDisposition::Withheld
        } else {
            CpuPressureDisposition::Allowed
        },
        banks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CORRECTED: &str =
        "kernel: mce: [Hardware Error]: CPU 3: Machine Check: 0 Bank 0: 9400004000040150";
    const NOW: u64 = 1_800_000_000;

    #[test]
    fn a_corrected_error_is_history_and_three_on_one_bank_recur() {
        let one = classify(
            &format!("{CORRECTED}\nkernel: mce: [Hardware Error]: Machine check events logged"),
            NOW,
        );
        assert_eq!(one.banks.len(), 1);
        assert_eq!((one.banks[0].corrected, one.banks[0].severe), (1, 0));
        assert!(!one.recurring && !one.severe);
        assert_eq!(one.cpu_pressure, CpuPressureDisposition::Allowed);
        let many = classify(&[CORRECTED; 3].join("\n"), NOW);
        assert!(many.recurring && !many.severe);
        assert_eq!(many.cpu_pressure, CpuPressureDisposition::Withheld);
    }

    #[test]
    fn an_uncorrected_or_context_corrupt_event_is_severe_and_other_banks_stay_apart() {
        let uc = "mce: [Hardware Error]: CPU 1: Machine Check: 0 Bank 4: be00000000800400";
        let result = classify(&format!("{CORRECTED}\n{uc}\nnot a machine check line"), NOW);
        assert!(result.severe && !result.recurring);
        assert_eq!(result.banks.len(), 2);
        assert_eq!(classify("", NOW).banks.len(), 0);
    }

    #[test]
    fn old_events_are_history_yet_still_withhold_cpu_pressure_experiments() {
        let old = NOW - CURRENT_WINDOW_SECONDS - 10;
        let line = |at: u64| format!("{at}.000001 host {CORRECTED}");
        let text = [line(old), line(old + 1), line(old + 2)].join("\n");
        let history = classify(&text, NOW);
        assert!(history.recurring && !history.current_recurring);
        assert_eq!(history.banks[0].last_unix, Some(old + 2));
        assert_eq!(history.cpu_pressure, CpuPressureDisposition::Withheld);
        let fresh = classify(&[line(NOW - 5), line(NOW - 4), line(old)].join("\n"), NOW);
        assert!(!fresh.current_recurring && fresh.banks[0].current == 2);
        let now3 = classify(
            &[line(NOW - 3), line(NOW - 2), line(NOW - 1)].join("\n"),
            NOW,
        );
        assert!(now3.current_recurring);
    }

    #[test]
    fn a_severe_event_without_a_time_counts_as_current() {
        let uc = "mce: [Hardware Error]: CPU 1: Machine Check: 0 Bank 4: be00000000800400";
        assert!(classify(uc, NOW).current_severe);
        let old = format!("{}.5 h {uc}", NOW - CURRENT_WINDOW_SECONDS - 100);
        let result = classify(&old, NOW);
        assert!(result.severe && !result.current_severe);
    }

    fn reviewed(text: &str, review_text: &str, at: u64) -> (MachineChecks, Baseline) {
        let platform = PlatformIdentity {
            bios_version: "F1".into(),
            microcode: "0xa".into(),
        };
        let mut observed = classify(text, NOW);
        observed.platform = Some(PlatformIdentity {
            bios_version: platform.bios_version.clone(),
            microcode: platform.microcode.clone(),
        });
        let review = Baseline {
            schema_version: BASELINE_SCHEMA,
            reviewed_unix: at,
            bios_version: platform.bios_version,
            microcode: platform.microcode,
            events: classify(review_text, NOW).events,
        };
        (observed, review)
    }

    #[test]
    fn a_review_of_a_plain_record_does_not_cover_a_raised_exception_with_the_same_time_cpu_bank_and_status()
     {
        let old = NOW - CURRENT_WINDOW_SECONDS - 100;
        let plain = format!(
            "{old}.5 h mce: [Hardware Error]: CPU 3: Machine Check: 0 Bank 0: 9400004000040150"
        );
        let raised = format!(
            "{old}.5 h mce: [Hardware Error]: CPU 3: Machine Check Exception: 0 Bank 0: 9400004000040150"
        );
        // The same record as reviewed is covered; the identical key but a raised #MC is not the record the owner reviewed.
        let (seen, review) = reviewed(&plain, &plain, NOW);
        assert!(!seen.withholds_cpu_pressure(Some(&review), NOW));
        let (seen, review) = reviewed(&raised, &plain, NOW);
        assert_eq!(seen.events[0].time, review.events[0].time);
        assert_eq!(seen.events[0].status, review.events[0].status);
        assert!(seen.withholds_cpu_pressure(Some(&review), NOW));
        // And a review that lists the raised record does cover it, once it is old.
        let (seen, review) = reviewed(&raised, &raised, NOW);
        assert!(!seen.withholds_cpu_pressure(Some(&review), NOW));
    }

    #[test]
    fn a_severe_event_inside_the_current_window_withholds_even_when_the_owner_listed_it() {
        let fresh = format!(
            "{}.5 h mce: [Hardware Error]: CPU 1: Machine Check: 0 Bank 4: be00000000800400",
            NOW - 60
        );
        let (seen, review) = reviewed(&fresh, &fresh, NOW);
        assert!(seen.current_severe);
        assert!(seen.withholds_cpu_pressure(Some(&review), NOW));
    }

    #[test]
    fn a_raised_exception_is_severe_and_an_unreadable_record_withholds_despite_any_review() {
        let raised =
            "mce: [Hardware Error]: CPU 3: Machine Check Exception: 5 Bank 0: 9400004000040150";
        let result = classify(raised, NOW);
        assert!(result.severe && result.unrecognized == 0);
        let odd = "mce: [Hardware Error]: CPU 3: Something New: 0 Bank 0: 9400004000040150";
        let result = classify(odd, NOW);
        assert_eq!(result.unrecognized, 1);
        let review = Baseline {
            schema_version: BASELINE_SCHEMA,
            reviewed_unix: NOW,
            bios_version: String::new(),
            microcode: String::new(),
            events: Vec::new(),
        };
        assert!(result.withholds_cpu_pressure(Some(&review), NOW));
        assert_eq!(result.cpu_pressure, CpuPressureDisposition::Withheld);
    }
}
