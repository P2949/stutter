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

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct BankSummary {
    pub processor: u32,
    pub bank: u32,
    pub corrected: u32,
    /// Uncorrected, processor-context-corrupt or overflowed.
    pub severe: u32,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct MachineChecks {
    pub banks: Vec<BankSummary>,
    /// Some bank logged `RECURRENCE` or more events.
    pub recurring: bool,
    /// Some event was uncorrected, context-corrupt or overflowed.
    pub severe: bool,
}

/// `mce: [Hardware Error]: CPU 3: Machine Check: 0 Bank 0: 9400004000040150`
fn parse(line: &str) -> Option<(u32, u32, u64)> {
    let rest = line.split("[Hardware Error]: CPU ").nth(1)?;
    let (cpu, rest) = rest.split_once(": Machine Check: ")?;
    let (_, rest) = rest.split_once(" Bank ")?;
    let (bank, status) = rest.split_once(": ")?;
    Some((
        cpu.trim().parse().ok()?,
        bank.trim().parse().ok()?,
        u64::from_str_radix(status.split_whitespace().next()?, 16).ok()?,
    ))
}

pub fn classify(text: &str) -> MachineChecks {
    let mut banks: BTreeMap<(u32, u32), BankSummary> = BTreeMap::new();
    for (cpu, bank, status) in text.lines().filter_map(parse) {
        let entry = banks.entry((cpu, bank)).or_insert_with(|| BankSummary {
            processor: cpu,
            bank,
            ..BankSummary::default()
        });
        if status & (STATUS_UC | STATUS_PCC | STATUS_OVER) != 0 {
            entry.severe += 1;
        } else {
            entry.corrected += 1;
        }
    }
    let banks: Vec<BankSummary> = banks.into_values().collect();
    MachineChecks {
        recurring: banks.iter().any(|b| b.corrected + b.severe >= RECURRENCE),
        severe: banks.iter().any(|b| b.severe > 0),
        banks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CORRECTED: &str =
        "kernel: mce: [Hardware Error]: CPU 3: Machine Check: 0 Bank 0: 9400004000040150";

    #[test]
    fn a_corrected_error_is_history_and_three_on_one_bank_recur() {
        let one = classify(&format!(
            "{CORRECTED}\nkernel: mce: [Hardware Error]: Machine check events logged"
        ));
        assert_eq!(one.banks.len(), 1);
        assert_eq!((one.banks[0].corrected, one.banks[0].severe), (1, 0));
        assert!(!one.recurring && !one.severe);
        let many = classify(&[CORRECTED; 3].join("\n"));
        assert!(many.recurring && !many.severe);
    }

    #[test]
    fn an_uncorrected_or_context_corrupt_event_is_severe_and_other_banks_stay_apart() {
        let uc = "mce: [Hardware Error]: CPU 1: Machine Check: 0 Bank 4: be00000000800400";
        let result = classify(&format!("{CORRECTED}\n{uc}\nnot a machine check line"));
        assert!(result.severe && !result.recurring);
        assert_eq!(result.banks.len(), 2);
        assert_eq!(classify("").banks.len(), 0);
    }
}
