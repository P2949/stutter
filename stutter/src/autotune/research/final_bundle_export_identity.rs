//! Who this machine and account are, and how their names are found in exported text.

/// The local names that must not appear.
#[derive(Clone, Debug, Default)]
pub struct Local {
    pub user: String,
    pub host: String,
}

impl Local {
    /// The account (from the password database, not the environment) and host this process runs
    /// as. Publication is refused when either is unknown: it could not be looked for.
    pub(in super::super::super) fn here() -> anyhow::Result<Self> {
        let passwd = std::fs::read_to_string("/etc/passwd")?;
        let hostname = std::fs::read_to_string("/proc/sys/kernel/hostname")?;
        Self::from_sources(&passwd, crate::syscall::geteuid(), &hostname)
    }

    pub(super) fn from_sources(passwd: &str, uid: u32, hostname: &str) -> anyhow::Result<Self> {
        let user = account_name(passwd, uid)
            .ok_or_else(|| anyhow::anyhow!("no account name for uid {uid} to redact"))?
            .to_owned();
        let host = hostname.trim().to_owned();
        anyhow::ensure!(
            user.len() >= MIN_NAME && host.len() >= MIN_NAME,
            "the account or host name is too short to redact"
        );
        Ok(Self { user, host })
    }
}

/// A shorter name cannot be told from ordinary text.
const MIN_NAME: usize = 2;

pub(super) fn account_name(passwd: &str, uid: u32) -> Option<&str> {
    passwd.lines().find_map(|line| {
        let mut fields = line.split(':');
        let name = fields.next()?;
        (fields.nth(1)?.parse() == Ok(uid)).then_some(name)
    })
}

/// A 32-bit Steam account number: it names the account's `userdata` directory, and follows
/// `accountid` in launch arguments and key-value files.
pub(super) fn steam_account_dirs(text: &str) -> Vec<(usize, usize)> {
    let lower = text.to_ascii_lowercase();
    let mut found = Vec::new();
    let keyed = "=:, \t\"'";
    for (prefix, separators) in [
        ("userdata/", ""),
        ("[u:1:", ""),
        ("steam_0:0:", ""),
        ("steam_0:1:", ""),
        ("steam_1:0:", ""),
        ("steam_1:1:", ""),
        ("account-id", keyed),
        ("accountid", keyed),
        ("account_id", keyed),
        ("steamid", keyed),
        ("steam_id", keyed),
    ] {
        for (at, _) in lower.match_indices(prefix) {
            let mut start = at + prefix.len();
            start += text[start..]
                .bytes()
                .take_while(|byte| separators.as_bytes().contains(byte))
                .count();
            let digits = text[start..].bytes().take_while(u8::is_ascii_digit).count();
            if digits > 0 {
                found.push((start, start + digits));
            }
        }
    }
    found.sort_unstable();
    found
}

/// Dots, dashes and underscores end a word: `account.service`, `host-name_account`.
fn in_name(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
}

/// Where `name` stands as a whole word in `text`.
pub(super) fn words<'a>(text: &'a str, name: &'a str) -> impl Iterator<Item = usize> + 'a {
    let bytes = text.as_bytes();
    // A host or account written in another case is the same one; lowering ASCII keeps every offset.
    let found: Vec<usize> = if name.len() >= MIN_NAME {
        text.to_ascii_lowercase()
            .match_indices(&name.to_ascii_lowercase())
            .map(|(at, _)| at)
            .collect()
    } else {
        Vec::new()
    };
    found.into_iter().filter(move |&at| {
        let end = at + name.len();
        (at == 0 || !in_name(bytes[at - 1])) && (end == bytes.len() || !in_name(bytes[end]))
    })
}

/// A SteamID64: seventeen digits in the individual-account range, standing alone.
pub(super) fn steam_ids(text: &str) -> Vec<usize> {
    let bytes = text.as_bytes();
    text.match_indices("7656119")
        .map(|(at, _)| at)
        .filter(|at| {
            let end = at + 17;
            end <= bytes.len()
                && bytes[*at..end].iter().all(u8::is_ascii_digit)
                && (*at == 0 || !bytes[at - 1].is_ascii_alphanumeric())
                && bytes.get(end).is_none_or(|b| !b.is_ascii_alphanumeric())
        })
        .collect()
}

pub(super) fn emails(text: &str) -> Vec<(usize, usize)> {
    let local = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-');
    text.match_indices('@')
        .filter_map(|(at, _)| {
            let start = text[..at]
                .char_indices()
                .rev()
                .take_while(|(_, c)| local(*c))
                .last()
                .map(|(index, _)| index)?;
            let domain: String = text[at + 1..].chars().take_while(|c| local(*c)).collect();
            let domain = domain.trim_end_matches('.');
            let top = domain.rsplit_once('.')?.1;
            // A unit instance such as `name@user.service` is not an address.
            (top.len() >= 2
                && top.chars().all(|c| c.is_ascii_alphabetic())
                && !matches!(
                    top,
                    "service" | "scope" | "slice" | "socket" | "target" | "mount"
                ))
            .then_some((start, at + 1 + domain.len()))
        })
        .collect()
}
