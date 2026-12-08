//! Local evidence that the authenticated Steam account owns and has run the game. Steam keeps no
//! unencrypted license list, so this is deliberately weaker than a license proof: the account that
//! the running client is signed in as must have a recorded launch (a nonzero `LastPlayed` and
//! `Playtime`) for the app in its own `localconfig.vdf`. The appmanifest's `LastOwner` is not used
//! because a family-shared install legitimately names another account. The owned launch itself
//! remains the final proof, and every unreadable or ambiguous source yields `false`.

use std::path::Path;

use super::proton::SteamClientIdentity;
#[cfg(test)]
use super::proton::SteamProcessIdentity;

/// Offset between a 64-bit SteamID of the public universe and its 32-bit account id.
const MAX_LOCALCONFIG_BYTES: u64 = 8 * 1024 * 1024;

/// The signed-in account id carried by the Steam web helper, bound to the expected client pid.
fn authenticated_account(cmdline: &[u8], steam_pid: u32) -> Option<u32> {
    let mut account = None;
    let mut bound = false;
    for arg in cmdline.split(|b| *b == 0) {
        let arg = std::str::from_utf8(arg).ok()?;
        if let Some(value) = arg.strip_prefix("-steamid=") {
            // A repeated argument is ambiguous; refuse it.
            if account.is_some() {
                return None;
            }
            account = Some(super::proton::hint_account(value.parse().ok()?)?);
        } else if let Some(value) = arg.strip_prefix("-steampid=") {
            bound = value.parse::<u32>().ok() == Some(steam_pid);
        }
    }
    account.filter(|account| *account != 0 && bound)
}

fn positive(value: Option<&str>) -> bool {
    value
        .and_then(|text| text.parse::<u64>().ok())
        .is_some_and(|number| number > 0)
}

/// Longest key or value kept while scanning; Steam stores very long values elsewhere in this file
/// and only short numeric values matter here.
const MAX_KEPT: usize = 128;

enum Token {
    Text(String),
    Open,
    Close,
}

/// A minimal tolerant VDF tokenizer. Unlike the strict shared parser it accepts arbitrarily long
/// quoted strings (keeping only a bounded prefix), because `localconfig.vdf` carries very long
/// unrelated values. Malformed quoting is an error.
fn tokens(bytes: &[u8]) -> anyhow::Result<Vec<Token>> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'{' => {
                out.push(Token::Open);
                at += 1;
            }
            b'}' => {
                out.push(Token::Close);
                at += 1;
            }
            b'"' => {
                at += 1;
                let mut text = Vec::new();
                loop {
                    let byte = *bytes
                        .get(at)
                        .ok_or_else(|| anyhow::anyhow!("unterminated VDF string"))?;
                    at += 1;
                    match byte {
                        b'"' => break,
                        b'\\' => {
                            let escaped = *bytes
                                .get(at)
                                .ok_or_else(|| anyhow::anyhow!("unterminated VDF escape"))?;
                            at += 1;
                            if text.len() < MAX_KEPT {
                                text.push(escaped);
                            }
                        }
                        other if text.len() < MAX_KEPT => text.push(other),
                        _ => {}
                    }
                }
                out.push(Token::Text(
                    String::from_utf8_lossy(&text).to_ascii_lowercase(),
                ));
            }
            b'/' if bytes.get(at + 1) == Some(&b'/') => {
                while at < bytes.len() && bytes[at] != b'\n' {
                    at += 1;
                }
            }
            byte if byte.is_ascii_whitespace() => at += 1,
            _ => anyhow::bail!("unexpected VDF byte"),
        }
    }
    Ok(out)
}

/// Whether the account's own store records a launch of `app_id`.
fn account_has_played(localconfig: &[u8], app_id: u32) -> anyhow::Result<bool> {
    const PATH: [&str; 5] = ["userlocalconfigstore", "software", "valve", "steam", "apps"];
    let wanted = app_id.to_string();
    let tokens = tokens(localconfig)?;
    let mut stack: Vec<&str> = Vec::new();
    let (mut last_played, mut playtime) = (false, false);
    let mut index = 0;
    while index < tokens.len() {
        match (&tokens[index], tokens.get(index + 1)) {
            (Token::Text(key), Some(Token::Open)) => {
                stack.push(key);
                index += 2;
            }
            (Token::Close, _) => {
                anyhow::ensure!(stack.pop().is_some(), "unbalanced VDF braces");
                index += 1;
            }
            (Token::Text(key), Some(Token::Text(value)))
                if stack.len() == PATH.len() + 1
                    && stack[..PATH.len()] == PATH
                    && stack[PATH.len()] == wanted =>
            {
                match key.as_str() {
                    "lastplayed" => last_played = positive(Some(value)),
                    "playtime" => playtime = positive(Some(value)),
                    _ => {}
                }
                index += 2;
            }
            (Token::Text(_), Some(Token::Text(_))) => index += 2,
            _ => anyhow::bail!("malformed VDF structure"),
        }
    }
    anyhow::ensure!(stack.is_empty(), "unbalanced VDF braces");
    anyhow::ensure!(
        tokens
            .first()
            .is_some_and(|t| matches!(t, Token::Text(name) if name == PATH[0])),
        "unexpected localconfig root"
    );
    Ok(last_played && playtime)
}

/// Whether the account the running client is signed in as has played the app. Any failure is
/// reported as `false`; it never raises an error that could be mistaken for proof.
pub fn authenticated_account_has_played(
    proc_root: &Path,
    steam_root: &Path,
    client: &SteamClientIdentity,
    app_id: u32,
) -> bool {
    let check = || -> anyhow::Result<bool> {
        let process = client
            .process
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no running client"))?;
        anyhow::ensure!(process.logged_in, "client is not signed in");
        // The webhelper must still be the process the identity bound: a reused pid's command line is no hint at all.
        let helper = crate::telemetry::proc_view::live_process(proc_root, process.webhelper_pid)
            .ok_or_else(|| anyhow::anyhow!("Steam webhelper exited"))?;
        anyhow::ensure!(
            helper.start_ticks == process.webhelper_start_ticks,
            "Steam webhelper was replaced"
        );
        let cmdline = std::fs::read(
            proc_root
                .join(process.webhelper_pid.to_string())
                .join("cmdline"),
        )?;
        // One authority for admission and entitlement (Audit 37 section 1): the account the client's own current session
        // signed in, which the webhelper's hint may corroborate but never replace or contradict. Observed afresh here, so a
        // sign-in that changed since the client identity was read is judged as it is now.
        let login = super::proton::effective_login(
            authenticated_account(&cmdline, process.steam_pid),
            super::proton::observe_steam_login(
                proc_root,
                steam_root,
                crate::syscall::geteuid(),
                process.steam_start_ticks,
                client.steamrt64_build_id,
            ),
        );
        let super::proton::SteamLogin::Authenticated { account } = login else {
            return Ok(false);
        };
        let path = steam_root
            .join("userdata")
            .join(account.to_string())
            .join("config/localconfig.vdf");
        let file = std::fs::File::open(&path)?;
        anyhow::ensure!(
            file.metadata()?.len() <= MAX_LOCALCONFIG_BYTES,
            "localconfig is unexpectedly large"
        );
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(
            &mut std::io::Read::take(file, MAX_LOCALCONFIG_BYTES),
            &mut bytes,
        )?;
        account_has_played(&bytes, app_id)
    };
    check().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#""UserLocalConfigStore"
{
    "Software" { "Valve" { "Steam" { "apps" {
        "1091500" { "LastPlayed" "1794184164" "Playtime" "14757" }
        "42" { "LastPlayed" "0" "Playtime" "0" }
        "43" { "LastPlayed" "5" }
    } } } }
}"#;

    fn cmdline(steamid: &str, pid: &str) -> Vec<u8> {
        format!("./steamwebhelper\0-steampid={pid}\0-steamid={steamid}\0").into_bytes()
    }

    #[test]
    fn the_account_id_comes_only_from_a_helper_bound_to_the_expected_client() {
        assert_eq!(
            authenticated_account(&cmdline("76561198992219951", "7"), 7),
            Some(1_031_954_223)
        );
        assert_eq!(
            authenticated_account(&cmdline("76561198992219951", "7"), 8),
            None
        );
        assert_eq!(authenticated_account(&cmdline("0", "7"), 7), None);
        assert_eq!(
            authenticated_account(&cmdline("76561197960265728", "7"), 7),
            None
        );
        assert_eq!(authenticated_account(&cmdline("12", "7"), 7), None);
        let mut twice = cmdline("76561198992219951", "7");
        twice.extend_from_slice(b"-steamid=76561198992219952\0");
        assert_eq!(authenticated_account(&twice, 7), None);
    }

    #[test]
    fn only_a_recorded_launch_with_playtime_counts() {
        assert!(account_has_played(CONFIG.as_bytes(), 1_091_500).unwrap());
        assert!(!account_has_played(CONFIG.as_bytes(), 42).unwrap());
        assert!(!account_has_played(CONFIG.as_bytes(), 43).unwrap());
        assert!(!account_has_played(CONFIG.as_bytes(), 44).unwrap());
        assert!(account_has_played(b"\"Other\" { }", 1_091_500).is_err());
        assert!(!account_has_played(b"\"UserLocalConfigStore\" { }", 1_091_500).unwrap());
    }

    #[test]
    fn very_long_unrelated_values_do_not_defeat_the_scan() {
        let long = "x".repeat(20_000);
        let config = format!(
            "\"UserLocalConfigStore\" {{ \"Software\" {{ \"Valve\" {{ \"Steam\" {{ \"apps\" {{\n\"1\" {{ \"blob\" \"{long}\" }}\n\"1091500\" {{ \"LastPlayed\" \"9\" \"Playtime\" \"3\" }}\n}} }} }} }} }}"
        );
        assert!(account_has_played(config.as_bytes(), 1_091_500).unwrap());
        assert!(account_has_played(b"\"UserLocalConfigStore\" { \"a\" ", 1).is_err());
    }

    const SESSION: &str = "[2026-12-08 02:14:10] Client version: 1796257707\n\
        [2026-12-08 02:14:10] [Logging On, 4, 7] [U:1:ACCOUNT] RecvMsgClientLogOnResponse() : [U:1:ACCOUNT] 'OK'\n\
        [2026-12-08 02:14:10] [Logged On, 4, 7] [U:1:ACCOUNT] RecvMsgClientLogOnResponse() : processing complete\n";

    /// A fake host: the client (pid 10) and its webhelper (pid 11, started at tick 2) with `hint`, a played record for
    /// `played`, and the client's connection log naming `session` (none when `None`).
    struct Host {
        _dir: tempfile::TempDir,
        proc_root: std::path::PathBuf,
        steam_root: std::path::PathBuf,
    }

    impl Host {
        fn new(hint: &str, played: u32, session: Option<u32>) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let (proc_root, steam_root) = (dir.path().join("proc"), dir.path().join("steam"));
            std::fs::create_dir_all(proc_root.join("11")).unwrap();
            std::fs::write(proc_root.join("11/cmdline"), cmdline(hint, "10")).unwrap();
            Self::helper_started(&proc_root, 2);
            // The client process started at the epoch's 1000th second (btime 1000, one tick).
            std::fs::write(proc_root.join("stat"), "btime 1000\n").unwrap();
            let config_dir = steam_root.join(format!("userdata/{played}/config"));
            std::fs::create_dir_all(&config_dir).unwrap();
            std::fs::write(config_dir.join("localconfig.vdf"), CONFIG).unwrap();
            std::fs::create_dir_all(steam_root.join("logs")).unwrap();
            let host = Self {
                _dir: dir,
                proc_root,
                steam_root,
            };
            if let Some(account) = session {
                host.log(&SESSION.replace("ACCOUNT", &account.to_string()));
            }
            host
        }

        fn helper_started(proc_root: &Path, ticks: u64) {
            let mut fields = vec!["0".to_owned(); 20];
            fields[0] = "S".into();
            fields[1] = "10".into();
            fields[19] = ticks.to_string();
            std::fs::write(
                proc_root.join("11/stat"),
                format!("11 (steamwebhelper) {}", fields.join(" ")),
            )
            .unwrap();
        }

        fn log(&self, text: &str) {
            std::fs::write(self.steam_root.join("logs/connection_log.txt"), text).unwrap();
        }

        fn played(&self, client: &SteamClientIdentity, app: u32) -> bool {
            authenticated_account_has_played(&self.proc_root, &self.steam_root, client, app)
        }
    }

    fn client(logged_in: bool, build: u64) -> SteamClientIdentity {
        SteamClientIdentity {
            branch: "publicbeta".into(),
            steamrt64_build_id: build,
            steamrt64_manifest_sha256: "a".repeat(64),
            installed_index_sha256: "b".repeat(64),
            identity_sha256: "c".repeat(64),
            process: Some(SteamProcessIdentity {
                steam_pid: 10,
                steam_start_ticks: 1,
                webhelper_pid: 11,
                webhelper_start_ticks: 2,
                logged_in,
            }),
        }
    }

    const BUILD: u64 = 1_796_257_707;

    #[test]
    fn evidence_is_read_from_the_signed_in_account_and_fails_closed() {
        let host = Host::new("76561198992219951", 1_031_954_223, Some(1_031_954_223));
        assert!(host.played(&client(true, BUILD), 1_091_500));
        assert!(!host.played(&client(true, BUILD), 7));
        // Another account's record is never consulted.
        std::fs::rename(
            host.steam_root.join("userdata/1031954223"),
            host.steam_root.join("userdata/5"),
        )
        .unwrap();
        assert!(!host.played(&client(true, BUILD), 1_091_500));
        let host = Host::new("76561198992219951", 1_031_954_223, Some(1_031_954_223));
        assert!(!host.played(&client(false, BUILD), 1_091_500));
    }

    /// Audit 36 section 7: a client that restored its session after its webhelper started carries `-steamid=0`; the account
    /// its own current connection-log session signed in is the one consulted, and only while that session binds.
    #[test]
    fn a_restored_session_names_the_account_when_the_webhelper_hint_is_zero() {
        let host = Host::new("0", 77, Some(77));
        assert!(host.played(&client(true, BUILD), 1_091_500));
        // Another client build's session names no account.
        assert!(!host.played(&client(true, 1), 1_091_500));
        // A logged-off session names none either.
        host.log(&SESSION.replace("ACCOUNT", "77").replace(
            "[Logged On, 4, 7] [U:1:77] RecvMsg",
            "[Logged Off, 0, 0] [U:1:77] RecvMsg",
        ));
        assert!(!host.played(&client(true, BUILD), 1_091_500));
    }

    /// Audit 37 section 1: the current session is the one authority for entitlement; the webhelper hint only corroborates it.
    #[test]
    fn a_nonzero_hint_never_replaces_or_contradicts_the_current_session() {
        // A nonzero hint with no current session to bind: no account at all.
        let host = Host::new("76561198992219951", 1_031_954_223, None);
        assert!(!host.played(&client(true, BUILD), 1_091_500));
        // A hint followed by a logoff: the session, not the hint, decides.
        host.log(
            &(SESSION.replace("ACCOUNT", "1031954223")
                + "[2026-12-08 02:20:00] [Logged On, 4, 7] [U:1:1031954223] LogOff()\n\
                   [2026-12-08 02:20:00] [Logged Off, 0, 0] [U:1:1031954223] ConnectionDisconnected()\n"),
        );
        assert!(!host.played(&client(true, BUILD), 1_091_500));
        // The hint and the session name different accounts: neither is consulted, even the one that has played.
        let host = Host::new("76561198992219951", 1_031_954_223, Some(77));
        let played_by_77 = host.steam_root.join("userdata/77/config");
        std::fs::create_dir_all(&played_by_77).unwrap();
        std::fs::write(played_by_77.join("localconfig.vdf"), CONFIG).unwrap();
        assert!(!host.played(&client(true, BUILD), 1_091_500));
    }

    /// Audit 37 section 1: the sign-in is judged as it is at the entitlement check, by the webhelper the identity bound.
    #[test]
    fn a_change_between_the_client_identity_and_the_entitlement_check_is_seen() {
        let host = Host::new("0", 77, Some(77));
        assert!(host.played(&client(true, BUILD), 1_091_500));
        // The webhelper's pid now belongs to a different process: its command line is no hint and nothing is consulted.
        Host::helper_started(&host.proc_root, 3);
        assert!(!host.played(&client(true, BUILD), 1_091_500));
        Host::helper_started(&host.proc_root, 2);
        // The client signed out after its identity was read with `logged_in`.
        host.log(
            &(SESSION.replace("ACCOUNT", "77")
                + "[2026-12-08 02:20:00] [Logged Off, 0, 0] [U:1:77] ConnectionDisconnected()\n"),
        );
        assert!(!host.played(&client(true, BUILD), 1_091_500));
    }
}
