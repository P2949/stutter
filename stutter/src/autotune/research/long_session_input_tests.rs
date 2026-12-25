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
    scripted_input::{EVENT_BYTES, seat_socket_sink::ack_of},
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
                "#!/bin/sh\n[ \"$*\" = '-t get_version' ] && {{ echo '{{\"major\":1,\"minor\":12}}'; exit; }}\nread -r tree < '{}'\necho \"$tree\"\n",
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
                    if stream.write_all(&ack_of(count, &record)).is_err() {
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

/// The helper of these fixtures is this test process, so its environment is supplied: that of the
/// game's own session.
fn own_seat_environment(_pid: u32) -> Option<Vec<u8>> {
    Some(
        OWN_SEAT
            .iter()
            .flat_map(|(key, value)| format!("{key}={value}\0").into_bytes())
            .collect(),
    )
}

fn driver_on(config: &Path, clock: &Arc<AtomicU64>) -> RouteDriver<SessionInput> {
    let mut loaded = load(config, uid()).unwrap();
    loaded.input.helper_environment = own_seat_environment;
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
        route_sha256: driver.schedule_sha256(),
        script_sha256: driver.script_sha256(),
        helper_sha256: driver.helper_sha256().unwrap(),
        destination_sha256: driver.destination_sha256(),
        scene: None,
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
fn the_definition_a_unit_must_carry_binds_the_route_the_script_and_the_save_as_it_is_now() {
    let rig = Rig::new();
    let clock = Arc::new(AtomicU64::new(100));
    let config = rig.config(|_| {});
    let mut driver = driver_on(&config, &clock);
    let unit = unit_for(&driver);
    let loaded = load(&config, uid()).unwrap();
    let session = crate::autotune::research::route_driver::save_identity::session_definition_sha256(
        &loaded.route,
        &loaded.input.script_sha256(),
        &crate::autotune::research::route_driver::save_identity::save_identity_sha256(&rig.save())
            .unwrap(),
    );
    // The program that plays it is part of the definition too.
    let helper =
        stutter_core::hash::sha256_hex(&std::fs::read(std::env::current_exe().unwrap()).unwrap());
    let bound = stutter_core::hash::sha256_hex(
        format!("stutter-long-helper-v1\nbase:{session}\nhelper:{helper}\n").as_bytes(),
    );
    let setup = loaded.input.session_setup_sha256().unwrap().unwrap();
    let bound = stutter_core::hash::sha256_hex(
        format!("stutter-long-session-setup-v1\nbase:{bound}\nsetup:{setup}\n").as_bytes(),
    );
    // And where it is delivered: the socket, the helper program and the live session its seat must not be.
    let destination = loaded.input.destination_sha256().unwrap();
    let expected = stutter_core::hash::sha256_hex(
        format!("stutter-long-destination-v1\nbase:{bound}\ndest:{destination}\n").as_bytes(),
    );
    assert_eq!(unit.definition_sha256, expected);
    // The same route through another socket is another session.
    let other = rig.config(|value| {
        value["helper_socket"] = serde_json::json!(rig.dir.path().join("other.sock"))
    });
    assert_ne!(
        unit_for(&driver_on(&other, &clock)).definition_sha256,
        unit.definition_sha256
    );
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
    // Each phase's share of them: counted as the phase closed.
    assert_eq!(input.phase_acknowledged.len(), record.phases.len());
    assert!(input.phase_acknowledged[0] > 0, "{input:?}");
    assert!(
        input
            .phase_acknowledged
            .windows(2)
            .all(|pair| pair[0] <= pair[1])
    );
    assert!(input.phase_acknowledged.last() <= Some(&input.acknowledged));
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
    assert_eq!(authorization["route_sha256"], unit.route_sha256);
    assert_eq!(authorization["script_sha256"], unit.script_sha256);
    assert_eq!(
        authorization["helper_sha256"],
        unit.helper_sha256.as_deref().unwrap()
    );
    assert_eq!(
        authorization["destination_sha256"],
        unit.destination_sha256.as_deref().unwrap()
    );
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

#[path = "long_session_seat_tests.rs"]
mod seat_tests;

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
    // An X display names a session too, but never the live desktop's, and never beside a compositor.
    let x11 = |display: &str| serde_json::json!({ "xprop": "/bin/sh", "x_display": display });
    assert!(accepted(x11(":7")));
    assert!(!accepted(x11(":0")));
    assert!(!accepted(x11(":0.0")));
    assert!(!accepted(serde_json::json!({ "xprop": "/bin/sh" })));
    let mut mixed = x11(":7");
    mixed["swaymsg"] = "/bin/sh".into();
    assert!(!accepted(mixed));
}

#[path = "long_session_input_session_tests.rs"]
mod campaign_session;

#[test]
fn a_helper_other_than_the_one_the_definition_carries_gets_no_key() {
    let rig = Rig::new();
    let helper = rig.helper();
    let clock = Arc::new(AtomicU64::new(100));
    let mut driver = driver_on(&rig.config(|_| {}), &clock);
    let (mut child, process) = game(&OWN_SEAT);
    rig.focus(process.pid.as_u32());
    driver.start(&unit_for(&driver)).unwrap();
    // The program at the helper's path is not the one the unit was authorized with.
    driver.input.helper_digest = Ok("0".repeat(64));
    driver.observe_process(Some(process));
    assert!(matches!(
        driver.poll(),
        LongProgress::Failed("LongSessionHelperNotTheDefinedOne")
    ));
    drop(std::os::unix::net::UnixStream::connect(rig.socket()));
    assert!(helper.join().unwrap().is_empty());
    let _ = child.kill();
    let _ = child.wait();
}

#[path = "long_session_definition_tests.rs"]
mod definition_tests;

#[path = "long_session_config_tests.rs"]
mod config_tests;

#[test]
fn a_helper_running_outside_the_games_session_gets_no_key() {
    let rig = Rig::new();
    let helper = rig.helper();
    let clock = Arc::new(AtomicU64::new(100));
    let mut driver = driver_on(&rig.config(|_| {}), &clock);
    // The live session's own helper, told the isolated display.
    driver.input.helper_environment =
        |_| Some(b"WAYLAND_DISPLAY=wayland-77\0XDG_SESSION_ID=11\0XDG_SEAT=seat0\0".to_vec());
    let (mut child, process) = game(&OWN_SEAT);
    rig.focus(process.pid.as_u32());
    driver.start(&unit_for(&driver)).unwrap();
    driver.observe_process(Some(process));
    assert!(matches!(
        driver.poll(),
        LongProgress::Failed("SinkHelperNotInTheGameSession")
    ));
    drop(driver);
    assert_eq!(helper.join().unwrap(), Vec::<u8>::new());
    child.kill().unwrap();
    child.wait().unwrap();
}
