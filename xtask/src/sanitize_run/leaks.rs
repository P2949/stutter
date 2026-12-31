//! What may not survive sanitizing: the account identifiers the redaction rewrites, and the scan that fails closed over
//! the finished directory.
use super::*;

/// SteamID64s are seventeen digits that start 7656119.
const STEAM_ID64: &str = r"(?<!\d)7656119\d{10}(?!\d)";
/// A non-zero value given to an account or Steam identifier: assigned, passed as the next argument (`-accountid N`),
/// or naming a Steam `userdata` directory.
const ASSIGNED_ID: &str = r#"(?i)((?<![A-Za-z])(?:(?:account|steam)[_-]?id(?:32|64)?(?:["']?\s*[=:,]\s*["']?|["']?\s+["']?)|userdata[/\\]+|\[U:1:|STEAM_[0-5]:[01]:))[1-9]\d*"#;
/// The account's login name, which the client gives to what it starts.
const STEAM_LOGIN: &str =
    r#"(?i)((?<![A-Za-z])Steam(?:App)?User["']?\s*[=:]\s*["']?)(?!sanitized-user)[^\s"',<}\]]+"#;
static STEAM_LOGIN_RE: LazyLock<Regex> = LazyLock::new(|| re(STEAM_LOGIN));
/// A token, ticket or client secret given a value. Rollback `"token": {..}` objects are not one.
const ASSIGNED_SECRET: &str = r#"(?i)((?<![A-Za-z])(?:(?:access|auth|refresh|session|login|api|bearer)[_-]?token|(?:(?:auth|session|app|ownership|encrypted)[_-]?)?ticket|(?:client[_-]?)?secret)["']?\s*[=:]\s*["']?)(?!sanitized-secret)[^\s"',<{}\[\]]{8,}"#;
static ASSIGNED_ID_RE: LazyLock<Regex> = LazyLock::new(|| re(ASSIGNED_ID));
static ASSIGNED_SECRET_RE: LazyLock<Regex> = LazyLock::new(|| re(ASSIGNED_SECRET));
static STEAM_ID64_RE: LazyLock<Regex> = LazyLock::new(|| re(STEAM_ID64));
const ID_KEYS: [&str; 6] = [
    "accountid",
    "account_id",
    "steamid",
    "steam_id",
    "steamid64",
    "steam_id64",
];
/// The sanitizer's own words, which are not a leak even when an account name is part of one.
const PLACEHOLDERS: [&str; 8] = [
    "sanitized-secret",
    "sanitized-steam64",
    "sanitized-user",
    "sanitized-host",
    "user@example.invalid",
    "user@uid.service",
    "user-uid.slice",
    "/run/user/uid",
];

pub(super) fn identifier_key(key: &str) -> bool {
    ID_KEYS.contains(&key.to_lowercase().as_str())
}

/// A JSON key whose string value is a credential.
pub(super) fn secret_key(key: &str) -> bool {
    ["token", "password", "passwd", "cookie"].contains(&key)
        || key.ends_with("ticket")
        || key.ends_with("secret")
        || [
            "access", "auth", "refresh", "session", "login", "api", "bearer",
        ]
        .iter()
        .any(|kind| {
            key.ends_with(&format!("{kind}_token")) || key.ends_with(&format!("{kind}token"))
        })
}

pub(crate) fn redact_identifiers(text: &str) -> String {
    let text = ASSIGNED_SECRET_RE
        .replace_all(text, "${1}sanitized-secret")
        .into_owned();
    let text = ASSIGNED_ID_RE.replace_all(&text, "${1}0").into_owned();
    let text = STEAM_LOGIN_RE
        .replace_all(&text, "${1}sanitized-user")
        .into_owned();
    STEAM_ID64_RE
        .replace_all(&text, "SANITIZED-STEAM64")
        .into_owned()
}

/// What a sanitized directory still shows of the local identity or of private paths. A scan that cannot run is a finding.
pub(crate) fn find_obvious_leaks(root: &Path, sanitizer: &Sanitizer) -> Vec<String> {
    let users: Vec<String> = sanitizer
        .users
        .iter()
        .map(|user| user.to_lowercase())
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
        ("unredacted SteamID64", re(STEAM_ID64)),
        ("unredacted account identifier", re(ASSIGNED_ID)),
        ("unredacted Steam login name", re(STEAM_LOGIN)),
        ("unredacted token or ticket", re(ASSIGNED_SECRET)),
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
        if crate::evidence_bundle::privacy::holds_secret(&text) {
            leaks.push(format!("{}: unredacted secret", path.display()));
        }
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
        // Anywhere at all, inside a longer word too: the redaction only rewrites whole tokens.
        let rest = PLACEHOLDERS
            .iter()
            .fold(text.to_lowercase(), |rest, word| rest.replace(word, " "));
        if users.iter().any(|user| rest.contains(user.as_str())) {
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
            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(error) => {
                        leaks.push(format!("{}: cannot be scanned: {error}", dir.display()));
                        continue;
                    }
                };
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
