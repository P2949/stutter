//! The journal-backed GPU event probe: an exact, read-only `journalctl` query whose output is
//! validated line by line (see `gpu_health` for how the guard uses it).

use std::{
    io::Read,
    path::PathBuf,
    process::{Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

use super::{
    gpu_events::{self, SEARCH_PATTERN},
    gpu_health::{GpuResetProbe, ResetScan},
};

/// Lines within this many seconds of each other are reported as one event.
const EVENT_WINDOW_SECONDS: u64 = 5;
const QUERY_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_OUTPUT: u64 = 64 * 1024;
const MAX_STDERR: u64 = 8 * 1024;
pub(super) const MAX_LINE_HASHES: usize = 256;

pub struct JournalGpuResetProbe {
    journalctl: PathBuf,
    /// The GPU's PCI address, when known, so a PCIe error is attributed to it.
    gpu_bdf: Option<String>,
}

pub(super) struct Output {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    truncated: bool,
}

fn stamp_of(line: &[u8]) -> Option<u64> {
    let token = line.split(|byte| *byte == b' ').next()?;
    let text = std::str::from_utf8(token).ok()?;
    let (seconds, micros) = text.split_once('.')?;
    (!micros.is_empty() && micros.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| seconds.parse().ok())
        .flatten()
}

impl JournalGpuResetProbe {
    /// Production constructor: the host configuration supplies the exact store path, which must be
    /// an existing regular file owned by root that no one else can write. The vetted, resolved
    /// target is the one that is executed, never the original path.
    pub fn trusted(journalctl: PathBuf) -> anyhow::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let canonical = std::fs::canonicalize(&journalctl)?;
        let meta = std::fs::metadata(&canonical)?;
        anyhow::ensure!(
            meta.is_file() && meta.uid() == 0 && meta.mode() & 0o022 == 0,
            "journalctl is not a root-owned, non-writable regular file"
        );
        Self::new(canonical)
    }

    /// `journalctl` must be an absolute path.
    pub fn new(journalctl: PathBuf) -> anyhow::Result<Self> {
        anyhow::ensure!(
            journalctl.is_absolute() && journalctl.is_file(),
            "journalctl is not an absolute existing file"
        );
        Ok(Self {
            journalctl,
            gpu_bdf: None,
        })
    }

    /// Attribute PCIe errors to this GPU address (for example `0000:03:00.0`).
    pub fn with_gpu_bdf(mut self, bdf: impl Into<String>) -> Self {
        self.gpu_bdf = Some(bdf.into());
        self
    }

    fn run(&self, args: &[&str]) -> anyhow::Result<Output> {
        let mut child = Command::new(&self.journalctl)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow::anyhow!("no journal output pipe"))?;
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| anyhow::anyhow!("no journal error pipe"))?;
        let out_reader = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            (&mut stdout)
                .take(MAX_OUTPUT + 1)
                .read_to_end(&mut bytes)
                .map(|_| bytes)
        });
        let err_reader = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            (&mut stderr)
                .take(MAX_STDERR + 1)
                .read_to_end(&mut bytes)
                .map(|_| bytes)
        });
        let deadline = Instant::now() + QUERY_TIMEOUT;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                anyhow::bail!("the kernel journal query timed out");
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        // A read that failed part-way is not a complete answer: it is an error, never a shorter journal.
        let mut stdout = out_reader
            .join()
            .map_err(|_| anyhow::anyhow!("journal reader failed"))?
            .map_err(|error| anyhow::anyhow!("journal output could not be read: {error}"))?;
        let mut stderr = err_reader
            .join()
            .map_err(|_| anyhow::anyhow!("journal error reader failed"))?
            .map_err(|error| anyhow::anyhow!("journal diagnostics could not be read: {error}"))?;
        if stderr.len() as u64 > MAX_STDERR {
            // What journalctl said beyond the cap was not seen, so it cannot be called free of a problem.
            stderr.truncate(MAX_STDERR as usize);
            stderr.extend_from_slice(b"\n[stderr truncated: the rest was not read]\n");
        }
        let truncated = stdout.len() as u64 > MAX_OUTPUT;
        stdout.truncate(MAX_OUTPUT as usize);
        Ok(Output {
            status,
            stdout,
            stderr,
            truncated,
        })
    }

    /// The journal is independently shown to be readable: the current boot's kernel log yields a
    /// timestamped line and the boot list is non-empty. Without this an empty search proves nothing
    /// (`journalctl -g` exits 1 both for "no match" and for "no journal files").
    fn qualify(&self) -> anyhow::Result<()> {
        let kernel = self.run(&["-k", "-b", "0", "--no-pager", "-o", "short-unix", "-n", "1"])?;
        anyhow::ensure!(
            kernel.status.success()
                && !stderr_reports_a_problem(&kernel.stderr)
                && kernel
                    .stdout
                    .split(|byte| *byte == b'\n')
                    .find(|line| !line.is_empty())
                    .and_then(stamp_of)
                    .is_some(),
            "the kernel journal of this boot is not readable"
        );
        let boots = self.run(&["--list-boots", "--no-pager"])?;
        anyhow::ensure!(
            boots.status.success()
                && !stderr_reports_a_problem(&boots.stderr)
                && boots.stdout.iter().any(|byte| !byte.is_ascii_whitespace()),
            "the journal boot list is not readable"
        );
        Ok(())
    }
}

impl JournalGpuResetProbe {
    /// The journal still holds kernel entries from before `since_unix`. A quiet search of a window the journal no
    /// longer reaches back to (a vacuumed boot, a pruned range) is a gap in coverage, never proof of no events.
    /// `since_unix == 0` asks about everything the journal holds, so there is no earlier boundary to demand.
    pub(super) fn covers(&self, since_unix: u64) -> anyhow::Result<()> {
        if since_unix == 0 {
            return Ok(());
        }
        let until = format!("@{since_unix}");
        let earlier = self.run(&[
            "-k",
            "-b",
            "all",
            "--no-pager",
            "-o",
            "short-unix",
            "--until",
            &until,
            "-n",
            "1",
        ])?;
        anyhow::ensure!(
            earlier.status.success()
                && !stderr_reports_a_problem(&earlier.stderr)
                && earlier
                    .stdout
                    .split(|byte| *byte == b'\n')
                    .find(|line| !line.is_empty())
                    .and_then(stamp_of)
                    .is_some_and(|stamp| stamp <= since_unix.saturating_add(1)),
            "the kernel journal does not reach back to the start of the window (coverage gap)"
        );
        Ok(())
    }
}

impl GpuResetProbe for JournalGpuResetProbe {
    fn journal_coverage(&mut self) -> Option<super::platform_evidence::JournalCoverage> {
        self.qualify().ok()?;
        let oldest = self
            .run(&["-k", "-b", "all", "--no-pager", "-o", "short-unix"])
            .ok()?;
        let clean = oldest.status.success() && !stderr_reports_a_problem(&oldest.stderr);
        let earliest_unix = oldest
            .stdout
            .split(|byte| *byte == b'\n')
            .find(|line| !line.is_empty())
            .and_then(stamp_of)?;
        let boots = self.run(&["--list-boots", "--no-pager"]).ok()?;
        let count = boots
            .stdout
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.iter().all(u8::is_ascii_whitespace))
            .count();
        clean.then_some(super::platform_evidence::JournalCoverage {
            boots: u32::try_from(count).ok()?,
            earliest_unix,
            truncated: oldest.truncated,
        })
    }

    fn machine_checks(&mut self) -> Option<super::machine_check::MachineChecks> {
        self.qualify().ok()?;
        // A journal that does not reach back over the recurrence window cannot say what recurred in it.
        self.covers(now_unix().saturating_sub(super::machine_check::CURRENT_WINDOW_SECONDS))
            .ok()?;
        let found = self
            .run(&[
                "-k",
                "-b",
                "all",
                "--no-pager",
                "-o",
                "short-unix",
                "-g",
                "mce: \\[Hardware Error\\]: CPU",
            ])
            .ok()?;
        let clean = found.stderr.is_empty() || !stderr_reports_a_problem(&found.stderr);
        let readable = matches!(found.status.code(), Some(0 | 1)) && !found.truncated && clean;
        readable.then(|| {
            let mut checks =
                super::machine_check::classify(&String::from_utf8_lossy(&found.stdout), now_unix());
            checks.platform = super::machine_check::PlatformIdentity::of_host();
            checks
        })
    }

    fn resets_since(&mut self, since_unix: u64) -> anyhow::Result<ResetScan> {
        self.qualify()?;
        self.covers(since_unix)?;
        let since = format!("@{since_unix}");
        // `-k` alone means the current boot only; a reset in an earlier boot must stay visible.
        let found = self.run(&[
            "-k",
            "-b",
            "all",
            "--no-pager",
            "-o",
            "short-unix",
            "--since",
            &since,
            "-g",
            SEARCH_PATTERN,
        ])?;
        let note = |bytes: &[u8]| {
            let text = String::from_utf8_lossy(bytes);
            let text = text.trim();
            text.is_empty() || text == "-- No entries --"
        };
        if found.status.code() == Some(1) {
            // Exit 1 is ambiguous. It is an empty result only with nothing on stderr, nothing
            // unexpected on stdout, and a journal that is still readable afterwards.
            anyhow::ensure!(
                note(&found.stderr) && note(&found.stdout),
                "the journal search failed rather than found nothing"
            );
            self.qualify()?;
            return Ok(ResetScan::quiet());
        }
        anyhow::ensure!(
            found.status.success(),
            "the kernel journal could not be read"
        );
        // A search that exits 0 while reporting a damaged, skipped or unreadable journal file did not see everything.
        anyhow::ensure!(
            !stderr_reports_a_problem(&found.stderr),
            "the kernel journal search succeeded but reported a problem reading it"
        );
        let mut scan = ResetScan::quiet();
        let mut stamps = Vec::new();
        let lines: Vec<&[u8]> = found
            .stdout
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .collect();
        for (index, line) in lines.iter().enumerate() {
            // A cut-off final line of a truncated capture is not malformed; it is still an event.
            let partial = found.truncated && index + 1 == lines.len();
            let stamp = stamp_of(line);
            let text = String::from_utf8_lossy(line);
            anyhow::ensure!(
                partial || (stamp.is_some() && gpu_events::is_gpu_related(&text)),
                "the journal output is not a list of GPU events"
            );
            // A returned line that is only context (a corrected PCIe warning, another device) is not
            // an event; a cut-off line cannot be classified and is counted.
            if !partial && gpu_events::classify(&text, self.gpu_bdf.as_deref()).is_none() {
                continue;
            }
            stamps.extend(stamp);
            scan.count = scan.count.saturating_add(1);
            scan.latest_unix = match (scan.latest_unix, stamp) {
                (Some(old), Some(new)) => Some(old.max(new)),
                (old, new) => old.or(new),
            };
            if scan.line_hashes.len() < MAX_LINE_HASHES {
                scan.line_hashes.push(stutter_core::hash::sha256_hex(line));
            }
        }
        // A successful search that printed nothing is not a result either.
        anyhow::ensure!(
            !lines.is_empty(),
            "the journal search succeeded without output"
        );
        scan.event_groups = gpu_events::event_groups(&stamps, EVENT_WINDOW_SECONDS);
        // A journal that vanished mid-query could have cut the output short.
        self.qualify()?;
        Ok(scan)
    }
}

/// Whether what a successful `journalctl` wrote to stderr says it skipped, ignored or could not read part of the
/// journal (a corrupted or truncated file, a denied directory). Benign hints do not say any of this.
pub(in crate::autotune::research) fn stderr_reports_a_problem(stderr: &[u8]) -> bool {
    let text = String::from_utf8_lossy(stderr).to_lowercase();
    [
        "corrupt",
        "ignoring",
        "truncat",
        "unclean",
        "permission denied",
        "failed",
        "cannot",
        "error",
    ]
    .iter()
    .any(|word| text.contains(word))
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}
