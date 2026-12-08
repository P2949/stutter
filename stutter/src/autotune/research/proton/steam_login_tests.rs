//! Audit 36 section 7: the client's own sign-in, from its current connection-log session only.
use super::*;

const BUILD: u64 = 1_796_257_707;
/// 2026-12-08 02:14:07 UTC: the running client process started then.
const STARTED: i64 = 1_796_696_047;

/// A deterministic reader of `YYYY-MM-DD HH:MM:SS` as UTC, for 2026-12-08 only.
fn utc(stamp: &str) -> Option<i64> {
    let rest = stamp.strip_prefix("2026-12-08 ")?;
    let mut parts = rest.split(':').map(|part| part.parse::<i64>().ok());
    let (h, m, s) = (parts.next()??, parts.next()??, parts.next()??);
    Some(1_796_688_000 + h * 3_600 + m * 60 + s)
}

/// An earlier client's session that was signed in and logged off, as the log keeps it.
const EARLIER: &str = "\
[2026-12-08 01:00:00] Client version: 1796257707
[2026-12-08 01:00:02] [Logging On, 4, 7] [U:1:42] RecvMsgClientLogOnResponse() : [U:1:42] 'OK'
[2026-12-08 01:00:02] [Logged On, 4, 7] [U:1:42] RecvMsgClientLogOnResponse() : processing complete
[2026-12-08 02:14:02] [Logged On, 4, 7] [U:1:42] LogOff()
[2026-12-08 02:14:02] [Logged Off, 0, 0] [U:1:42] ConnectionDisconnected() not auto reconnecting due to user initiated logoff
[2026-12-08 02:14:04] [Logged Off, 0, 0] [U:1:42] Log session ended
";

fn current(lines: &str) -> String {
    format!("{EARLIER}[2026-12-08 02:14:10] Client version: {BUILD}\n{lines}")
}

const SIGNED_IN: &str = "\
[2026-12-08 02:14:10] [Logged Off, 4, 0] [U:1:42] LogOn() called; not connected yet, scheduling connection.
[2026-12-08 02:14:10] [Logging On, 4, 7] [U:1:42] RecvMsgClientLogOnResponse() : [U:1:42] 'OK'
[2026-12-08 02:14:10] [Logged On, 4, 7] [U:1:42] RecvMsgClientLogOnResponse() : processing complete
";

#[test]
fn a_restored_session_of_the_running_client_is_signed_in() {
    assert_eq!(
        observe(&current(SIGNED_IN), BUILD, STARTED, STARTED + 600, utc),
        SteamLogin::Authenticated { account: 42 }
    );
}

#[test]
fn an_earlier_clients_session_never_signs_in_the_running_one() {
    // Only the earlier session exists: the running client has not begun its own yet.
    assert_eq!(
        observe(EARLIER, BUILD, STARTED, STARTED + 30, utc),
        SteamLogin::Starting
    );
    assert_eq!(
        observe(EARLIER, BUILD, STARTED, STARTED + 600, utc),
        SteamLogin::Unknown
    );
    // An earlier session left logged on (a crash) is still not the running client's.
    let crashed = EARLIER.replace("Logged Off", "Logged On");
    assert_eq!(
        observe(&crashed, BUILD, STARTED, STARTED + 600, utc),
        SteamLogin::Unknown
    );
}

#[test]
fn a_session_of_another_client_version_is_unknown() {
    let other = current(SIGNED_IN).replace(
        &format!("Client version: {BUILD}\n[2026-12-08 02:14:10] [Logged Off"),
        "Client version: 1\n[2026-12-08 02:14:10] [Logged Off",
    );
    assert_eq!(
        observe(&other, BUILD, STARTED, STARTED + 600, utc),
        SteamLogin::Unknown
    );
}

#[test]
fn a_refused_logon_is_unauthenticated_and_a_later_accepted_one_signs_in() {
    let refused = current(
        "[2026-12-08 02:14:10] [Logging On, 4, 7] [U:1:42] RecvMsgClientLogOnResponse() : [U:1:42] 'InvalidPassword'\n\
         [2026-12-08 02:14:10] [Logged Off, 0, 0] [U:1:42] ConnectionDisconnected()\n",
    );
    assert_eq!(
        observe(&refused, BUILD, STARTED, STARTED + 30, utc),
        SteamLogin::Unauthenticated
    );
    let retried = format!("{refused}{SIGNED_IN}");
    assert_eq!(
        observe(&retried, BUILD, STARTED, STARTED + 600, utc),
        SteamLogin::Authenticated { account: 42 }
    );
}

#[test]
fn a_session_still_logging_on_is_starting_within_its_grace_then_unknown() {
    let logging_on = current("[2026-12-08 02:14:10] [Logging On, 4, 7] [U:1:42] connecting\n");
    assert_eq!(
        observe(&logging_on, BUILD, STARTED, STARTED + 30, utc),
        SteamLogin::Starting
    );
    assert_eq!(
        observe(
            &logging_on,
            BUILD,
            STARTED,
            STARTED + STARTUP_GRACE_SECONDS + 1,
            utc
        ),
        SteamLogin::Unknown
    );
    // Logged off with no logon attempt: starting at first, then a settled refusal.
    let off = current("[2026-12-08 02:14:10] [Logged Off, 0, 0] [U:1:42] idle\n");
    assert_eq!(
        observe(&off, BUILD, STARTED, STARTED + 30, utc),
        SteamLogin::Starting
    );
    assert_eq!(
        observe(&off, BUILD, STARTED, STARTED + 600, utc),
        SteamLogin::Unauthenticated
    );
}

#[test]
fn ambiguous_or_malformed_sessions_are_unknown() {
    let two = format!(
        "{}{}",
        current(SIGNED_IN),
        SIGNED_IN.replace("U:1:42", "U:1:43")
    );
    assert_eq!(
        observe(&two, BUILD, STARTED, STARTED + 600, utc),
        SteamLogin::Unknown
    );
    let no_response = current("[2026-12-08 02:14:10] [Logged On, 4, 7] [U:1:42] hello\n");
    assert_eq!(
        observe(&no_response, BUILD, STARTED, STARTED + 600, utc),
        SteamLogin::Unknown
    );
    let no_account = current(&SIGNED_IN.replace(") : [U:1:42] 'OK'", ") : 'OK'"));
    assert_eq!(
        observe(&no_account, BUILD, STARTED, STARTED + 600, utc),
        SteamLogin::Unknown
    );
    let zero = current(&SIGNED_IN.replace(") : [U:1:42] 'OK'", ") : [U:1:0] 'OK'"));
    assert_eq!(
        observe(&zero, BUILD, STARTED, STARTED + 600, utc),
        SteamLogin::Unknown
    );
    let unreadable = current(SIGNED_IN).replace(
        "[2026-12-08 02:14:10] Client",
        "[2026-13-08 02:14:10] Client",
    );
    assert_ne!(
        observe(&unreadable, BUILD, STARTED, STARTED + 600, |stamp| {
            local_stamp(stamp).and(utc(stamp))
        }),
        SteamLogin::Authenticated { account: 42 }
    );
    assert_eq!(local_stamp("2026-13-08 02:14:10"), None);
    assert_eq!(local_stamp("2026-12-08T02:14:10"), None);
    assert!(local_stamp("2026-12-08 02:14:10").is_some());
}

#[test]
fn only_a_signed_in_client_is_ready() {
    assert_eq!(SteamLogin::Authenticated { account: 1 }.blocker(), "Ready");
    assert_eq!(SteamLogin::Unauthenticated.blocker(), "BlockedSteamLogin");
    assert_eq!(SteamLogin::Starting.blocker(), "BlockedSteamStarting");
    assert_eq!(SteamLogin::Unknown.blocker(), "BlockedSteamLoginUnknown");
}

/// Live and read-only: this host's running client, through the real inventory (`STUTTER_LIVE_STEAMAPPS`,
/// `STUTTER_LIVE_PROTON_MANIFEST`), and the sign-in its own current session records.
#[test]
#[ignore = "live host: reads the running Steam client and its connection log"]
fn the_live_client_sign_in_is_observed() {
    let steamapps = std::path::PathBuf::from(std::env::var("STUTTER_LIVE_STEAMAPPS").unwrap());
    let manifest = std::path::PathBuf::from(std::env::var("STUTTER_LIVE_PROTON_MANIFEST").unwrap());
    let uid = crate::syscall::geteuid();
    let libraries = crate::autotune::research::discover_steam_libraries(&steamapps, uid).unwrap();
    let inventory = crate::autotune::research::proton::inspect_proton_inventory(
        &manifest, &steamapps, &libraries, uid,
    )
    .unwrap();
    let client = inventory.steam_client.expect("a Steam client");
    let process = client.process.clone().expect("a running client");
    let login = observe_steam_login(
        std::path::Path::new("/proc"),
        steamapps.parent().unwrap(),
        uid,
        process.steam_start_ticks,
        client.steamrt64_build_id,
    );
    eprintln!(
        "LIVE Steam sign-in: logged_in={} state={}",
        process.logged_in,
        login.blocker()
    );
    // The inventory's sign-in agrees with the client's own session: a signed-in session is never reported as signed out.
    assert!(process.logged_in || !matches!(login, SteamLogin::Authenticated { .. }));
}
