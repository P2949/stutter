use std::{
    io::{Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixListener},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use super::*;
use crate::autotune::research::{
    long_receipt::{LongProgress, LongSessionDriver},
    long_session::LongWorkUnit,
    scripted_input::{EVENT_BYTES, seat_socket_sink::ack},
};

fn uid() -> u32 {
    crate::syscall::geteuid()
}

/// A scratch directory holding a save, a helper socket path and the session file.
struct Rig {
    dir: tempfile::TempDir,
}

impl Rig {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let save = dir.path().join("save");
        std::fs::create_dir(&save).unwrap();
        std::fs::write(save.join("manual.dat"), b"the save").unwrap();
        let rig = Self { dir };
        // A stand-in swaymsg that prints whatever tree the test last wrote (builtins only: it runs with no PATH).
        let swaymsg = rig.swaymsg();
        std::fs::write(
            &swaymsg,
            format!(
                "#!/bin/sh\nread -r tree < '{}'\necho \"$tree\"\n",
                rig.dir.path().join("tree.json").display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&swaymsg, std::fs::Permissions::from_mode(0o700)).unwrap();
        rig.focus(1);
        rig
    }

    fn swaymsg(&self) -> std::path::PathBuf {
        self.dir.path().join("swaymsg")
    }

    /// Make the isolated compositor show the window of `pid` as the focused one.
    fn focus(&self, pid: u32) {
        let tree = serde_json::json!({ "id": 1, "type": "root", "nodes": [
            { "id": 3, "type": "workspace", "name": "1", "nodes": [
                { "id": 9, "type": "con", "pid": pid, "app_id": "x", "focused": true,
                  "nodes": [], "floating_nodes": [] }
            ], "floating_nodes": [] }
        ], "floating_nodes": [] });
        std::fs::write(self.dir.path().join("tree.json"), format!("{tree}\n")).unwrap();
    }

    fn save(&self) -> std::path::PathBuf {
        self.dir.path().join("save")
    }

    fn socket(&self) -> std::path::PathBuf {
        self.dir.path().join("helper.sock")
    }

    /// The session file for a two-phase route: travel (2 s) then fight (1 s).
    fn config(&self, edit: impl FnOnce(&mut serde_json::Value)) -> std::path::PathBuf {
        let mut value = serde_json::json!({
            "route": [{ "phase": "travel", "seconds": 2 }, { "phase": "fight", "seconds": 1 }],
            "script": [
                { "phase": "travel", "steps": [
                    { "at_ms": 0, "key": "w", "down": true }, { "at_ms": 1000, "key": "w", "down": false } ] },
                { "phase": "fight", "steps": [
                    { "at_ms": 0, "key": "e", "down": true }, { "at_ms": 500, "key": "e", "down": false } ] },
            ],
            "save_dir": self.save(), "helper_socket": self.socket(),
            "helper_executable": std::env::current_exe().unwrap(),
            "live": { "wayland_display": "wayland-1", "x_display": ":0", "session_id": "11" },
            "focus_probe": { "swaymsg": self.swaymsg(), "sway_socket": self.dir.path().join("sway.sock") },
        });
        edit(&mut value);
        let path = self.dir.path().join("session.json");
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        path
    }

    /// A helper's socket that collects every byte it is sent until the sender closes.
    fn helper(&self) -> std::thread::JoinHandle<Vec<u8>> {
        let listener = UnixListener::bind(self.socket()).unwrap();
        std::fs::set_permissions(self.socket(), std::fs::Permissions::from_mode(0o600)).unwrap();
        std::thread::spawn(move || {
            let mut received = Vec::new();
            if let Ok((mut stream, _)) = listener.accept() {
                // Each key transition is acknowledged, as the real helper does after injecting it.
                let mut record = [0u8; 2 * EVENT_BYTES];
                let mut count = 0;
                while stream.read_exact(&mut record).is_ok() {
                    received.extend_from_slice(&record);
                    count += 1;
                    if stream.write_all(&ack(count)).is_err() {
                        break;
                    }
                }
            }
            received
        })
    }
}

/// A stand-in game: a process with the environment of a game on a session and seat of its own.
fn game(environment: &[(&str, &str)]) -> (std::process::Child, SessionProcess) {
    let child = std::process::Command::new("sleep")
        .arg("60")
        .env_clear()
        .envs(environment.iter().copied())
        .spawn()
        .unwrap();
    // Until the child has exec'd, /proc shows the environment it inherited from this process; during the exec the name
    // is already the new one while the environment is still empty. So wait for what it was given.
    for _ in 0..500 {
        let comm =
            std::fs::read_to_string(format!("/proc/{}/comm", child.id())).unwrap_or_default();
        let shown = std::fs::read(format!("/proc/{}/environ", child.id())).unwrap_or_default();
        let given = environment.iter().all(|(key, value)| {
            let entry = format!("{key}={value}");
            shown
                .split(|&byte| byte == 0)
                .any(|part| part == entry.as_bytes())
        });
        if comm.trim() == "sleep" && given {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let start_ticks = crate::process_tree::process_starttime_at(Path::new("/proc"), child.id())
        .expect("the stand-in game is alive");
    let process = SessionProcess {
        pid: stutter_core::ids::Pid::new(child.id()),
        start_ticks,
        uid: uid(),
    };
    (child, process)
}

const OWN_SEAT: [(&str, &str); 4] = [
    ("WAYLAND_DISPLAY", "wayland-77"),
    ("DISPLAY", ":77"),
    ("XDG_SESSION_ID", "42"),
    ("XDG_SEAT", "seat7"),
];

/// A directory standing in for logind's, holding the record of session 42 on `seat` for the test user.
fn logind(config: &Path, seat: &str) -> std::path::PathBuf {
    let dir = config.parent().unwrap().join("logind");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("42"), format!("SEAT={seat}\nUID={}\n", uid())).unwrap();
    dir
}

fn driver_on(config: &Path, clock: &Arc<AtomicU64>) -> RouteDriver<SessionInput> {
    let loaded = load(config, uid()).unwrap();
    let loaded = crate::autotune::research::route_driver::long_session_input::Loaded {
        input: loaded.input.with_logind_dir(logind(config, "seat7")),
        ..loaded
    };
    let clock = clock.clone();
    let millis = clock.clone();
    RouteDriver::new(
        loaded.input,
        loaded.route,
        Box::new(move || clock.load(Ordering::SeqCst)),
    )
    .with_millis(Box::new(move || millis.load(Ordering::SeqCst) * 1_000))
    .with_save_dir(loaded.save_dir)
}

fn unit_for(driver: &RouteDriver<SessionInput>) -> LongWorkUnit {
    LongWorkUnit {
        id: "save-a-route-1".into(),
        duration_seconds: 3,
        definition_sha256: driver.definition_sha256(),
    }
}

/// The key events of a byte stream: (code, value) of every EV_KEY record.
fn keys(bytes: &[u8]) -> Vec<(u16, i32)> {
    bytes
        .chunks(EVENT_BYTES)
        .filter(|record| u16::from_le_bytes([record[16], record[17]]) == 1)
        .map(|record| {
            (
                u16::from_le_bytes([record[18], record[19]]),
                i32::from_le_bytes([record[20], record[21], record[22], record[23]]),
            )
        })
        .collect()
}

#[test]
fn a_session_file_that_is_not_the_users_private_valid_file_is_refused_with_its_typed_reason() {
    let rig = Rig::new();
    let refused = |config: std::path::PathBuf, why: &'static str| {
        assert_eq!(load(&config, uid()).err(), Some(why), "{config:?}");
    };
    // Group-writable, a link, absent, another user's, and one that is not JSON.
    let writable = rig.config(|_| {});
    std::fs::set_permissions(&writable, std::fs::Permissions::from_mode(0o660)).unwrap();
    refused(writable.clone(), "LongSessionConfigNotPrivate");
    std::fs::set_permissions(&writable, std::fs::Permissions::from_mode(0o600)).unwrap();
    let link = rig.dir.path().join("link.json");
    std::os::unix::fs::symlink(&writable, &link).unwrap();
    refused(link, "LongSessionConfigUnreadable");
    refused(
        rig.dir.path().join("absent.json"),
        "LongSessionConfigUnreadable",
    );
    assert_eq!(
        load(&writable, uid() + 1).err(),
        Some("LongSessionConfigNotPrivate")
    );
    std::fs::write(&writable, b"not json").unwrap();
    refused(writable, "LongSessionConfigInvalid");
    // A key the route may not press, a phase with no script, a zero-length step, an empty route and relative paths.
    refused(
        rig.config(|v| v["script"][0]["steps"][0]["key"] = "delete".into()),
        "LongSessionConfigInvalid",
    );
    refused(
        rig.config(|v| v["route"][1]["phase"] = "swim".into()),
        "LongSessionConfigInvalid",
    );
    refused(
        rig.config(|v| v["route"][0]["seconds"] = 0.into()),
        "LongSessionConfigInvalid",
    );
    refused(
        rig.config(|v| v["route"] = serde_json::json!([])),
        "LongSessionConfigInvalid",
    );
    refused(
        rig.config(|v| v["save_dir"] = "save".into()),
        "LongSessionConfigInvalid",
    );
    refused(
        rig.config(|v| v["extra"] = 1.into()),
        "LongSessionConfigInvalid",
    );
    // A valid one loads.
    assert!(load(&rig.config(|_| {}), uid()).is_ok());
}

#[test]
fn the_definition_a_unit_must_carry_binds_the_route_the_script_and_the_save_as_it_is_now() {
    let rig = Rig::new();
    let clock = Arc::new(AtomicU64::new(100));
    let config = rig.config(|_| {});
    let mut driver = driver_on(&config, &clock);
    let unit = unit_for(&driver);
    let loaded = load(&config, uid()).unwrap();
    let expected =
        crate::autotune::research::route_driver::save_identity::session_definition_sha256(
            &loaded.route,
            &loaded.input.script_sha256(),
            &crate::autotune::research::route_driver::save_identity::save_identity_sha256(
                &rig.save(),
            )
            .unwrap(),
        );
    assert_eq!(unit.definition_sha256, expected);
    assert_eq!(driver.start(&unit), Ok(()));
    // The save changed after the unit was authorized: it is another session, and it does not start.
    std::fs::write(rig.save().join("manual.dat"), b"another save").unwrap();
    let mut changed = driver_on(&config, &clock);
    assert_eq!(changed.start(&unit), Err("BlockedRouteDoesNotMatchTheUnit"));
    // A save that cannot be read has no definition at all.
    std::fs::remove_dir_all(rig.save()).unwrap();
    let mut gone = driver_on(&config, &clock);
    assert_eq!(gone.start(&unit), Err("BlockedSaveUnreadable"));
}

#[test]
fn the_route_is_played_through_the_attested_seat_and_every_key_ends_released() {
    let rig = Rig::new();
    let helper = rig.helper();
    let clock = Arc::new(AtomicU64::new(100));
    let mut driver = driver_on(&rig.config(|_| {}), &clock);
    let (mut child, process) = game(&OWN_SEAT);
    rig.focus(process.pid.as_u32());
    driver.start(&unit_for(&driver)).unwrap();
    driver.observe_process(Some(process));
    // The first poll binds the input to the game's seat and begins the first phase; nothing is sent before that.
    assert!(matches!(driver.poll(), LongProgress::Running));
    let mut finished = None;
    for second in 101..=103 {
        clock.store(second, Ordering::SeqCst);
        if let LongProgress::Completed(record) = driver.poll() {
            finished = Some(record);
            break;
        }
    }
    let record = finished.expect("the route completed");
    // The record names the helper the inputs went to and how many transitions it acknowledged.
    let input = record
        .input
        .clone()
        .expect("a bound helper leaves a receipt");
    assert!(input.helper_pid > 0 && input.helper_start_ticks > 0);
    assert_eq!(input.helper_sha256.len(), 64);
    assert!(input.acknowledged > 0, "{input:?}");
    assert_eq!(input.acknowledged_at_ms.len(), input.acknowledged as usize);
    assert!(
        input
            .acknowledged_at_ms
            .windows(2)
            .all(|pair| pair[0] <= pair[1])
    );
    assert_eq!(
        record
            .phases
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>(),
        ["travel", "fight"]
    );
    assert!(driver.abort().is_ok());
    drop(driver);
    let received = helper.join().unwrap();
    assert!(!received.is_empty() && received.len().is_multiple_of(EVENT_BYTES));
    let sent = keys(&received);
    // W went down and up in travel; E went down in fight and was released when the route ended.
    assert_eq!(sent.first(), Some(&(17, 1)));
    assert!(sent.contains(&(17, 0)));
    assert_eq!(sent.last(), Some(&(18, 0)), "{sent:?}");
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn a_game_that_shares_the_live_display_or_seat_gets_nothing_and_fails_the_session_before_a_key() {
    let rig = Rig::new();
    let helper = rig.helper();
    let clock = Arc::new(AtomicU64::new(100));
    let attempt = |environment: &[(&str, &str)], why: &str| {
        let mut driver = driver_on(&rig.config(|_| {}), &clock);
        let (mut child, process) = game(environment);
        driver.start(&unit_for(&driver)).unwrap();
        driver.observe_process(Some(process));
        let progress = driver.poll();
        assert!(
            matches!(progress, LongProgress::Failed(code) if code == why),
            "expected {why}, got {progress:?}"
        );
        let _ = child.kill();
        let _ = child.wait();
    };
    // The live display, the live session and the live seat.
    attempt(
        &[
            ("WAYLAND_DISPLAY", "wayland-1"),
            ("DISPLAY", ":77"),
            ("XDG_SESSION_ID", "42"),
            ("XDG_SEAT", "seat7"),
        ],
        "GameSharesTheLiveDisplay",
    );
    attempt(
        &[
            ("WAYLAND_DISPLAY", "wayland-77"),
            ("DISPLAY", ":77"),
            ("XDG_SESSION_ID", "11"),
            ("XDG_SEAT", "seat7"),
        ],
        "GameSharesTheLiveSession",
    );
    attempt(
        &[
            ("WAYLAND_DISPLAY", "wayland-77"),
            ("DISPLAY", ":77"),
            ("XDG_SESSION_ID", "42"),
            ("XDG_SEAT", "seat0"),
        ],
        "GameOnTheLiveSeat",
    );
    // The helper was never connected to: it received nothing (the accept is released by closing the listener side).
    drop(std::os::unix::net::UnixStream::connect(rig.socket()));
    assert!(helper.join().unwrap().is_empty());
}

#[test]
fn a_missing_helper_or_a_game_that_is_no_longer_the_attested_process_fails_the_session() {
    let rig = Rig::new();
    let clock = Arc::new(AtomicU64::new(100));
    // No helper socket at all.
    let mut driver = driver_on(&rig.config(|_| {}), &clock);
    let (mut child, process) = game(&OWN_SEAT);
    driver.start(&unit_for(&driver)).unwrap();
    driver.observe_process(Some(process));
    assert!(matches!(
        driver.poll(),
        LongProgress::Failed("SinkSocketMissing")
    ));
    // A pid that is not the attested process any more (another start time).
    let helper = rig.helper();
    let mut other = driver_on(&rig.config(|_| {}), &clock);
    other.start(&unit_for(&other)).unwrap();
    other.observe_process(Some(SessionProcess {
        start_ticks: process.start_ticks + 1,
        ..process
    }));
    assert!(matches!(
        other.poll(),
        LongProgress::Failed("GameProcessChanged")
    ));
    drop(std::os::unix::net::UnixStream::connect(rig.socket()));
    assert!(helper.join().unwrap().is_empty());
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn the_authorization_the_operator_reads_is_exactly_the_definition_and_duration_a_unit_must_carry() {
    let rig = Rig::new();
    let clock = Arc::new(AtomicU64::new(100));
    let config = rig.config(|_| {});
    let authorization = authorization(&config, uid()).unwrap();
    let unit = unit_for(&driver_on(&config, &clock));
    assert_eq!(authorization["definition_sha256"], unit.definition_sha256);
    assert_eq!(authorization["duration_seconds"], 3);
    // The operator is told how focus will be proven, or that it cannot be.
    assert_eq!(authorization["focus_check"], "sway");
    let probeless = rig.config(|v| {
        v.as_object_mut().unwrap().remove("focus_probe");
    });
    assert_eq!(
        super::authorization(&probeless, uid()).unwrap()["focus_check"],
        "none"
    );
    rig.config(|_| {});
    assert_eq!(
        authorization["phases"],
        serde_json::json!([{ "phase": "travel", "seconds": 2 }, { "phase": "fight", "seconds": 1 }])
    );
    // The save as it is now: changing it changes the definition the operator is told to authorize.
    std::fs::write(rig.save().join("manual.dat"), b"another save").unwrap();
    assert_ne!(
        super::authorization(&config, uid()).unwrap()["definition_sha256"],
        unit.definition_sha256
    );
    // A save that cannot be read, or a file that is not valid, is a typed refusal, never a digest.
    std::fs::remove_dir_all(rig.save()).unwrap();
    assert_eq!(
        super::authorization(&config, uid()).err(),
        Some("BlockedSaveUnreadable")
    );
    let bad = rig.config(|v| v["route"] = serde_json::json!([]));
    assert_eq!(
        super::authorization(&bad, uid()).err(),
        Some("LongSessionConfigInvalid")
    );
}

/// The game's environment is the launcher's claim; logind's own record of its session must say the same seat and user.
#[test]
fn a_seat_the_environment_claims_but_logind_does_not_show_fails_the_session_before_a_key() {
    let rig = Rig::new();
    let config = rig.config(|_| {});
    for (name, seat) in [
        ("logind names another seat", Some("seat8")),
        ("logind has no such session", None),
    ] {
        let clock = Arc::new(AtomicU64::new(1_000));
        let mut driver = driver_on(&config, &clock);
        let dir = config.parent().unwrap().join("logind");
        match seat {
            Some(seat) => {
                logind(&config, seat);
            }
            None => std::fs::remove_file(dir.join("42")).unwrap(),
        }
        let (mut child, process) = game(&OWN_SEAT);
        driver.start(&unit_for(&driver)).unwrap();
        driver.observe_process(Some(process));
        let progress = driver.poll();
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            matches!(
                progress,
                LongProgress::Failed(
                    "GameSeatNotConfirmedByLogind" | "GameSessionNotKnownToLogind"
                )
            ),
            "{name}: {progress:?}"
        );
        logind(&config, "seat7");
    }
}

/// No key is sent unless the compositor of the isolated session shows the game itself focused.
#[test]
fn no_key_is_sent_while_something_other_than_the_game_has_focus_in_the_isolated_session() {
    for game_focused in [true, false] {
        let rig = Rig::new();
        let helper = rig.helper();
        let clock = Arc::new(AtomicU64::new(100));
        let mut driver = driver_on(&rig.config(|_| {}), &clock);
        let (mut child, process) = game(&OWN_SEAT);
        rig.focus(if game_focused {
            process.pid.as_u32()
        } else {
            1
        });
        driver.start(&unit_for(&driver)).unwrap();
        driver.observe_process(Some(process));
        let first = driver.poll();
        if game_focused {
            assert!(matches!(first, LongProgress::Running), "{first:?}");
            assert!(driver.abort().is_ok());
        } else {
            assert!(
                matches!(
                    first,
                    LongProgress::Failed("GameNotFocusedInTheIsolatedSession")
                ),
                "{first:?}"
            );
        }
        drop(driver);
        let received = helper.join().unwrap();
        // Nothing reached the helper unless the game was the focused window.
        assert_eq!(received.is_empty(), !game_focused);
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// Focus that moves away inside a phase stops the session before the next scheduled key, and the held key is released.
#[test]
fn focus_lost_between_phase_boundaries_releases_held_keys_and_fails_the_session() {
    let rig = Rig::new();
    let helper = rig.helper();
    let clock = Arc::new(AtomicU64::new(100));
    let mut driver = driver_on(&rig.config(|_| {}), &clock);
    let (mut child, process) = game(&OWN_SEAT);
    rig.focus(process.pid.as_u32());
    driver.start(&unit_for(&driver)).unwrap();
    driver.observe_process(Some(process));
    assert!(matches!(driver.poll(), LongProgress::Running));
    rig.focus(1);
    clock.store(101, Ordering::SeqCst);
    let lost = driver.poll();
    assert!(
        matches!(
            lost,
            LongProgress::Failed("GameNotFocusedInTheIsolatedSession")
        ),
        "{lost:?}"
    );
    drop(driver);
    // W went down while the game had focus and was released; the scheduled steps after the loss were never sent.
    assert_eq!(keys(&helper.join().unwrap()), [(17, 1), (17, 0)]);
    let _ = child.kill();
    let _ = child.wait();
}

/// A session file that names no probe can be read for authorization, but sends nothing.
#[test]
fn without_a_focus_probe_the_session_fails_before_a_key() {
    let rig = Rig::new();
    let helper = rig.helper();
    let clock = Arc::new(AtomicU64::new(100));
    let config = rig.config(|value| {
        value.as_object_mut().unwrap().remove("focus_probe");
    });
    let mut driver = driver_on(&config, &clock);
    let (mut child, process) = game(&OWN_SEAT);
    // Refused before the game would be launched, not once it is running.
    assert_eq!(
        driver.start(&unit_for(&driver)),
        Err("LongInputNoFocusProof")
    );
    let _ = process;
    drop(std::os::unix::net::UnixStream::connect(rig.socket()));
    assert!(helper.join().unwrap().is_empty());
    let _ = child.kill();
    let _ = child.wait();
}

/// A focus probe names one compositor completely: a Sway socket or a Hyprland instance, never a mix or half of one.
#[test]
fn a_focus_probe_that_names_no_complete_compositor_or_two_is_an_invalid_session_file() {
    let rig = Rig::new();
    let sway = serde_json::json!({ "swaymsg": "/bin/sh", "sway_socket": "/tmp/s" });
    let hypr = serde_json::json!({ "hyprctl": "/bin/sh", "hyprland_instance": "sig", "runtime_dir": "/tmp/r" });
    let accepted = |probe: serde_json::Value| {
        load(&rig.config(|value| value["focus_probe"] = probe), uid()).is_ok()
    };
    assert!(accepted(sway.clone()));
    assert!(accepted(hypr.clone()));
    assert!(!accepted(serde_json::json!({ "swaymsg": "/bin/sh" })));
    assert!(!accepted(
        serde_json::json!({ "hyprctl": "/bin/sh", "hyprland_instance": "sig" })
    ));
    let mut both = sway;
    both["hyprctl"] = "/bin/sh".into();
    assert!(!accepted(both));
}

/// A provider that owns exactly the processes the test says it does, and records that it was started and stopped.
struct Provided {
    owns_helper: bool,
    calls: Arc<std::sync::Mutex<Vec<&'static str>>>,
}

impl crate::autotune::research::route_driver::session_provider::SessionProvider for Provided {
    fn start(&mut self) -> Result<(), &'static str> {
        self.calls.lock().unwrap().push("start");
        Ok(())
    }
    fn owns(&mut self, _pid: u32) -> bool {
        self.owns_helper
    }
    fn stop(&mut self) {
        self.calls.lock().unwrap().push("stop");
    }
}

/// With a campaign-run session the input goes only to a helper that session owns, the session is brought up when
/// prepared and taken down only when retired.
#[test]
fn a_campaign_run_session_refuses_a_helper_it_does_not_own_and_ends_only_when_retired() {
    for owns_helper in [false, true] {
        let rig = Rig::new();
        let helper = rig.helper();
        let clock = Arc::new(AtomicU64::new(100));
        let calls: Arc<std::sync::Mutex<Vec<&'static str>>> = Default::default();
        let config = rig.config(|_| {});
        let loaded = load(&config, uid()).unwrap();
        let input = loaded
            .input
            .with_logind_dir(logind(&config, "seat7"))
            .with_session(Box::new(Provided {
                owns_helper,
                calls: calls.clone(),
            }));
        let ticks = clock.clone();
        let mut driver = RouteDriver::new(
            input,
            loaded.route,
            Box::new(move || ticks.load(Ordering::SeqCst)),
        )
        .with_save_dir(loaded.save_dir);
        let (mut child, process) = game(&OWN_SEAT);
        rig.focus(process.pid.as_u32());
        driver.prepare().unwrap();
        driver.start(&unit_for(&driver)).unwrap();
        driver.observe_process(Some(process));
        let progress = driver.poll();
        if owns_helper {
            assert!(matches!(progress, LongProgress::Running), "{progress:?}");
        } else {
            assert!(
                matches!(progress, LongProgress::Failed("LongSessionHelperNotOwned")),
                "{progress:?}"
            );
        }
        assert!(driver.abort().is_ok());
        assert_eq!(
            *calls.lock().unwrap(),
            ["start"],
            "stopping input ends no session"
        );
        driver.retire();
        assert_eq!(*calls.lock().unwrap(), ["start", "stop"]);
        drop(driver);
        let _ = helper.join();
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[test]
fn a_session_file_naming_its_processes_must_name_absolute_programs() {
    let rig = Rig::new();
    let relative = rig.config(|value| {
        value["owned_processes"] = serde_json::json!([{ "argv": ["compositor"] }]);
    });
    assert_eq!(
        load(&relative, uid()).err(),
        Some("LongSessionConfigInvalid")
    );
    let named = rig.config(|value| {
        value["owned_processes"] = serde_json::json!([{ "argv": ["/usr/bin/true"] }]);
    });
    assert!(load(&named, uid()).is_ok(), "loading starts nothing");
}
