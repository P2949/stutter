//! Fail-closed privacy handling for publishable evidence.
//! Order is: sanitize (explicit, documented placeholders), then scan; any finding
//! after sanitization is an error. The provenance fields of `environment.json`
//! (kernel, distribution, CPU and compiler) keep their values because of where
//! they are, not what they spell: the same word anywhere else is redacted.
use std::{borrow::Cow, collections::BTreeSet, sync::LazyLock};

use fancy_regex::Regex;

use super::sha256::sha256_hex;
use crate::sanitize_run::redact_identifiers;

/// Placeholders and what they replace; recorded in every receipt.
pub(crate) const PLACEHOLDERS: [(&str, &str); 11] = [
    ("<PATH>", "path under no published system root"),
    (
        "<MOUNT>",
        "path under /mnt, /media, /run/media, /srv or /data",
    ),
    ("<WINDOWS_PATH>", "path with a drive letter"),
    ("<RUNTIME>", "per-user runtime directory under /run/user"),
    ("sanitized-secret", "token, ticket or client secret"),
    ("<EVIDENCE_DIR>", "absolute directory of the raw evidence"),
    ("<CHECKOUT>", "absolute repository checkout path"),
    ("<HOME>", "home directory"),
    ("<TMP>", "temporary directory prefix"),
    ("<USER>", "local account name"),
    ("<HOST>", "local hostname"),
];
const EMAIL_PLACEHOLDER: &str = "<EMAIL>";

/// A directory name may hold spaces, apostrophes, commas and colons, so a path runs to a double quote, an escaped
/// end of string or line, or the end of the line. What follows it on the line may be lost, never published.
static MOUNT_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:(?<![A-Za-z0-9._\-])(?<![A-Z_]>)|(?<=-[IL]))/(?:run/media|mnt|media|srv|data)/",
        r#"(?:(?!\\+["nr])[^"\n])+"#,
    ))
    .expect("a fixed pattern compiles")
});

/// An absolute path under no root that describes the system rather than its owner: what is published is listed, and
/// everything else is taken out to the end of its quotes or line.
static UNLISTED_PATH: LazyLock<Regex> = LazyLock::new(|| {
    let start = concat!(
        r"(?:(?<![A-Za-z0-9._}\-/<])(?<![A-Z_]>)|(?<=file://)|(?<=-[IL]))",
        r"(?:(?<![A-Za-z]:)//+|/)",
    );
    let listed = concat!(
        r"(?!(?:nix|proc|sys|dev|usr|etc|bin|sbin|lib|lib64|boot|build|org|var/lib/stutter",
        r"|run/current-system|run/booted-system|run/wrappers|run/stutter|system\.slice|user\.slice",
        r"|init\.scope)(?![A-Za-z0-9_.\-]))",
    );
    // A path of two or more parts runs to the end of its quotes or line; one of a single part only where a value
    // starts.
    Regex::new(&format!(
        r#"{start}{listed}[^/\s"\\<>|][^/"\n\\<>]{{0,80}}/(?:(?!\\+["nr])[^"\n])*|(?<=[="'])/{listed}[^/\s"'\\<>]+(?=["'\s]|$)"#
    ))
    .expect("a fixed pattern compiles")
});

/// A secret whose name and value stand on different lines, as a pretty-printed argument list or a shell
/// continuation puts them.
static SECRET_SPLIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?i)({SECRET_NAME}[\\"' \t=:,]*\r?\n[\\"' \t=:,\r\n]*)(?!sanitized-secret|null\b|true\b|false\b|--|[{{}}\[\]<])((?:[^\s\\"',\]}}]|,(?![\s"'}}\]])){{4,}})"#
    ))
    .expect("a fixed pattern compiles")
});

/// A drive letter and what follows it, such as a Wine path to the host's files.
static WINDOWS_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?<![A-Za-z0-9])[A-Za-z]:(?:\\{1,4}(?![nrt](?![A-Za-z]))|/(?!/))(?:(?!\\+")[^"\n])+"#,
    )
    .expect("a fixed pattern compiles")
});

static RUNTIME_DIR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"/run/user/[0-9]+").expect("a fixed pattern compiles"));

/// What names a secret: an option, a compound key, an environment variable or a quoted key.
const SECRET_NAME: &str = concat!(
    r"(?:--(?:[a-z0-9]+-)*(?:token|secret|password|passwd|cookie)|--(?:api-)?key",
    r"|(?:auth|access|refresh|client|api|session|bearer)[-_]?(?:token|secret|key|ticket|cookie)",
    r"|(?-i:[A-Z][A-Z0-9]*_(?:TOKEN|SECRET|PASSWORD|PASSWD|KEY|COOKIE))",
    r#"|(?<=["\\])(?:token|secret|password|passwd)(?=\\*["']))"#,
    r"(?![-_a-z0-9])",
);

/// A quoted secret, which may hold spaces. Group 1 is what stays.
static SECRET_QUOTED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?i)({SECRET_NAME}(?:\\*["'])?[ \t]*[=:, ][ \t]*\\*["'])(?!sanitized-secret|--|[{{\[<])(?:(?<=")[^"\\\n]{{4,}}(?=\\*")|(?<=')[^'\\\n]{{4,}}(?=\\*'))"#
    ))
    .expect("a fixed pattern compiles")
});

/// A secret given to a named option or key, in one word or in the next: `--auth-token X`,
/// `["--auth-token","X"]`, `"api_key": "X"`, escaped or not. Group 1 is what stays.
static SECRET_VALUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?i)({SECRET_NAME}[\\"' \t=:,]+)(?!sanitized-secret|null\b|true\b|false\b|--|[{{\[<])((?:[^\s\\"',\]}}]|,(?![\s"'}}\]])|'(?![\s,;)\]}}"']|$)){{4,}})"#
    ))
    .expect("a fixed pattern compiles")
});

/// Any key ending in a secret's name, such as `github_token=` or `"idToken":`, assigned with `=` or `:`.
static SECRET_ASSIGNED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?i)((?:token|secret|password|passwd)\\*["']?[ \t]*[=:][ \t]*\\*["']?)"#,
        r#"(?!sanitized-secret|null\b|true\b|false\b|[{\[<\\"'])"#,
        r#"((?:[^\s\\"',\]}]|,(?![\s"'}\]])|'(?![\s,;)\]}"']|$)){4,})"#,
    ))
    .expect("a fixed pattern compiles")
});

/// A cookie header's whole value.
static COOKIE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?i)((?<![A-Za-z0-9_])cookie\\*["']?[ \t]*:[ \t]*\\*["']?)"#,
        r#"(?!sanitized-secret|null\b|[{\[<\\"' \t])([^"\\\n]{4,})"#,
    ))
    .expect("a fixed pattern compiles")
});

/// What follows an authorization scheme.
static AUTHORIZATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?i)(authorization\\*["']?[ \t]*[:=][ \t]*\\*["']?(?:(?:basic|bearer|token)[ \t]+)?)"#,
        r#"(?!sanitized-secret|basic\b|bearer\b|token\b|null\b|[{\[<\\"'])((?:[^\s\\"',]|'(?![\s,;)\]}"']|$)){4,})"#,
    ))
    .expect("a fixed pattern compiles")
});

/// The user and password of a URL.
static URL_CREDENTIALS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"([A-Za-z][A-Za-z0-9+.-]*://)(?!sanitized-secret@)[^/\s:@"']*:[^/\s@"']+@"#)
        .expect("a fixed pattern compiles")
});

/// Whether the text before `start` ends in an escape, whose last letter or digit is not part of a word.
fn after_escape(bytes: &[u8], start: usize) -> bool {
    let before = &bytes[..start];
    matches!(before, [.., b'\\', b'n' | b't' | b'r'])
        || matches!(before, [.., b'\\', b'x', a, b] if a.is_ascii_hexdigit() && b.is_ascii_hexdigit())
        || matches!(before, [.., b'%', a, b] if a.is_ascii_hexdigit() && b.is_ascii_hexdigit())
        || (before.len() >= 6
            && before[before.len() - 6..].starts_with(b"\\u")
            && before[before.len() - 4..].iter().all(u8::is_ascii_hexdigit))
}

/// The text as a reader would decode it, so that an escaped separator or letter cannot hide a marker.
fn decoded(line: &str) -> Cow<'_, str> {
    if !line.contains('\\') && !line.contains('%') {
        return Cow::Borrowed(line);
    }
    let mut text = line
        .replace("\\/", "/")
        .replace("%2F", "/")
        .replace("%2f", "/");
    while let Some(at) = text.find("\\u00") {
        let Some(character) = text
            .get(at + 4..at + 6)
            .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        else {
            break;
        };
        text.replace_range(at..at + 6, char::from(character).to_string().as_str());
    }
    Cow::Owned(text)
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Redactor {
    paths: Vec<(String, &'static str)>,
    users: Vec<String>,
    host: Option<String>,
}

/// Replaces `needle`, in any ASCII case, wherever no letter or digit adjoins it (so `p29` does not hit `p2949`,
/// but `p2949_home` and `p2949-pc` do not hide it).
fn replace_name(text: &str, needle: &str, replacement: &str) -> String {
    let bytes = text.as_bytes();
    let lower = text.to_ascii_lowercase();
    let needle = needle.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for (start, found) in lower.match_indices(&needle) {
        let end = start + found.len();
        let joined_before =
            start > 0 && bytes[start - 1].is_ascii_alphanumeric() && !after_escape(bytes, start);
        let joined_after = end < bytes.len() && bytes[end].is_ascii_alphanumeric();
        // A placeholder that spells the name is not the name.
        let placeholder = start > 0 && text.get(start - 1..=end) == Some(replacement);
        if !joined_before && !joined_after && !placeholder {
            out.push_str(&text[copied..start]);
            out.push_str(replacement);
            copied = end;
        }
    }
    out.push_str(&text[copied..]);
    out
}

fn replace_emails(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('@') {
        let local_start = rest[..at]
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || "._%+-".contains(c)))
            .map_or(0, |index| index + 1);
        let domain = &rest[at + 1..];
        let domain_len = domain
            .find(|c: char| !(c.is_ascii_alphanumeric() || ".-".contains(c)))
            .unwrap_or(domain.len());
        let domain_part = domain[..domain_len].trim_end_matches('.');
        if local_start < at && domain_part.contains('.') && !domain_part.starts_with('.') {
            out.push_str(&rest[..local_start]);
            out.push_str(EMAIL_PLACEHOLDER);
            rest = &rest[at + 1 + domain_part.len()..];
        } else {
            out.push_str(&rest[..=at]);
            rest = &rest[at + 1..];
        }
    }
    out.push_str(rest);
    out
}

impl Redactor {
    /// Captures the local identity of the machine that produced the evidence.
    pub(crate) fn for_machine(
        raw_dir: &str,
        checkout: &str,
        homes: &[&str],
        users: &[String],
        host: Option<&str>,
    ) -> Self {
        let mut paths = vec![
            (raw_dir.to_owned(), "<EVIDENCE_DIR>"),
            (checkout.to_owned(), "<CHECKOUT>"),
        ];
        for home in homes.iter().filter(|home| home.len() > 1) {
            paths.push(((*home).to_owned(), "<HOME>"));
        }
        paths.sort_by_key(|(path, _)| std::cmp::Reverse(path.len()));
        // `local_identity` refuses names too short to redact, so none is dropped for its length here.
        let keep = |value: &str| (value != "root" && !value.is_empty()).then(|| value.to_owned());
        let mut users: Vec<String> = users.iter().filter_map(|user| keep(user)).collect();
        users.sort_by_key(|user| std::cmp::Reverse(user.len()));
        users.dedup();
        Self {
            paths,
            users,
            host: host.and_then(keep),
        }
    }

    pub(crate) fn sanitize(&self, text: &str) -> String {
        let mut text = text.to_owned();
        for (path, placeholder) in &self.paths {
            text = text.replace(path.trim_end_matches('/'), placeholder);
        }
        text = text.replace("/tmp/", "<TMP>/");
        text = URL_CREDENTIALS
            .replace_all(&text, "${1}sanitized-secret@")
            .into_owned();
        text = AUTHORIZATION
            .replace_all(&text, "${1}sanitized-secret")
            .into_owned();
        text = redact_identifiers(&text);
        for secret in [
            &SECRET_QUOTED,
            &SECRET_VALUE,
            &SECRET_SPLIT,
            &SECRET_ASSIGNED,
            &COOKIE,
        ] {
            text = secret
                .replace_all(&text, "${1}sanitized-secret")
                .into_owned();
        }
        text = RUNTIME_DIR.replace_all(&text, "<RUNTIME>").into_owned();
        text = MOUNT_PATH.replace_all(&text, "<MOUNT>").into_owned();
        text = WINDOWS_PATH
            .replace_all(&text, "<WINDOWS_PATH>")
            .into_owned();
        for user in &self.users {
            text = replace_name(&text, user, "<USER>");
        }
        if let Some(host) = &self.host {
            text = replace_name(&text, host, "<HOST>");
        }
        text = UNLISTED_PATH.replace_all(&text, "<PATH>").into_owned();
        replace_emails(&text)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Finding {
    pub kind: &'static str,
    pub line: usize,
}

const CASE_INSENSITIVE_MARKERS: [(&str, &str); 22] = [
    ("password", "credential"),
    ("passwd", "credential"),
    ("secret_key", "credential"),
    ("api_key", "credential"),
    ("apikey", "credential"),
    ("private_key", "credential"),
    ("authorization: bearer", "credential"),
    ("ghp_", "credential"),
    ("github_pat_", "credential"),
    ("xoxb-", "credential"),
    ("-----begin", "key-material"),
    ("ssh-rsa", "ssh"),
    ("ssh-ed25519", "ssh"),
    ("ssh_auth_sock", "ssh"),
    ("known_hosts", "ssh"),
    ("id_rsa", "ssh"),
    ("id_ed25519", "ssh"),
    (".ssh/", "ssh"),
    ("/home/", "home-path"),
    ("/root/", "home-path"),
    ("/users/", "home-path"),
    ("/tmp/", "tmp-path"),
];
const ENVIRONMENT_KEYS: [&str; 11] = [
    "HOME=",
    "USER=",
    "LOGNAME=",
    "PWD=",
    "OLDPWD=",
    "XDG_RUNTIME_DIR=",
    "XAUTHORITY=",
    "DBUS_SESSION_BUS_ADDRESS=",
    "SHELL=",
    "HOSTNAME=",
    "PATH=",
];

fn contains_aws_key(line: &str) -> bool {
    line.match_indices("AKIA").any(|(start, _)| {
        line.as_bytes()
            .get(start + 4..start + 20)
            .is_some_and(|rest| {
                rest.iter()
                    .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
            })
    })
}

fn contains_email(line: &str) -> bool {
    replace_emails(line) != line
}

/// Scans already-sanitized text. `literal_hashes` come only from receipts of older bundles, which published
/// digests of the local names; every identifier-like token is then hashed and compared.
pub(crate) fn scan(text: &str, literal_hashes: &BTreeSet<String>) -> Vec<Finding> {
    let mut findings = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line_number = index + 1;
        let line = &*decoded(line);
        let lower = line.to_ascii_lowercase();
        let mut push = |kind| {
            findings.push(Finding {
                kind,
                line: line_number,
            })
        };
        for (marker, kind) in CASE_INSENSITIVE_MARKERS {
            if lower.contains(marker) {
                push(kind);
            }
        }
        if ENVIRONMENT_KEYS.iter().any(|key| {
            line.match_indices(key).any(|(start, _)| {
                start == 0
                    || !line.as_bytes()[start - 1].is_ascii_alphanumeric()
                        && line.as_bytes()[start - 1] != b'_'
            })
        }) {
            push("environment-dump");
        }
        if contains_aws_key(line) {
            push("credential");
        }
        if line.contains("eyJ") && line.matches('.').count() >= 2 && line.contains("eyJ") {
            let token = line
                .split(|c: char| !(c.is_ascii_alphanumeric() || "._-".contains(c)))
                .any(|part| part.starts_with("eyJ") && part.matches('.').count() == 2);
            if token {
                push("credential");
            }
        }
        if redact_identifiers(line) != line {
            push("account-identifier-or-secret");
        }
        let secrets = [
            &SECRET_QUOTED,
            &SECRET_VALUE,
            &SECRET_ASSIGNED,
            &COOKIE,
            &AUTHORIZATION,
            &URL_CREDENTIALS,
        ];
        if secrets
            .iter()
            .any(|secret| secret.is_match(line).unwrap_or(true))
        {
            push("credential");
        }
        if WINDOWS_PATH.is_match(line).unwrap_or(true) {
            push("windows-path");
        }
        if RUNTIME_DIR.is_match(line).unwrap_or(true) {
            push("runtime-path");
        }
        if MOUNT_PATH.is_match(line).unwrap_or(true) {
            push("mount-path");
        }
        if UNLISTED_PATH.is_match(line).unwrap_or(true) {
            push("unlisted-path");
        }
        if contains_email(line) {
            push("email");
        }
        if !literal_hashes.is_empty()
            && line
                .split(|c: char| !(c.is_ascii_alphanumeric() || "_-.".contains(c)))
                .filter(|token| token.len() >= 3)
                .any(|token| literal_hashes.contains(&sha256_hex(token.as_bytes())))
        {
            push("local-identity");
        }
    }
    // Line by line cannot see a name and its value on two lines.
    for found in SECRET_SPLIT.find_iter(text) {
        findings.push(Finding {
            kind: "credential",
            line: found.map_or(0, |found| text[..found.start()].lines().count().max(1)),
        });
    }
    findings.sort_by_key(|finding| (finding.line, finding.kind));
    findings.dedup();
    findings
}

#[cfg(test)]
mod tests {
    use super::*;

    fn redactor() -> Redactor {
        Redactor::for_machine(
            "/tmp/run/evidence",
            "/home/alice/src/stutter",
            &["/home/alice"],
            &["alice".to_owned()],
            Some("workstation"),
        )
    }

    #[test]
    fn sanitization_uses_documented_placeholders_and_whole_tokens() {
        let redactor = redactor();
        let text = "/tmp/run/evidence/a.json /home/alice/src/stutter/x /home/alice/.local alice \
                    workstation alicedata bob@example.org /tmp/other";
        let clean = redactor.sanitize(text);
        assert_eq!(
            clean,
            "<EVIDENCE_DIR>/a.json <CHECKOUT>/x <HOME>/.local <USER> <HOST> alicedata <EMAIL> <TMP>/other"
        );
        assert!(scan(&clean, &BTreeSet::new()).is_empty());
    }

    /// A52-06: a name that is also a distribution or CPU word is still a name everywhere outside provenance.
    #[test]
    fn a_name_equal_to_a_provenance_word_is_redacted_wherever_it_appears() {
        let redactor = Redactor::for_machine("/r", "/c", &[], &["nixos".to_owned()], Some("nixos"));
        assert_eq!(
            redactor.sanitize("owner=nixos nixos_notes.txt NixOS"),
            "owner=<USER> <USER>_notes.txt <USER>"
        );
    }

    #[test]
    fn split_quoted_and_escaped_secrets_and_runtime_paths_do_not_survive() {
        for text in [
            r#"["--auth-token","DUMMYVALUE123"]"#,
            "game --auth-token DUMMYVALUE123 --fast",
            "--token=DUMMYVALUE123",
            r#"{"argv":"[\"--auth-token\",\"DUMMYVALUE123\"]"}"#,
            r#""Api-Key": "DUMMYVALUE123""#,
            "SESSION_TICKET='DUMMYVALUE123'",
        ] {
            assert!(!scan(text, &BTreeSet::new()).is_empty(), "{text}");
            let clean = redactor().sanitize(text);
            assert!(!clean.contains("DUMMYVALUE123"), "{clean}");
            assert!(scan(&clean, &BTreeSet::new()).is_empty(), "{clean}");
        }
        let path = "/run/user/1234/private/session file:///run/user/1234/x";
        assert!(!scan(path, &BTreeSet::new()).is_empty());
        assert_eq!(
            redactor().sanitize(path),
            "<RUNTIME>/private/session file://<RUNTIME>/x"
        );
        // Forms the redactor does not rewrite are refused, not published.
        for text in [
            r"\/home\/bob\/x",
            "file:%2F%2F%2Fhome%2Fbob",
            r"\u002fhome\u002fbob",
        ] {
            assert!(
                !scan(&redactor().sanitize(text), &BTreeSet::new()).is_empty(),
                "{text}"
            );
        }
        assert!(
            !redactor()
                .sanitize(r"\u002d-auth-token DUMMYVALUE123")
                .contains("DUMMY")
        );
        for text in [
            "auth_key_present: false",
            "the session token expired",
            r#""token": {"kind":"cpu-affinity-restore-file"}"#,
        ] {
            assert!(scan(text, &BTreeSet::new()).is_empty(), "{text}");
        }
    }

    /// A52-06 review: the forms that came through unchanged.
    #[test]
    fn paths_with_spaces_escaped_names_and_other_secret_forms_do_not_survive() {
        for (text, leaked) in [
            (
                "exe=/mnt/Games SSD/Steam Library/Cyberpunk 2077/x.exe",
                "Library",
            ),
            (r#""cwd":"/srv/private share/holiday""#, "holiday"),
            ("/data/My Saves/slot", "Saves"),
            (r#"cmd Z:\\home\\someone\\My Games\\x.exe"#, "Games"),
            (r"first line\nalice wrote", "alice"),
            ("url=file%3A%20alice%20x", "alice"),
            (r"\u0022alice\u0022", "alice"),
            ("GITHUB_TOKEN=DUMMYVALUE123", "DUMMYVALUE"),
            ("DISCORD_TOKEN: DUMMYVALUE123", "DUMMYVALUE"),
            ("gh --github-token DUMMYVALUE123", "DUMMYVALUE"),
            (r#"{"token":"DUMMYVALUE123"}"#, "DUMMYVALUE"),
            (r#"{"body":"{\"secret\":\"DUMMYVALUE123\"}"}"#, "DUMMYVALUE"),
            ("Authorization: Basic DUMMYVALUE123=", "DUMMYVALUE"),
            ("https://bob:DUMMYVALUE123@example.org/x", "DUMMYVALUE"),
            (r#"SESSION_TOKEN="correct horse battery""#, "horse"),
            ("--client-secret -DUMMYVALUE123", "DUMMYVALUE"),
            ("/mnt/Games/Marvel's Spider-Man/save.dat", "Spider"),
            ("/mnt/lib/Middle-earth: Shadow of War/x", "Shadow"),
            ("/mnt/lib/Me, Myself/diary", "diary"),
            ("cc -I/mnt/private/x", "private"),
            (r"unit app-\x2dalice.scope", "alice"),
            (r#"{"github_token":"DUMMYVALUE123"}"#, "DUMMYVALUE"),
            ("discord_token=DUMMYVALUE123", "DUMMYVALUE"),
            (r#""idToken": "DUMMYVALUE123""#, "DUMMYVALUE"),
            ("Cookie: sid=DUMMYVALUE123", "DUMMYVALUE"),
            ("Authorization: DUMMYVALUE123", "DUMMYVALUE"),
            ("--token=abcd,EFGH5678", "EFGH"),
            ("--auth-token ab,cdefgh12", "cdefgh"),
        ] {
            // A name is known only here; every other form is also refused unsanitized.
            if leaked != "alice" {
                assert!(!scan(text, &BTreeSet::new()).is_empty(), "{text}");
            }
            let clean = redactor().sanitize(text);
            assert!(!clean.contains(leaked), "{text} -> {clean}");
            assert!(scan(&clean, &BTreeSet::new()).is_empty(), "{clean}");
            assert_eq!(redactor().sanitize(&clean), clean);
        }
        // What is not a path or a secret stays.
        for text in [
            "warning: a token expired",
            "see https://example.org:443/a@b",
            "kernel/sched/core.c:12 ratio 3:1",
            r#"{"note":"error:\n next"}"#,
        ] {
            assert_eq!(redactor().sanitize(text), text);
        }
        assert_eq!(
            redactor().sanitize("a \"/mnt/games/x\" --fast z=1"),
            "a \"<MOUNT>\" --fast z=1"
        );
    }

    #[test]
    fn names_joined_by_punctuation_and_identifiers_do_not_survive() {
        let text = "alice_home host=workstation-2 Alice.slice userdata/12345678 -accountid 12345678 \
                    \"-steamid\",\"76561198000000001\" /mnt/games/x /run/media/alice/disk \
                    STEAM_ACCESS_TOKEN=abcdef0123456789";
        assert!(!scan(text, &BTreeSet::new()).is_empty());
        let clean = redactor().sanitize(text);
        assert_eq!(
            clean,
            "<USER>_home host=<HOST>-2 <USER>.slice userdata/0 -accountid 0 \
             \"-steamid\",\"0\" <MOUNT>"
        );
        assert!(scan(&clean, &BTreeSet::new()).is_empty());
    }

    #[test]
    fn a_path_under_no_listed_root_is_not_published() {
        for (text, clean) in [
            ("cwd=/opt/games/holiday photos", "cwd=<PATH>"),
            (
                r#"{"path":"/vault/private/x","n":1}"#,
                r#"{"path":"<PATH>","n":1}"#,
            ),
            ("file:///opt/private/x", "file://<PATH>"),
            ("PATH_LIST=ab:/opt/private/x", "PATH_LIST=ab:<PATH>"),
            ("/var/log/private", "<PATH>"),
            ("/running/private/x", "<PATH>"),
        ] {
            assert_eq!(redactor().sanitize(text), clean, "{text}");
        }
        for text in [
            "/nix/store/abc-x/bin/x /proc/12/status /sys/class/drm /dev/nvme0n1",
            "/user.slice/user-1000.slice/app.scope /org/freedesktop/systemd1",
            "/var/lib/stutter/x /run/current-system/sw/bin/nix",
            "see https://example.org/a/b and 8/8 of a/b/c",
        ] {
            assert_eq!(redactor().sanitize(text), text);
        }
    }

    /// The third review's forms that came through unchanged.
    #[test]
    fn split_lines_apostrophes_and_odd_path_forms_do_not_survive() {
        for (text, leaked) in [
            ("\"--auth-token\",\n  \"DUMMYVALUE123\"", "DUMMYVALUE"),
            ("game --auth-token \\\n  DUMMYVALUE123", "DUMMYVALUE"),
            (r#"{"token":"abc'defghij"}"#, "defghij"),
            (r#"GITHUB_TOKEN="ab'cdefghij""#, "cdefghij"),
            (r#"{"client_secret":"abcd'EFGHIJKL"}"#, "EFGHIJKL"),
            ("cwd /Games SSD/holiday/save", "holiday"),
            ("/Bob's Stuff/diary", "diary"),
            ("//opt/private/x", "private"),
            ("cwd=/vault", "vault"),
            ("cc -L/opt/private/lib", "private"),
            ("x 2>/opt/private/log", "private"),
            ("x 2>/mnt/private/log", "private"),
        ] {
            let clean = redactor().sanitize(text);
            assert!(!clean.contains(leaked), "{text} -> {clean}");
            assert!(scan(&clean, &BTreeSet::new()).is_empty(), "{clean}");
            assert_eq!(redactor().sanitize(&clean), clean);
        }
        for text in [r"\/opt\/private\/x", "%2Fopt%2Fprivate"] {
            assert!(!scan(text, &BTreeSet::new()).is_empty(), "{text}");
        }
        let command = r#"{"cmd": "wine \"Z:\\games\\x.exe\" -v"}"#;
        let clean = redactor().sanitize(command);
        assert_eq!(clean, r#"{"cmd": "wine \"<WINDOWS_PATH>\" -v"}"#);
        let named_user = Redactor::for_machine("/r", "/c", &[], &["user".to_owned()], Some("host"));
        let once = named_user.sanitize("user@x /user.slice/a host");
        assert_eq!(named_user.sanitize(&once), once);
    }

    #[test]
    fn scanner_rejects_every_forbidden_class() {
        let hashes = BTreeSet::from([sha256_hex(b"alice")]);
        for (text, kind) in [
            ("path /home/bob/x", "home-path"),
            ("path /root/x", "home-path"),
            ("scratch /tmp/x", "tmp-path"),
            ("mail someone@example.org", "email"),
            ("password=hunter2", "credential"),
            ("ghp_abcdefghijklmnopqrstuvwxyz0123456789", "credential"),
            ("key AKIAABCDEFGHIJKLMNOP", "credential"),
            ("-----BEGIN OPENSSH PRIVATE KEY-----", "key-material"),
            ("ssh-ed25519 AAAA", "ssh"),
            ("SSH_AUTH_SOCK=/run/x", "ssh"),
            ("HOME=/x", "environment-dump"),
            ("owner alice here", "local-identity"),
            ("jwt eyJhbGciOi.eyJzdWIiOi.c2lnbmF0dXJl", "credential"),
        ] {
            let findings = scan(text, &hashes);
            assert!(
                findings.iter().any(|finding| finding.kind == kind),
                "{text}: {findings:?}"
            );
        }
    }

    #[test]
    fn scanner_accepts_ordinary_evidence_text() {
        let text = "rollback_token present\nPATH_MAX\n\"token\": {\"kind\":\"cpu-affinity-restore-file\"}\n\
                    sched_setaffinity(1, 128, [0]) = 0\n/proc/12/task/12/status\nkernel 6.18.55\nsha 4c72c9c8";
        assert!(scan(text, &BTreeSet::new()).is_empty());
    }
}
