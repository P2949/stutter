//! The fixed-work compile of diagnosis case D3 (PLAN P6): the campaign's own load that compiles one generated source file
//! again and again with the compiler the operator named, so its competition is a real compiler's and the work it finished
//! can be counted. The case only observes: no action is applied during it, so nothing of Stutter's can starve the
//! compile and no starvation threshold is needed.

use std::{
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

/// The compiler the campaign may run, frozen with the intent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompileCase {
    /// An absolute path to a C++ compiler that accepts `-x c++ -O2 -c <source> -o <object>`.
    pub compiler: PathBuf,
    /// The SHA-256 of that file; a different file starts no load.
    pub compiler_sha256: String,
    /// The boundary the compile is judged by, stated in the frozen design: an action costs it too much when its
    /// throughput beside the treated game is more than this percentage below that beside the control.
    pub max_throughput_loss_percent: u8,
}

/// The owner's limit; an intent stating another figure is refused.
pub(crate) const MAX_THROUGHPUT_LOSS_PERCENT: u8 = 25;

impl CompileCase {
    pub(crate) fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.compiler.is_absolute()
                && self.compiler_sha256.len() == 64
                && self.compiler_sha256.bytes().all(|b| b.is_ascii_hexdigit()),
            "a compile case names an absolute compiler and its SHA-256"
        );
        anyhow::ensure!(
            self.max_throughput_loss_percent == MAX_THROUGHPUT_LOSS_PERCENT,
            "a compile case states the {MAX_THROUGHPUT_LOSS_PERCENT} percent throughput loss limit"
        );
        Ok(())
    }

    /// Whether the file at the named path is still the one authorized, carries no privilege of its own and lies where
    /// what it pulls in cannot be changed under it: the read-only store (a wrapper's hash alone fixes only the wrapper).
    pub(crate) fn matches(&self) -> bool {
        // Fixtures stand compilers in temporary directories; the location rule is tested on its own.
        let located = cfg!(test) || immutable(&self.compiler);
        located
            && unprivileged(&self.compiler)
            && std::fs::read(&self.compiler).is_ok_and(|bytes| {
                stutter_core::hash::sha256_hex(&bytes).eq_ignore_ascii_case(&self.compiler_sha256)
            })
    }
}

/// The path, with its links resolved, is inside the Nix store.
fn immutable(path: &Path) -> bool {
    std::fs::canonicalize(path).is_ok_and(|real| real.starts_with("/nix/store"))
}

/// A regular file with no set-user or set-group bit.
fn unprivileged(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o6000 == 0)
}

/// How long a worker waits before its first compile, so that it is already in its cgroup and pinned: what it starts
/// inherits both.
const SETTLE: Duration = Duration::from_secs(2);
const DONE: &str = "done-";

/// A translation unit that takes a compiler on the order of a second, with no header: the same work everywhere.
fn source() -> String {
    let mut text = String::from(
        "template <int N, int M> struct Mix { static const unsigned v = \
         Mix<N - 1, M>::v * 31u + Mix<N - 1, (M + N) % 97>::v; };\n\
         template <int M> struct Mix<0, M> { static const unsigned v = M + 1u; };\n",
    );
    for index in 0..600 {
        text.push_str(&format!(
            "unsigned unit_{index}(unsigned x) {{ for (unsigned i = 0; i < x; ++i) x = (x ^ i) * {}u + \
             Mix<24, {}>::v; return x; }}\n",
            index * 2 + 3,
            index % 97
        ));
    }
    text
}

/// A private directory for the workers' source, objects and counts.
pub(crate) fn scratch(dir: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new().mode(0o700).create(dir)
}

/// The compile worker's loop until its deadline or until the process that started it is gone. Returns the units finished.
/// A compiler that fails ends the worker: work that was not done is never counted.
pub(crate) fn run_worker(
    seconds: u64,
    parent: u32,
    compiler: &Path,
    dir: &Path,
    settle: Duration,
) -> std::io::Result<u64> {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let live = || Instant::now() < deadline && std::os::unix::process::parent_id() == parent;
    std::thread::sleep(settle);
    let id = std::process::id();
    let unit = dir.join(format!("unit-{id}.cpp"));
    let object = dir.join(format!("unit-{id}.o"));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&unit)?
        .write_all(source().as_bytes())?;
    let mut finished = 0u64;
    while live() {
        let status = Command::new(compiler)
            .args(["-x", "c++", "-O2", "-c"])
            .arg(&unit)
            .arg("-o")
            .arg(&object)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if !status.success() {
            return Err(std::io::Error::other("the compiler failed"));
        }
        finished += 1;
        // Replaced whole: a worker killed while writing leaves the previous count.
        let next = dir.join(format!("next-{id}"));
        std::fs::write(&next, finished.to_string())?;
        std::fs::rename(&next, dir.join(format!("{DONE}{id}")))?;
    }
    Ok(finished)
}

/// The program's own entry: with the real settling delay.
pub(crate) fn run_command(
    seconds: u64,
    parent: u32,
    compiler: &Path,
    dir: &Path,
) -> std::io::Result<u64> {
    run_worker(seconds, parent, compiler, dir, SETTLE)
}

/// The units every worker of `dir` finished.
pub(crate) fn finished_units(dir: &Path) -> u64 {
    std::fs::read_dir(dir).map_or(0, |entries| {
        entries
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(DONE))
            .filter_map(|entry| {
                std::fs::read_to_string(entry.path())
                    .ok()?
                    .parse::<u64>()
                    .ok()
            })
            .sum()
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn compiler(dir: &Path, body: &str) -> PathBuf {
        let path = dir.join("cc");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    #[test]
    fn finished_compiles_are_counted_and_a_failing_compiler_counts_nothing() {
        let tools = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("work");
        scratch(&dir).unwrap();
        // The stand-in writes the object it is asked for.
        let good = compiler(tools.path(), "sleep 0.05; : > \"$7\"");
        let parent = std::os::unix::process::parent_id();
        let units = run_worker(1, parent, &good, &dir, Duration::ZERO).unwrap();
        assert!(units > 0 && finished_units(&dir) == units, "{units}");
        let other = root.path().join("failed");
        scratch(&other).unwrap();
        let bad = compiler(tools.path(), "exit 1");
        assert!(run_worker(1, parent, &bad, &other, Duration::ZERO).is_err());
        assert_eq!(finished_units(&other), 0);
    }

    #[test]
    #[ignore = "needs a real C++ compiler on PATH"]
    fn the_generated_unit_compiles_with_a_real_compiler() {
        let root = tempfile::tempdir().unwrap();
        let unit = root.path().join("unit.cpp");
        std::fs::write(&unit, source()).unwrap();
        let started = Instant::now();
        let status = Command::new("c++")
            .args(["-x", "c++", "-O2", "-c"])
            .arg(&unit)
            .arg("-o")
            .arg(root.path().join("unit.o"))
            .status()
            .unwrap();
        assert!(status.success());
        println!("one unit took {:?}", started.elapsed());
    }

    #[test]
    fn a_compiler_outside_the_store_or_with_privilege_bits_is_not_frozen() {
        let tools = tempfile::tempdir().unwrap();
        let path = compiler(tools.path(), "exit 0");
        assert!(!immutable(&path) && unprivileged(&path));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o4700)).unwrap();
        assert!(!unprivileged(&path));
        // A link into the store counts as what it points to; a store path itself is immutable.
        let store = std::fs::canonicalize("/proc/self/exe").unwrap();
        assert_eq!(immutable(&store), store.starts_with("/nix/store"));
    }

    #[test]
    fn only_the_very_compiler_authorized_matches() {
        let tools = tempfile::tempdir().unwrap();
        let path = compiler(tools.path(), "exit 0");
        let case = CompileCase {
            compiler: path.clone(),
            compiler_sha256: stutter_core::hash::sha256_hex(&std::fs::read(&path).unwrap()),
            max_throughput_loss_percent: 25,
        };
        assert!(case.validate().is_ok() && case.matches());
        std::fs::write(&path, "#!/bin/sh\nexit 2\n").unwrap();
        assert!(!case.matches());
        let relative = CompileCase {
            compiler: PathBuf::from("cc"),
            ..case
        };
        assert!(relative.validate().is_err());
    }
}
