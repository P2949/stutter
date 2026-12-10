//! Tests for the user manager and bus peer attestation.

use std::os::unix::net::UnixStream;

use super::{system::*, *};
use crate::integrations::dbus::fake::{Reply, serve};

#[test]
fn manager_executable_must_be_observable_and_exact() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let expected = root.path().join("systemd");
    let other = root.path().join("impostor");
    let proc_exe = root.path().join("exe");
    std::fs::write(&expected, b"expected").unwrap();
    std::fs::write(&other, b"other").unwrap();
    let expected = std::fs::canonicalize(expected).unwrap();
    assert!(verify_manager_executable(&proc_exe, &expected).is_err());
    symlink(&other, &proc_exe).unwrap();
    assert!(verify_manager_executable(&proc_exe, &expected).is_err());
    std::fs::remove_file(&proc_exe).unwrap();
    symlink(&expected, &proc_exe).unwrap();
    assert!(verify_manager_executable(&proc_exe, &expected).is_ok());
}

#[test]
fn broker_candidate_requires_a_unique_stable_owner_of_the_peer_endpoint() {
    use std::os::unix::fs::symlink;
    let proc = tempfile::tempdir().unwrap();
    for pid in [123u32, 124] {
        let dir = proc.path().join(pid.to_string());
        std::fs::create_dir_all(dir.join("fd")).unwrap();
        std::fs::write(dir.join("comm"), "dbus-broker\n").unwrap();
    }
    symlink("socket:[42]", proc.path().join("123/fd/4")).unwrap();
    let uid = crate::syscall::geteuid();
    let candidate =
        broker_candidate(proc.path(), uid, 42, &|pid, _| Ok(u64::from(pid.as_u32()))).unwrap();
    assert_eq!((candidate.0.as_u32(), candidate.1), (123, 123));
    let candidate = broker_candidate(proc.path(), uid, 42, &|pid, _| {
        anyhow::ensure!(
            pid.as_u32() == 123,
            "unrelated broker must not be inspected"
        );
        Ok(123)
    })
    .unwrap();
    assert_eq!(candidate.0.as_u32(), 123);
    assert!(broker_candidate(proc.path(), uid, 43, &|_, _| Ok(1)).is_err());
    let calls = std::sync::atomic::AtomicUsize::new(0);
    assert!(
        broker_candidate(proc.path(), uid, 42, &|_, _| {
            Ok(calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) as u64 + 1)
        })
        .is_err()
    );
    symlink("socket:[42]", proc.path().join("124/fd/4")).unwrap();
    assert!(broker_candidate(proc.path(), uid, 42, &|_, _| Ok(1)).is_err());
}

#[test]
#[ignore = "read-only observation of the current user's live session bus"]
fn live_session_bus_peer_has_a_stable_broker_candidate() {
    let uid = crate::syscall::geteuid();
    let stream = connect_stream(&PathBuf::from(format!("/run/user/{uid}/bus"))).unwrap();
    let peer = super::super::unix_diag::peer_inode(&stream).unwrap();
    let (pid, ticks) = broker_candidate(Path::new("/proc"), uid, peer, &inspect_bus_peer).unwrap();
    assert!(ticks > 0);
    assert_eq!(inspect_bus_peer(pid, uid).unwrap(), ticks);
    assert_eq!(super::super::unix_diag::peer_inode(&stream).unwrap(), peer);
    assert!(super::super::unix_diag::process_holds_peer(Path::new("/proc"), pid, peer).unwrap());
}

fn reply_string(value: &str) -> Reply {
    let mut writer = Writer::default();
    writer.string(value);
    Reply::Body("s".into(), writer.buf)
}

fn reply_u32(value: u32) -> Reply {
    let mut writer = Writer::default();
    writer.u32(value);
    Reply::Body("u".into(), writer.buf)
}

#[test]
fn manager_and_bus_must_be_in_the_exact_user_service_scope() {
    assert!(manager_cgroup(
        "0::/user.slice/user-1000.slice/user@1000.service/init.scope\n",
        1000
    ));
    assert!(!manager_cgroup(
        "0::/other/user-1000.slice/user@1000.service/init.scope\n",
        1000
    ));
    assert!(!manager_cgroup(
        "0::/user.slice/user-1001.slice/user@1001.service/init.scope\n",
        1000
    ));
    assert!(bus_cgroup(
        "0::/user.slice/user-1000.slice/user@1000.service/session.slice/dbus-broker.service\n",
        1000
    ));
    assert!(!bus_cgroup(
        "0::/user.slice/user-1000.slice/user@1000.service/app.service/dbus-broker.service\n",
        1000
    ));
    assert!(!bus_cgroup(
        "0::/other/user-1000.slice/user@1000.service/session.slice/dbus-broker.service\n",
        1000
    ));
    assert!(manager_command_line(b"/nix/store/systemd\0--user\0"));
    assert!(!manager_command_line(b"/nix/store/systemd\0--user"));
    assert!(!manager_command_line(
        b"/nix/store/systemd\0--user\0--user\0"
    ));
}

#[test]
fn owner_attestation_uses_only_read_only_queries_and_rechecks_identity() {
    let (client_end, server_end) = UnixStream::pair().unwrap();
    let calls = serve(server_end, |call| match call.member.as_str() {
        "GetNameOwner" => reply_string(":1.7"),
        "GetConnectionUnixUser" => reply_u32(1000),
        "GetConnectionUnixProcessID" => reply_u32(4242),
        _ => Reply::Error("org.test.Unexpected"),
    });
    let mut client = DbusClient::from_stream(client_end, 1000).unwrap();
    let identity = authenticate_manager(&mut client, 1000, &|pid, uid| {
        assert_eq!((pid.as_u32(), uid), (4242, 1000));
        Ok(77)
    })
    .unwrap();
    assert_eq!(identity.pid.as_u32(), 4242);
    assert_eq!(identity.start_ticks, 77);
    drop(client);
    let seen = calls.lock().unwrap();
    assert_eq!(
        seen.iter()
            .map(|call| call.member.as_str())
            .collect::<Vec<_>>(),
        [
            "GetNameOwner",
            "GetConnectionUnixUser",
            "GetConnectionUnixProcessID",
            "GetNameOwner",
            "GetConnectionUnixProcessID"
        ]
    );
}

#[test]
fn wrong_bus_owner_and_changed_owner_are_refused() {
    let (client_end, server_end) = UnixStream::pair().unwrap();
    serve(server_end, |call| match call.member.as_str() {
        "GetNameOwner" => reply_string(":1.7"),
        "GetConnectionUnixUser" => reply_u32(1001),
        _ => Reply::Error("org.test.Unexpected"),
    });
    let mut client = DbusClient::from_stream(client_end, 1000).unwrap();
    assert!(authenticate_manager(&mut client, 1000, &|_, _| Ok(77)).is_err());

    let (client_end, server_end) = UnixStream::pair().unwrap();
    let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = count.clone();
    serve(server_end, move |call| match call.member.as_str() {
        "GetNameOwner" => {
            if observed.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 {
                reply_string(":1.7")
            } else {
                reply_string(":1.8")
            }
        }
        "GetConnectionUnixUser" => reply_u32(1000),
        "GetConnectionUnixProcessID" => reply_u32(4242),
        _ => Reply::Error("org.test.Unexpected"),
    });
    let mut client = DbusClient::from_stream(client_end, 1000).unwrap();
    assert!(authenticate_manager(&mut client, 1000, &|_, _| Ok(77)).is_err());
}

#[test]
fn owner_reply_from_a_different_sender_is_refused() {
    let (client_end, server_end) = UnixStream::pair().unwrap();
    serve(server_end, |_| {
        let mut writer = Writer::default();
        writer.string(":1.7");
        Reply::BodyFrom("s".into(), writer.buf, ":1.666")
    });
    let mut client = DbusClient::from_stream(client_end, 1000).unwrap();
    assert!(authenticate_manager(&mut client, 1000, &|_, _| Ok(77)).is_err());
}

#[test]
fn manager_witness_expires_and_retains_its_identity() {
    let (client_end, server_end) = UnixStream::pair().unwrap();
    serve(server_end, |_| Reply::Error("org.test.Unexpected"));
    let peer_stream = client_end.try_clone().unwrap();
    let client = DbusClient::from_stream(client_end, 1000).unwrap();
    let identity = ManagerIdentity {
        uid: 1000,
        pid: Pid::new(4242),
        start_ticks: 77,
        unique_name: ":1.7".into(),
    };
    let mut manager = VerifiedUserManager {
        client,
        peer_stream,
        peer_inode: 1,
        identity: identity.clone(),
        peer_pid: Pid::new(4243),
        peer_start_ticks: 78,
        runtime: "/run/user/1000".into(),
        runtime_device: 1,
        runtime_inode: 2,
        socket_device: 3,
        socket_inode: 4,
        boot_id: "fixture-boot".into(),
        session_id: "fixture-session".into(),
        session_observed_at: Instant::now() - Duration::from_secs(4),
        verified_at: Instant::now() - Duration::from_secs(4),
    };
    assert_eq!(manager.identity(), &identity);
    assert!(!manager.is_fresh());
    assert!(manager.revalidate().is_err());
    // A fresh authentication over a stale session observation is still not fresh, and the other way round.
    let mut manager = manager;
    manager.verified_at = Instant::now();
    assert!(!manager.is_fresh());
    manager.session_observed_at = Instant::now();
    assert!(manager.is_fresh());
    manager.verified_at = Instant::now() - Duration::from_secs(4);
    assert!(!manager.is_fresh());
    let _: fn(
        &VerifiedSessionEnvironment,
        &ResearchIntentV1,
    ) -> anyhow::Result<VerifiedUserManager> = VerifiedUserManager::inspect;
}

/// Audit 34: when the kernel hides the manager's exe link, PID 1's own account attests it, and only an exact one.
#[test]
fn the_system_manager_attests_only_its_own_user_manager_running_the_trusted_executable() {
    let dir = tempfile::tempdir().unwrap();
    let systemd = dir.path().join("systemd");
    std::fs::write(&systemd, b"").unwrap();
    let other = dir.path().join("other");
    std::fs::write(&other, b"").unwrap();
    let expected = std::fs::canonicalize(&systemd).unwrap();
    let command = |path: &std::path::Path, argv: &[&str]| {
        Value::Struct(vec![
            Value::Str(path.to_string_lossy().into_owned()),
            Value::Array(argv.iter().map(|arg| Value::Str((*arg).into())).collect()),
            Value::Bool(false),
        ])
    };
    let exec = |commands: Vec<Value>| Value::Array(commands);
    let good = exec(vec![command(&systemd, &["systemd", "--user"])]);
    let pid1 = Value::U32(1);
    assert!(system_manager_attests(
        Some(&pid1),
        &Value::U32(2463),
        &good,
        2463,
        &expected
    ));
    // The bus name's owner is not PID 1, or no owner pid was stated.
    assert!(!system_manager_attests(
        Some(&Value::U32(4242)),
        &Value::U32(2463),
        &good,
        2463,
        &expected
    ));
    assert!(!system_manager_attests(
        None,
        &Value::U32(2463),
        &good,
        2463,
        &expected
    ));
    // The unit's main process is another one, or none.
    assert!(!system_manager_attests(
        Some(&pid1),
        &Value::U32(2464),
        &good,
        2463,
        &expected
    ));
    assert!(!system_manager_attests(
        Some(&pid1),
        &Value::U32(0),
        &good,
        0,
        &expected
    ));
    // Another executable, a missing or repeated --user, or more than one command.
    let foreign = exec(vec![command(&other, &["systemd", "--user"])]);
    assert!(!system_manager_attests(
        Some(&pid1),
        &Value::U32(2463),
        &foreign,
        2463,
        &expected
    ));
    let system = exec(vec![command(&systemd, &["systemd"])]);
    assert!(!system_manager_attests(
        Some(&pid1),
        &Value::U32(2463),
        &system,
        2463,
        &expected
    ));
    let twice = exec(vec![command(&systemd, &["systemd", "--user", "--user"])]);
    assert!(!system_manager_attests(
        Some(&pid1),
        &Value::U32(2463),
        &twice,
        2463,
        &expected
    ));
    let two = exec(vec![
        command(&systemd, &["systemd", "--user"]),
        command(&systemd, &["systemd", "--user"]),
    ]);
    assert!(!system_manager_attests(
        Some(&pid1),
        &Value::U32(2463),
        &two,
        2463,
        &expected
    ));
    assert!(!system_manager_attests(
        Some(&pid1),
        &Value::U32(2463),
        &Value::Array(vec![]),
        2463,
        &expected
    ));
}

/// Live host only (`--ignored`): this user's real manager passes the whole process inspection, through PID 1 when the kernel hides
/// its exe link.
#[test]
#[ignore = "reads the live host's user manager and system bus"]
fn the_live_user_manager_is_attested_on_this_host() {
    let uid = crate::syscall::geteuid();
    let pid: u32 = std::process::Command::new("systemctl")
        .args([
            "show",
            "-p",
            "MainPID",
            "--value",
            &format!("user@{uid}.service"),
        ])
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().parse().unwrap())
        .unwrap();
    inspect_manager_process(Pid::new(pid), uid).expect("the live user manager is attested");
}

#[path = "user_manager_system_tests.rs"]
mod system_manager;
