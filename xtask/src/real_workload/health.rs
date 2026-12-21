//! GPU health during a run: any amdgpu reset, timeout or hang in the kernel log aborts the study.
use std::process::Command;

/// Kernel log lines since `since_unix` that indicate a GPU fault, or `None` when the kernel log
/// cannot be read (reported as unobserved, never as healthy).
/// GPU fault lines of the kernel log since `since_unix`, or `None` when the log cannot be read.
pub fn gpu_faults_since(since_unix: u64) -> Option<Vec<String>> {
    gpu_faults_with(since_unix, |args| {
        let output = Command::new("journalctl").args(args).output().ok()?;
        // A successful exit that says on stderr it skipped or could not read part of the journal is not a clean read.
        (output.status.success() && !stderr_reports_a_problem(&output.stderr))
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    })
}

/// Without journal permission `journalctl` still exits zero with nothing to show, so the log is
/// first shown to be readable: this boot's kernel log yields a timestamped line.
pub fn gpu_faults_with(
    since_unix: u64,
    mut journal: impl FnMut(&[&str]) -> Option<String>,
) -> Option<Vec<String>> {
    let sample = journal(&["-k", "-b", "0", "--no-pager", "-o", "short-unix", "-n", "1"])?;
    if !sample
        .lines()
        .any(|line| line.starts_with(|c: char| c.is_ascii_digit()))
    {
        return None;
    }
    let since = format!("@{since_unix}");
    journal(&["-k", "--no-pager", "-o", "cat", "--since", &since]).map(|log| fault_lines(&log))
}

pub fn fault_lines(log: &str) -> Vec<String> {
    log.lines()
        .filter(|line| {
            let lower = line.to_ascii_lowercase();
            (lower.contains("amdgpu") || lower.contains("[drm"))
                && [
                    "gpu reset",
                    "ring gfx",
                    "ring sdma",
                    "ring comp",
                    "ring timeout",
                    "gpu hang",
                    "vram is lost",
                    "gpu fault",
                ]
                .iter()
                .any(|needle| lower.contains(needle))
        })
        .map(str::to_owned)
        .take(20)
        .collect()
}

/// Whether what a successful `journalctl` wrote to stderr says it skipped, ignored or could not read part of the
/// journal (a corrupted file, a denied directory). The same words the research journal probe treats as a problem.
pub fn stderr_reports_a_problem(stderr: &[u8]) -> bool {
    let text = String::from_utf8_lossy(stderr).to_lowercase();
    [
        "corrupt",
        "ignoring",
        "truncat",
        "unclean",
        "permission denied",
        "insufficient permission",
        "failed",
        "cannot",
        "error",
    ]
    .iter()
    .any(|word| text.contains(word))
}
