//! Classification of kernel journal lines into GPU health events (GPU incident review G2).
//!
//! The journal query uses one broad `-g` pattern; this module then decides, line by line, what each
//! returned line means. A line is *fatal* (it blocks research), *diagnostic* (context that is never
//! counted) or *unrelated*. Classification is conservative: ambiguity about the device never turns a
//! fatal AMDGPU line into silence, and ordinary corrected PCIe warnings or other devices' faults never
//! become a GPU incident.

/// The one query pattern. It is deliberately broad; [`classify`] narrows it.
pub const SEARCH_PATTERN: &str = "amdgpu.*(GPU reset|ring [a-z_0-9.]+ timeout|MODE1 reset|[Rr]ing [a-z_0-9.]+ reset failed|device wedged|VRAM is lost|page fault|VM fault|GCVM_L2_PROTECTION_FAULT)|(AER|PCIe Bus Error).*(Uncorrected|Fatal)";

/// What one journal line is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineClass {
    /// The GPU hung, was reset or lost state.
    Reset,
    /// A GPU virtual-memory (page) fault.
    VmFault,
    /// A fatal or uncorrected PCIe error that names the GPU's device address.
    PcieFatal,
}

/// Whether the line is about an amdgpu device at all (used to refuse foreign output).
pub fn is_gpu_related(line: &str) -> bool {
    line.contains("amdgpu") || is_pcie_error(line)
}

fn is_pcie_error(line: &str) -> bool {
    (line.contains("AER") || line.contains("PCIe Bus Error"))
        && (line.contains("Uncorrected") || line.contains("Fatal"))
}

/// Classify one line. `gpu_bdf` is the GPU's PCI address (for example `0000:03:00.0`) when known.
///
/// * AMDGPU hang/reset/loss lines are `Reset`, whichever amdgpu device logs them: attribution of a
///   device-less message is uncertain, so it counts.
/// * AMDGPU VM or page-fault lines are `VmFault`.
/// * An AER line counts only when it is uncorrected or fatal AND it names the GPU's address. With no
///   known address, only a *fatal* AER line counts (the conservative direction for an unknown device).
/// * Corrected AER, `Dumping IP State` and every other line are not counted.
pub fn classify(line: &str, gpu_bdf: Option<&str>) -> Option<LineClass> {
    if line.contains("amdgpu") {
        const RESET: [&str; 7] = [
            "GPU reset begin",
            "MODE1 reset",
            "device wedged",
            "VRAM is lost",
            "reset failed",
            "GPU reset(",
            "GPU reset succeeded",
        ];
        if RESET.iter().any(|needle| line.contains(needle)) || is_ring_timeout(line) {
            return Some(LineClass::Reset);
        }
        if line.contains("page fault")
            || line.contains("VM fault")
            || line.contains("GCVM_L2_PROTECTION_FAULT")
        {
            return Some(LineClass::VmFault);
        }
        return None;
    }
    if is_pcie_error(line) {
        if line.contains("Corrected") && !line.contains("Uncorrected") {
            return None;
        }
        return match gpu_bdf {
            Some(address) if line.contains(address) => Some(LineClass::PcieFatal),
            Some(_) => None,
            None => line.contains("(Fatal)").then_some(LineClass::PcieFatal),
        };
    }
    None
}

fn is_ring_timeout(line: &str) -> bool {
    let Some(start) = line.find("ring ") else {
        return false;
    };
    let rest = &line[start + 5..];
    let name_end = rest
        .find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.'))
        .unwrap_or(rest.len());
    name_end > 0 && rest[name_end..].starts_with(" timeout")
}

/// The number of distinct events behind `stamps` (journal seconds): lines closer than `window` seconds
/// to the previous line belong to the same event. Reporting only; the block decision counts lines, so a
/// fresh event is never merged away.
pub fn event_groups(stamps: &[u64], window: u64) -> u32 {
    let mut sorted = stamps.to_vec();
    sorted.sort_unstable();
    let mut groups = 0u32;
    let mut previous: Option<u64> = None;
    for stamp in sorted {
        if previous.is_none_or(|last| stamp.saturating_sub(last) > window) {
            groups = groups.saturating_add(1);
        }
        previous = Some(stamp);
    }
    groups
}

#[cfg(test)]
#[path = "gpu_events_tests.rs"]
mod tests;
