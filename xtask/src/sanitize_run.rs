//! Sanitizes a recorded run directory into a fixture-ready directory for the validation corpus. It replaces
//! the former Python sanitizer (W16 N-12): the same file classes and redaction vocabulary, with the local
//! identity taken from the account database rather than from a caller's environment, and a leak scan that fails closed.
use std::{
    fs,
    io::Read,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

use anyhow::{Context, bail, ensure};
use fancy_regex::{Captures, Regex};
use serde_json::{Map, Value};

/// Shorter names cannot be told from ordinary text, so none is redacted and none is accepted as an identity.
const MIN_NAME: usize = 3;
/// No recorded artifact is anywhere near this; a larger input is refused rather than read without bound.
const MAX_INPUT_BYTES: u64 = 256 * 1024 * 1024;

const JSON_OBJECT_FILES: &[&str] = &["session.json", "metadata.json"];
const NDJSON_STREAM_FILES: &[&str] = &[
    "interval.json",
    "spike_events.json",
    "tree_events.json",
    "irq_events.json",
    "gpu_samples.json",
    "frame_correlation.json",
    "frame_events.json",
    "migration_events.json",
    "cpu_freq_samples.json",
    "io_events.json",
    "scx_events.json",
    "focus_events.json",
    "foreground_events.json",
];
const OPTIONAL_TEXT_FILES: &[&str] = &["fixture.toml"];
const TITLE_KEYS: &[&str] = &[
    "title",
    "final_title",
    "window_title",
    "wm_name",
    "net_wm_name",
];
const HOST_KEYS: &[&str] = &[
    "host",
    "hostname",
    "host_name",
    "machine",
    "machine_name",
    "node",
    "nodename",
];
const USER_KEYS: &[&str] = &["user", "username", "user_name", "login", "owner"];
const PATHISH_KEY_PARTS: &[&str] = &[
    "path",
    "cmdline",
    "command",
    "command_line",
    "exe",
    "executable",
    "argv",
    "library",
    "steam",
    "cgroup",
];
const GENERIC_TITLES: &[&str] = &[
    "game",
    "stutter",
    "steam",
    "gamescope",
    "benchmark",
    "unknown",
    "sanitized-window",
];
const SAFE_PREFIXES: &[&str] = &[
    "/proc/", "/sys/", "/dev/", "/usr/", "/lib/", "/lib64/", "/bin/", "/sbin/", "/etc/",
];

/// The command line of `xtask sanitize-run`.
#[derive(Clone, Debug, Eq, PartialEq, clap::Args)]
pub struct SanitizeRunArgs {
    /// Input run directory containing session.json and artifact streams.
    #[arg(long)]
    pub input: PathBuf,
    /// Output directory to create for the sanitized fixture.
    #[arg(long)]
    pub output: PathBuf,
    /// Sanitized fixture name to write into session.json and metadata.json.
    #[arg(long)]
    pub name: String,
    /// Remove the output directory first when it already holds only files this tool writes.
    #[arg(long)]
    pub force: bool,
}

struct Patterns {
    email: Regex,
    home: Regex,
    run_user: Regex,
    user_slice: Regex,
    user_service: Regex,
    session_scope: Regex,
    hex_window: Regex,
    abs_path: Regex,
    windows_path: Regex,
    steam_path: Regex,
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a fixed sanitizer pattern compiles")
}

impl Patterns {
    fn new() -> Self {
        Self {
            email: re(r"(?!user@UID\.service\b)\b[A-Za-z0-9.*%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b"),
            home: re(r#"/(?:home|Users)/([^/\s:"']+)"#),
            run_user: re(r"/run/user/\d+"),
            user_slice: re(r"user-\d+\.slice"),
            user_service: re(r"user@\d+\.service"),
            session_scope: re(r"session-\d+\.scope"),
            hex_window: re(r"\b0x[0-9a-fA-F]{6,}\b"),
            abs_path: re(r"(?<![A-Za-z0-9*.-])/(?:[A-Za-z0-9.*+@=:-]+/)+[A-Za-z0-9.*+@=:-]*"),
            windows_path: re(r#"(?i)\b[A-Z]:\\(?:[^/:*?"<>|\r\n]+\\)*[^/:*?"<>|\r\n]*"#),
            steam_path: re(
                r#"(?i)(?:[A-Za-z]:[\\/])?(?:[^\s"']*(?:SteamLibrary|steamapps[/]+common|.local[/]+share[/]+Steam)[^\s"']*)"#,
            ),
        }
    }
}

pub(crate) struct Sanitizer {
    fixture_name: String,
    users: Vec<String>,
    hostname: String,
    patterns: Patterns,
}

fn basename_for_redacted_path(text: &str) -> String {
    let cleaned = text.trim().trim_end_matches(['/', '\\']);
    let base = cleaned.replace('\\', "/");
    let base = base.rsplit('/').next().unwrap_or("");
    let base: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if matches!(base.as_str(), "" | "." | "..") {
        String::new()
    } else {
        base
    }
}

fn with_base(prefix: &str, base: String) -> String {
    if base.is_empty() {
        prefix.trim_end_matches('/').to_owned()
    } else {
        format!("{prefix}{base}")
    }
}

impl Sanitizer {
    /// The local identity from the account database (the effective uid's name and home) and the kernel hostname, with the
    /// login environment only as extra names. No trusted account name is an error: nothing is sanitized against an
    /// unknown identity.
    pub(crate) fn for_this_machine(fixture_name: &str) -> anyhow::Result<Self> {
        let uid = fs::read_to_string("/proc/self/status")?
            .lines()
            .find_map(|line| line.strip_prefix("Uid:"))
            .and_then(|rest| rest.split_whitespace().nth(1)?.parse::<u32>().ok())
            .context("the effective uid is unreadable")?;
        let mut users = Vec::new();
        let mut account = None;
        for entry in fs::read_to_string("/etc/passwd")?.lines() {
            let fields: Vec<&str> = entry.split(':').collect();
            if fields.len() >= 6 && fields[2].parse::<u32>().ok() == Some(uid) {
                account = Some(fields[0].to_owned());
                users.push(fields[0].to_owned());
                if let Some(home) = Path::new(fields[5]).file_name() {
                    users.push(home.to_string_lossy().into_owned());
                }
            }
        }
        ensure!(
            !users.is_empty(),
            "no account name for uid {uid} in /etc/passwd: refusing to sanitize against an unknown identity"
        );
        for variable in ["USER", "LOGNAME"] {
            users.extend(std::env::var(variable).ok());
        }
        let hostname = fs::read_to_string("/proc/sys/kernel/hostname")
            .map(|name| name.trim().to_owned())
            .context("the hostname is unreadable")?;
        check_identity(account.as_deref().unwrap_or_default(), &hostname)?;
        Ok(Self::with_identity(fixture_name, users, hostname))
    }

    pub(crate) fn with_identity(fixture_name: &str, users: Vec<String>, hostname: String) -> Self {
        let mut users: Vec<String> = users
            .into_iter()
            .filter(|name| name.len() >= MIN_NAME && name != "root")
            .collect();
        users.sort();
        users.dedup();
        Self {
            fixture_name: fixture_name.to_owned(),
            users,
            hostname,
            patterns: Patterns::new(),
        }
    }

    pub(crate) fn json(&self, value: Value, key: Option<&str>) -> Value {
        match value {
            Value::Object(map) => {
                let mut out = Map::new();
                for (child_key, child) in map {
                    let sanitized = self.json(child, Some(&child_key));
                    out.insert(child_key, sanitized);
                }
                if key.is_none() && out.contains_key("run_name") {
                    out.insert(
                        "run_name".to_owned(),
                        Value::String(self.fixture_name.clone()),
                    );
                }
                Value::Object(out)
            }
            Value::Array(items) => {
                Value::Array(items.into_iter().map(|item| self.json(item, key)).collect())
            }
            Value::String(text) => self.string(&text, key).map_or(Value::Null, Value::String),
            other => other,
        }
    }

    /// `None` is a window title that is not on the generic list.
    pub(crate) fn string(&self, value: &str, key: Option<&str>) -> Option<String> {
        let key = key.unwrap_or("").to_lowercase();
        if TITLE_KEYS.contains(&key.as_str()) {
            let trimmed = value.trim();
            return GENERIC_TITLES
                .contains(&trimmed.to_lowercase().as_str())
                .then(|| trimmed.to_owned());
        }
        if HOST_KEYS.contains(&key.as_str()) && !value.trim().is_empty() {
            return Some("sanitized-host".to_owned());
        }
        if USER_KEYS.contains(&key.as_str()) && !value.trim().is_empty() {
            return Some("sanitized-user".to_owned());
        }
        let p = &self.patterns;
        let value = p
            .user_service
            .replace_all(value, "user@UID.service")
            .into_owned();
        let mut text = p
            .email
            .replace_all(&value, "user@example.invalid")
            .into_owned();
        text = p.run_user.replace_all(&text, "/run/user/UID").into_owned();
        text = p
            .user_slice
            .replace_all(&text, "user-UID.slice")
            .into_owned();
        text = p
            .session_scope
            .replace_all(&text, "session-ID.scope")
            .into_owned();
        text = p.hex_window.replace_all(&text, "0xSANITIZED").into_owned();
        if self.hostname.len() >= 3 {
            text = text
                .replace(&self.hostname, "sanitized-host")
                .replace(&self.hostname.to_lowercase(), "sanitized-host")
                .replace(&self.hostname.to_uppercase(), "SANITIZED-HOST");
        }
        for user in &self.users {
            let token = re(&format!(
                "(?<![A-Za-z0-9]){}(?![A-Za-z0-9])",
                fancy_regex::escape(user)
            ));
            text = token.replace_all(&text, "sanitized-user").into_owned();
        }
        text = p
            .home
            .replace_all(&text, |caps: &Captures| {
                if caps[0].starts_with("/Users/") {
                    "/Users/sanitized-user".to_owned()
                } else {
                    "/home/sanitized-user".to_owned()
                }
            })
            .into_owned();
        text = p
            .steam_path
            .replace_all(&text, |caps: &Captures| {
                with_base(
                    "/redacted/SteamLibrary/",
                    basename_for_redacted_path(&caps[0].replace('\\', "/")),
                )
            })
            .into_owned();
        text = p
            .windows_path
            .replace_all(&text, |caps: &Captures| {
                with_base(
                    "C:\\redacted\\",
                    basename_for_redacted_path(&caps[0].replace('\\', "/")),
                )
            })
            .into_owned();
        let lower = text.to_lowercase();
        let pathish = PATHISH_KEY_PARTS.iter().any(|part| key.contains(part))
            || text.contains('/')
            || text.contains('\\')
            || lower.contains(".steam")
            || lower.contains("steamapps")
            || lower.contains("steamlibrary");
        if pathish {
            text = p
                .abs_path
                .replace_all(&text, |caps: &Captures| {
                    let found = &caps[0];
                    let kept = found.starts_with("/home/sanitized-user")
                        || found.starts_with("/Users/sanitized-user")
                        || found.starts_with("/run/user/UID")
                        || found.starts_with("/redacted/")
                        || SAFE_PREFIXES.iter().any(|prefix| found.starts_with(prefix));
                    if kept {
                        found.to_owned()
                    } else {
                        with_base("/redacted/path/", basename_for_redacted_path(found))
                    }
                })
                .into_owned();
        }
        Some(text)
    }
}

/// What a sanitized directory still shows of the local identity or of private paths. A scan that cannot run is a finding.
pub(crate) fn find_obvious_leaks(root: &Path, sanitizer: &Sanitizer) -> Vec<String> {
    let user_patterns: Vec<Regex> = sanitizer
        .users
        .iter()
        .map(|user| {
            re(&format!(
                "(?<![A-Za-z0-9_.-]){}(?![A-Za-z0-9_.-])",
                fancy_regex::escape(user)
            ))
        })
        .collect();
    let host_pattern = (sanitizer.hostname.len() >= 3)
        .then(|| re(&format!("(?i){}", fancy_regex::escape(&sanitizer.hostname))));
    let forbidden = [
        (
            "unredacted home path",
            re(r#"/home/(?!sanitized-user(?:/|$))[^/\s:"']+"#),
        ),
        (
            "unredacted macOS user path",
            re(r#"/Users/(?!sanitized-user(?:/|$))[^/\s:"']+"#),
        ),
        (
            "unredacted run user path",
            re(r"/run/user/(?!UID(?:/|$))\d+"),
        ),
        (
            "email address",
            re(r"\b(?!user@example\.invalid\b)[A-Za-z0-9.*%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b"),
        ),
    ];
    let mut leaks = Vec::new();
    let mut files = Vec::new();
    collect_files(root, &mut files, &mut leaks);
    files.sort();
    for path in files {
        let Ok(text) = fs::read_to_string(&path) else {
            leaks.push(format!(
                "{}: unreadable or non-UTF-8 file in sanitized artifact",
                path.display()
            ));
            continue;
        };
        let matches = |pattern: &Regex| match pattern.is_match(&text) {
            Ok(found) => (found, false),
            Err(_) => (true, true),
        };
        for (label, pattern) in &forbidden {
            let (found, errored) = matches(pattern);
            if found {
                let suffix = if errored {
                    " (scan could not complete)"
                } else {
                    ""
                };
                leaks.push(format!("{}: {label}{suffix}", path.display()));
            }
        }
        if user_patterns.iter().any(|pattern| matches(pattern).0) {
            leaks.push(format!(
                "{}: current username still present",
                path.display()
            ));
        }
        if host_pattern
            .as_ref()
            .is_some_and(|pattern| matches(pattern).0)
        {
            leaks.push(format!(
                "{}: current hostname still present",
                path.display()
            ));
        }
    }
    leaks
}

fn collect_files(dir: &Path, files: &mut Vec<PathBuf>, leaks: &mut Vec<String>) {
    match fs::read_dir(dir) {
        Ok(entries) => {
            for entry in entries.flatten() {
                let path = entry.path();
                match entry.file_type() {
                    Ok(kind) if kind.is_dir() => collect_files(&path, files, leaks),
                    Ok(kind) if kind.is_file() => files.push(path),
                    _ => leaks.push(format!(
                        "{}: not a regular file in sanitized artifact",
                        path.display()
                    )),
                }
            }
        }
        Err(error) => leaks.push(format!("{}: cannot be scanned: {error}", dir.display())),
    }
}

/// Refuse an output whose removal or filling could destroy something else.
fn refuse_unsafe_output(input: &Path, output: &Path) -> anyhow::Result<()> {
    let mut protected = vec![input.to_path_buf()];
    protected.extend(std::env::current_dir().and_then(fs::canonicalize));
    protected.extend(
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .and_then(|home| fs::canonicalize(home).ok()),
    );
    for path in &protected {
        ensure!(
            output != path && !path.ancestors().skip(1).any(|ancestor| ancestor == output),
            "--output must not be or contain {}: {}",
            path.display(),
            output.display()
        );
    }
    ensure!(
        !output.ancestors().skip(1).any(|ancestor| ancestor == input),
        "--output must not lie inside --input: {}",
        output.display()
    );
    if !output.exists() {
        return Ok(());
    }
    ensure!(
        output.is_dir(),
        "--output exists and is not a directory: {}",
        output.display()
    );
    let produced: Vec<&str> = JSON_OBJECT_FILES
        .iter()
        .chain(NDJSON_STREAM_FILES)
        .chain(OPTIONAL_TEXT_FILES)
        .copied()
        .collect();
    let mut foreign = Vec::new();
    for entry in fs::read_dir(output)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let regular = entry.file_type().is_ok_and(|kind| kind.is_file());
        if !produced.contains(&name.as_str()) || !regular {
            foreign.push(name);
        }
    }
    foreign.sort();
    ensure!(
        foreign.is_empty(),
        "--output holds files this tool did not write ({}): {}",
        foreign
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join(", "),
        output.display()
    );
    Ok(())
}

pub fn run(args: &SanitizeRunArgs) -> anyhow::Result<()> {
    let sanitizer = Sanitizer::for_this_machine(&args.name)?;
    sanitize_directory(&args.input, &args.output, args.force, &sanitizer)?;
    println!(
        "sanitized run artifact written to {}",
        args.output.display()
    );
    Ok(())
}

/// The campaign's entry: the same sanitizer, the local identity read from this machine.
pub(crate) fn sanitize_for_campaign(raw: &Path, out: &Path, name: &str) -> anyhow::Result<()> {
    let sanitizer = Sanitizer::for_this_machine(name)?;
    sanitize_directory(raw, out, false, &sanitizer)
}

pub(crate) fn sanitize_directory(
    input: &Path,
    output: &Path,
    force: bool,
    sanitizer: &Sanitizer,
) -> anyhow::Result<()> {
    let input = fs::canonicalize(input)
        .with_context(|| format!("--input is not readable: {}", input.display()))?;
    ensure!(
        input.is_dir(),
        "--input is not a directory: {}",
        input.display()
    );
    let output = if output.exists() {
        fs::canonicalize(output)?
    } else {
        let parent = output
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        fs::canonicalize(parent)?.join(output.file_name().context("--output has no file name")?)
    };
    refuse_unsafe_output(&input, &output)?;
    ensure!(
        force || !output.exists(),
        "--output already exists: {}; pass --force to replace it",
        output.display()
    );
    // Everything is written and scanned beside the output and only then moved into place, so a failure publishes nothing
    // and keeps whatever was there.
    let staging = sibling(&output, "staging")?;
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&staging)
        .with_context(|| format!("cannot create {}", staging.display()))?;
    let published = write_sanitized(&input, &staging, sanitizer)
        .and_then(|()| publish(&staging, &output, force));
    if published.is_err() {
        // The failure being returned matters more than a leftover private directory.
        let _ = fs::remove_dir_all(&staging);
    }
    published
}

fn sibling(output: &Path, what: &str) -> anyhow::Result<PathBuf> {
    let name = output.file_name().context("--output has no file name")?;
    Ok(output.with_file_name(format!(
        ".{}.{what}-{}",
        name.to_string_lossy(),
        std::process::id()
    )))
}

fn publish(staging: &Path, output: &Path, force: bool) -> anyhow::Result<()> {
    // No-replace first: a destination that appears while staging is never overwritten without --force.
    match crate::evidence_bundle::export::publish_no_replace(staging, output) {
        Err(error) if force && error.kind() == std::io::ErrorKind::AlreadyExists => {}
        other => return Ok(other?),
    }
    let previous = sibling(output, "previous")?;
    fs::rename(output, &previous)?;
    if let Err(error) = fs::rename(staging, output) {
        fs::rename(&previous, output)?;
        return Err(error.into());
    }
    Ok(fs::remove_dir_all(previous)?)
}

/// The text of a recorded artifact, `None` when the run has no such file. A link, a special file or an oversized one is
/// refused.
fn read_input(path: &Path) -> anyhow::Result<Option<String>> {
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("cannot open {}", path.display()));
        }
    };
    ensure!(
        file.metadata()?.is_file(),
        "{} is not a regular file",
        path.display()
    );
    let mut text = String::new();
    file.take(MAX_INPUT_BYTES + 1)
        .read_to_string(&mut text)
        .with_context(|| format!("failed to read {}", path.display()))?;
    ensure!(
        text.len() as u64 <= MAX_INPUT_BYTES,
        "{} is larger than the sanitizer accepts",
        path.display()
    );
    Ok(Some(text))
}

fn write_sanitized(input: &Path, output: &Path, sanitizer: &Sanitizer) -> anyhow::Result<()> {
    let mut copied = false;
    for name in JSON_OBJECT_FILES {
        let source = input.join(name);
        if let Some(recorded) = read_input(&source)? {
            let value: Value = serde_json::from_str(&recorded)
                .with_context(|| format!("failed to parse {}", source.display()))?;
            let mut text = serde_json::to_string_pretty(&sanitizer.json(value, None))?;
            text.push('\n');
            fs::write(output.join(name), text)?;
            copied = true;
        }
    }
    for name in NDJSON_STREAM_FILES {
        let source = input.join(name);
        if let Some(recorded) = read_input(&source)? {
            let mut out = String::new();
            for (index, line) in recorded.lines().enumerate() {
                if line.trim().is_empty() {
                    continue;
                }
                let value: Value = serde_json::from_str(line.trim()).with_context(|| {
                    format!("failed to parse NDJSON {}:{}", source.display(), index + 1)
                })?;
                out.push_str(&serde_json::to_string(&sanitizer.json(value, None))?);
                out.push('\n');
            }
            fs::write(output.join(name), out)?;
            copied = true;
        }
    }
    for name in OPTIONAL_TEXT_FILES {
        let source = input.join(name);
        if let Some(recorded) = read_input(&source)? {
            let text = sanitizer.string(&recorded, Some(name)).unwrap_or_default();
            fs::write(output.join(name), text)?;
            copied = true;
        }
    }
    if !copied {
        bail!(
            "no recognized stutter artifact files found in {}",
            input.display()
        );
    }
    ensure!(
        output.join("session.json").exists(),
        "sanitized output is missing required session.json: {}",
        output.display()
    );
    let leaks = find_obvious_leaks(output, sanitizer);
    if !leaks.is_empty() {
        bail!(
            "sanitized output still contains obvious private data:\n{}",
            leaks
                .iter()
                .map(|leak| format!("  - {leak}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
    Ok(())
}

/// An account or host name too short to tell from ordinary text cannot be redacted, and one that is not redacted would be
/// published: refuse instead (P-01). `root` is the one account that is never a private name.
fn check_identity(account: &str, hostname: &str) -> anyhow::Result<()> {
    ensure!(
        account == "root" || account.len() >= MIN_NAME,
        "the account name is too short to redact: refusing to sanitize"
    );
    ensure!(
        hostname.len() >= MIN_NAME,
        "the host name is too short to redact: refusing to sanitize"
    );
    Ok(())
}
#[cfg(test)]
mod tests;
