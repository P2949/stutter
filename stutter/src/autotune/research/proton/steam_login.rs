//! What the running Steam client says of its own sign-in (Audit 36 section 7). The webhelper's `-steamid=` argument is fixed when
//! the webhelper starts; a client that restores its saved session afterwards keeps `-steamid=0` for its whole life, so that hint
//! alone cannot tell a signed-in client from one that is not. The client's own connection log records each session from its
//! start: the session that began with the running client's exact version, no earlier than the running client process, is the
//! current one, and its logon response and connection state are the client's own account of its sign-in.
use std::{os::fd::AsFd, path::Path};

use super::{MAX_STEAM_CLIENT_FILE, tool::read_trusted_file};

/// How long after the client process starts a session with no settled state is still starting, not unknown.
pub(super) const STARTUP_GRACE_SECONDS: i64 = 120;
const LOG_DIR: &str = "logs";
const LOG_NAME: &str = "connection_log.txt";

/// The client's sign-in, from its own current session. Only `Authenticated` admits; every other state is a typed refusal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SteamLogin {
    /// Signed in: the session's logon response accepted exactly this account, and the session is logged on.
    Authenticated { account: u32 },
    /// The session is logged off, or its logon was refused.
    Unauthenticated,
    /// The session has not yet reached a settled state, within the startup grace.
    Starting,
    /// No current session can be bound to the running client, or its record is ambiguous.
    Unknown,
}

impl SteamLogin {
    /// The typed admission blocker for a client that is not signed in.
    pub(crate) fn blocker(self) -> &'static str {
        match self {
            Self::Authenticated { .. } => "Ready",
            Self::Unauthenticated => "BlockedSteamLogin",
            Self::Starting => "BlockedSteamStarting",
            Self::Unknown => "BlockedSteamLoginUnknown",
        }
    }
}

/// `[YYYY-MM-DD HH:MM:SS] rest` as the timestamp text and the rest.
fn stamped(line: &str) -> Option<(&str, &str)> {
    let line = line.strip_prefix('[')?;
    let (stamp, rest) = line.split_at_checked(19)?;
    Some((stamp, rest.strip_prefix("] ")?))
}

/// The host's local time of a log stamp.
pub(super) fn local_stamp(stamp: &str) -> Option<i64> {
    let bytes = stamp.as_bytes();
    if bytes.len() != 19 || bytes[4] != b'-' || bytes[7] != b'-' || bytes[10] != b' ' {
        return None;
    }
    let field = |range: std::ops::Range<usize>| stamp.get(range)?.parse::<u32>().ok();
    crate::syscall::local_time_to_unix(
        i32::try_from(field(0..4)?).ok()?,
        field(5..7)?,
        field(8..10)?,
        field(11..13)?,
        field(14..16)?,
        field(17..19)?,
    )
}

/// The account a logon response names, and whether it was accepted: `RecvMsgClientLogOnResponse() : [U:1:N] 'OK'`.
fn logon_response(rest: &str) -> Option<(Option<u32>, bool)> {
    let (_, response) = rest.split_once("RecvMsgClientLogOnResponse() : ")?;
    if response.starts_with("processing complete") {
        return None;
    }
    let account = response
        .strip_prefix("[U:1:")
        .and_then(|tail| tail.split_once(']'))
        .and_then(|(digits, _)| digits.parse::<u32>().ok())
        .filter(|account| *account != 0);
    let accepted = response.trim_end().ends_with("'OK'");
    Some((account, accepted))
}

/// The connection state a session line carries: `[Logged On, 4, 7] ...`.
fn state(rest: &str) -> Option<&str> {
    let (state, _) = rest.strip_prefix('[')?.split_once(", ")?;
    matches!(
        state,
        "Logged On" | "Logged Off" | "Logging On" | "Logging Off" | "Connecting"
    )
    .then_some(state)
}

/// The sign-in the log records for the current client session. `client_started` is when the running client process started and
/// `now` the time of this look, both Unix seconds; `to_unix` reads a log stamp.
pub(super) fn observe(
    log: &str,
    build_id: u64,
    client_started: i64,
    now: i64,
    to_unix: impl Fn(&str) -> Option<i64>,
) -> SteamLogin {
    let starting = || {
        if now.saturating_sub(client_started) <= STARTUP_GRACE_SECONDS {
            SteamLogin::Starting
        } else {
            SteamLogin::Unknown
        }
    };
    let lines: Vec<(&str, &str)> = log.lines().filter_map(stamped).collect();
    // The session the running client began: its version line, stamped no earlier than the process (a stamp has whole seconds).
    let Some(begin) = lines
        .iter()
        .rposition(|(_, rest)| rest.starts_with("Client version: "))
    else {
        return starting();
    };
    let (stamp, rest) = lines[begin];
    let Some(at) = to_unix(stamp) else {
        return SteamLogin::Unknown;
    };
    if at < client_started.saturating_sub(1) || at > now.saturating_add(1) {
        // The newest session is an earlier client's: the running one has not begun its own yet.
        return starting();
    }
    if rest["Client version: ".len()..].trim().parse::<u64>().ok() != Some(build_id) {
        return SteamLogin::Unknown;
    }
    // One pass over the session (Audit 37 section 1): every stamp must read, never run backwards and never lie in the future;
    // an accepted logon response counts only within its connection epoch, which a logoff or a refused logon ends.
    let (mut seen, mut current, mut refused, mut last, mut previous) =
        (Vec::new(), None, false, None, at);
    for (stamp, rest) in &lines[begin + 1..] {
        let Some(when) = to_unix(stamp) else {
            return SteamLogin::Unknown;
        };
        if when < previous || when > now.saturating_add(1) {
            return SteamLogin::Unknown;
        }
        previous = when;
        if let Some(found) = state(rest) {
            if matches!(found, "Logged Off" | "Logging Off") {
                current = None;
            }
            last = Some(found);
        }
        if let Some((account, accepted)) = logon_response(rest) {
            match (account, accepted) {
                (Some(account), true) => {
                    if !seen.contains(&account) {
                        seen.push(account);
                    }
                    current = Some(account);
                }
                (None, true) => return SteamLogin::Unknown,
                (_, false) => {
                    refused = true;
                    current = None;
                }
            }
        }
    }
    match (last, seen.as_slice(), current) {
        // Two accounts in one client session is not one sign-in.
        (_, [_, _, ..], _) => SteamLogin::Unknown,
        // Logged on, and the logon this epoch accepted names the account. A refused attempt that a later accepted one followed
        // is still a sign-in; an acceptance that a logoff or refusal superseded is not.
        (Some("Logged On"), _, Some(account)) => SteamLogin::Authenticated { account },
        (Some("Logged On"), _, None) => SteamLogin::Unknown,
        (Some("Logged Off" | "Logging Off"), _, _) if refused || !seen.is_empty() => {
            SteamLogin::Unauthenticated
        }
        (Some("Logged Off"), [], _) => match starting() {
            SteamLogin::Starting => SteamLogin::Starting,
            _ => SteamLogin::Unauthenticated,
        },
        _ => starting(),
    }
}

/// The account a webhelper's `-steamid=` names: a 64-bit individual Steam ID, or nothing for zero or a malformed value.
pub(crate) fn hint_account(steam_id64: u64) -> Option<u32> {
    const STEAM_ID64_BASE: u64 = 76_561_197_960_265_728;
    steam_id64
        .checked_sub(STEAM_ID64_BASE)
        .and_then(|account| u32::try_from(account).ok())
        .filter(|account| *account != 0)
}

/// The one effective sign-in (Audit 37 section 1): the client's current session is the authority, and the webhelper's start-time
/// hint only corroborates it. A hint never turns a logoff, a refusal, a start or an unknown session into a sign-in, and a hint
/// that names a different account than the current session makes the sign-in unknown.
pub(crate) fn effective_login(hint: Option<u32>, session: SteamLogin) -> SteamLogin {
    match (hint, session) {
        (Some(hinted), SteamLogin::Authenticated { account }) if hinted != account => {
            SteamLogin::Unknown
        }
        (_, session) => session,
    }
}

fn client_started_unix(proc_root: &Path, start_ticks: u64) -> Option<i64> {
    let boot: i64 = std::fs::read_to_string(proc_root.join("stat"))
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("btime ")?.trim().parse().ok())?;
    let ticks = crate::syscall::clock_ticks_per_second().max(1);
    boot.checked_add(i64::try_from(start_ticks / ticks).ok()?)
}

/// The running client's own account of its sign-in, read from its connection log under the Steam root (owner-checked, bounded,
/// unchanged while read). Any failure to read or bind it is `Unknown`, never a sign-in.
pub(crate) fn observe_steam_login(
    proc_root: &Path,
    steam_root: &Path,
    owner_uid: u32,
    steam_start_ticks: u64,
    build_id: u64,
) -> SteamLogin {
    let Some(client_started) = client_started_unix(proc_root, steam_start_ticks) else {
        return SteamLogin::Unknown;
    };
    let read = || -> anyhow::Result<Vec<u8>> {
        let dir = crate::syscall::open_dir_no_symlinks(&steam_root.join(LOG_DIR))?;
        Ok(read_trusted_file(
            dir.as_fd(),
            LOG_NAME,
            owner_uid,
            MAX_STEAM_CLIENT_FILE,
            false,
        )?
        .bytes)
    };
    // The client appends while it runs: a read that raced an append is taken once more, then left unknown.
    let Some(bytes) = read().or_else(|_| read()).ok() else {
        return SteamLogin::Unknown;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        });
    observe(
        &String::from_utf8_lossy(&bytes),
        build_id,
        client_started,
        now,
        local_stamp,
    )
}

#[cfg(test)]
#[path = "steam_login_tests.rs"]
mod tests;
