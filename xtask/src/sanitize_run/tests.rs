use super::*;

fn sanitizer() -> Sanitizer {
    Sanitizer::with_identity(
        "real_case",
        vec!["alice".to_owned(), "ro".to_owned()],
        "workbox".to_owned(),
    )
}

fn text(value: &str, key: Option<&str>) -> String {
    sanitizer().string(value, key).unwrap()
}

#[test]
fn identity_and_session_noise_are_redacted_and_provenance_is_kept() {
    assert_eq!(
        text("/home/alice/.local/share/Steam", None),
        "/redacted/SteamLibrary/Steam"
    );
    assert_eq!(
        text("path /home/alice/x", Some("cmdline")),
        "path /home/sanitized-user/x"
    );
    assert_eq!(text("/run/user/1000/bus", None), "/run/user/UID/bus");
    assert_eq!(
        text("user-1000.slice user@1000.service session-3.scope", None),
        "user-UID.slice user@UID.service session-ID.scope"
    );
    assert_eq!(text("window 0xdeadbeef", None), "window 0xSANITIZED");
    assert_eq!(
        text("mail bob@corp.example", None),
        "mail user@example.invalid"
    );
    // a short account name (under three letters) is not a token to redact, and a longer word is not hit inside
    assert_eq!(text("ro alicecooper", None), "ro alicecooper");
    assert_eq!(text("owner alice here", None), "owner sanitized-user here");
    // the hostname in any case
    assert_eq!(
        text("on WORKBOX and workbox", None),
        "on SANITIZED-HOST and sanitized-host"
    );
}

#[test]
fn keys_decide_titles_hosts_and_users_and_paths_keep_only_a_safe_basename() {
    let s = sanitizer();
    assert_eq!(s.string("My Secret Game", Some("title")), None);
    assert_eq!(
        s.string(" Game ", Some("window_title")),
        Some("Game".to_owned())
    );
    assert_eq!(
        s.string("anything", Some("hostname")).as_deref(),
        Some("sanitized-host")
    );
    assert_eq!(
        s.string("anything", Some("login")).as_deref(),
        Some("sanitized-user")
    );
    assert_eq!(
        s.string("/opt/games/Cool Game/run.sh", Some("exe"))
            .as_deref(),
        Some("/redacted/path/run.sh")
    );
    assert_eq!(
        text("/usr/lib/libfoo.so", Some("library")),
        "/usr/lib/libfoo.so"
    );
    assert_eq!(
        text(r"C:\Games\Cool\game.exe", None),
        r"C:\redacted\game.exe"
    );
    assert_eq!(
        text("/mnt/lib/SteamLibrary/steamapps/common/G/g", None),
        "/redacted/SteamLibrary/g"
    );
}

#[test]
fn json_values_are_sanitized_in_place_and_the_run_name_is_the_fixture_name() {
    let s = sanitizer();
    let value = serde_json::json!({"run_name":"local-run","title":"secret","nested":[{"user":"alice","path":"/home/alice/a"}],"n":1.5});
    let out = s.json(value, None);
    assert_eq!(out["run_name"], "real_case");
    assert_eq!(out["title"], Value::Null);
    assert_eq!(out["nested"][0]["user"], "sanitized-user");
    assert_eq!(out["nested"][0]["path"], "/home/sanitized-user/a");
    assert_eq!(out["n"], 1.5);
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("stutter-sanitize-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_directory_is_sanitized_end_to_end_and_the_scan_finds_nothing() {
    let root = scratch("e2e");
    let (input, output) = (root.join("in"), root.join("out"));
    fs::create_dir_all(&input).unwrap();
    fs::write(
        input.join("session.json"),
        r#"{"run_name":"x","user":"alice","cmd":"/home/alice/g --flag"}"#,
    )
    .unwrap();
    fs::write(
        input.join("interval.json"),
        "{\"t\":1}\n\n{\"t\":2,\"host\":\"workbox\"}\n",
    )
    .unwrap();
    sanitize_directory(&input, &output, false, &sanitizer()).unwrap();
    let session: Value =
        serde_json::from_slice(&fs::read(output.join("session.json")).unwrap()).unwrap();
    assert_eq!(session["run_name"], "real_case");
    assert_eq!(session["user"], "sanitized-user");
    assert_eq!(
        fs::read_to_string(output.join("interval.json"))
            .unwrap()
            .lines()
            .count(),
        2
    );
    // a second run needs --force, and then replaces only what this tool wrote
    assert!(sanitize_directory(&input, &output, false, &sanitizer()).is_err());
    sanitize_directory(&input, &output, true, &sanitizer()).unwrap();
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_output_that_could_destroy_other_data_is_refused() {
    let root = scratch("unsafe");
    let input = root.join("in");
    fs::create_dir_all(&input).unwrap();
    fs::write(input.join("session.json"), "{}").unwrap();
    // inside the input
    assert!(sanitize_directory(&input, &input.join("out"), false, &sanitizer()).is_err());
    // an existing directory with foreign files
    let foreign = root.join("foreign");
    fs::create_dir_all(&foreign).unwrap();
    fs::write(foreign.join("precious.txt"), "keep").unwrap();
    assert!(sanitize_directory(&input, &foreign, true, &sanitizer()).is_err());
    assert!(foreign.join("precious.txt").exists());
    // no recognized files at all
    let empty = root.join("empty");
    fs::create_dir_all(&empty).unwrap();
    assert!(sanitize_directory(&empty, &root.join("o2"), false, &sanitizer()).is_err());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn leftover_private_data_is_a_finding_and_the_output_is_removed() {
    let root = scratch("leak");
    let leaky = root.join("leaky");
    fs::create_dir_all(&leaky).unwrap();
    fs::write(leaky.join("session.json"), "/home/bob/x alice@corp.example").unwrap();
    let findings = find_obvious_leaks(&leaky, &sanitizer());
    assert!(findings.iter().any(|f| f.contains("home path")));
    assert!(findings.iter().any(|f| f.contains("email")));
    // the placeholder an email is replaced with is not itself a leak
    fs::write(
        leaky.join("session.json"),
        "user@example.invalid /home/sanitized-user/x",
    )
    .unwrap();
    assert!(find_obvious_leaks(&leaky, &sanitizer()).is_empty());
    let _ = fs::remove_dir_all(&root);
}

/// A match of the path pattern runs on past a safe path, so a later private path must be judged on its own.
#[test]
fn a_private_path_after_a_safe_one_is_still_taken_out() {
    for line in [
        "/usr/bin/wine /mnt/Family Stuff/Taxes/x.exe",
        "/usr/bin/x --file=/srv/client/Taxes/q",
        "/usr/bin/gcc -I/srv/client/Taxes/include",
        "PATH=/usr/bin:/mnt/Taxes/bin",
        "/home/sanitized-user/a --file /srv/client/Taxes/q",
        "/proc/self/exe (/mnt/Taxes/y)",
        "/usr/bin/gcc -isystem/srv/client/Taxes/include",
        "/usr/bin/x //srv/client/Taxes/q",
        "gcc -isystem/srv/client/Taxes/include",
        "-I/srv/client/Taxes/include",
        "gcc -Wl,-L/srv/client/Taxes/lib",
        "/usr/bin/x +/srv/client/Taxes/q",
    ] {
        let clean = text(line, None);
        assert!(
            !["client", "Family", "srv", "mnt"]
                .iter()
                .any(|part| clean.contains(part)),
            "{line}: {clean}"
        );
        assert!(!clean.contains("Taxes/"), "{line}: {clean}");
    }
    let safe = "/usr/bin/env /usr/lib/x86_64-linux-gnu/libc.so.6 /usr/lib/gtk+/modules";
    assert_eq!(text(safe, None), safe);
}

/// Review of A52-06: what a private path or a Steam account left behind.
#[test]
fn bracketed_paths_and_every_form_of_a_steam_account_are_taken_out() {
    for private in [
        "/mnt/Bob's Disk/Taxes (2025)/x.exe",
        "/srv/Family & Friends/list [old]/y",
    ] {
        let clean = text(private, None);
        assert!(
            !["Bob", "Taxes", "Family", "old"]
                .iter()
                .any(|part| clean.contains(part)),
            "{clean}"
        );
    }
    for (form, secret) in [
        ("[U:1:123456789]", "123456789"),
        ("STEAM_0:1:61728394", "61728394"),
        ("account-id=123456789", "123456789"),
        ("SteamUser=mylogin", "mylogin"),
        ("SteamAppUser=mylogin", "mylogin"),
    ] {
        let clean = redact_identifiers(form);
        assert!(!clean.contains(secret), "{form}: {clean}");
        assert_eq!(redact_identifiers(&clean), clean, "{form}");
    }
}

#[test]
fn an_identity_too_short_to_redact_is_refused_not_silently_dropped() {
    assert!(check_identity("alice", "workstation").is_ok());
    assert!(check_identity("root", "workstation").is_ok());
    assert!(check_identity("al", "workstation").is_err());
    assert!(check_identity("", "workstation").is_err());
    assert!(check_identity("alice", "pc").is_err());
}

/// A run that fails part-way publishes nothing and keeps the fixture already there; a link or a special file is not read
/// (A48-08).
#[test]
fn a_failed_replacement_keeps_the_previous_fixture_and_only_regular_inputs_are_read() {
    let root = scratch("atomic");
    let (input, output) = (root.join("in"), root.join("out"));
    fs::create_dir_all(&input).unwrap();
    fs::write(input.join("session.json"), r#"{"t":1}"#).unwrap();
    sanitize_directory(&input, &output, false, &sanitizer()).unwrap();
    let kept = fs::read(output.join("session.json")).unwrap();

    fs::write(input.join("session.json"), r#"{"t":2}"#).unwrap();
    fs::write(input.join("interval.json"), "{\"t\":1}\n{truncated").unwrap();
    assert!(sanitize_directory(&input, &output, true, &sanitizer()).is_err());
    assert_eq!(fs::read(output.join("session.json")).unwrap(), kept);
    assert!(sanitize_directory(&input, &root.join("new"), false, &sanitizer()).is_err());
    assert!(!root.join("new").exists());

    fs::remove_file(input.join("interval.json")).unwrap();
    std::os::unix::fs::symlink(input.join("session.json"), input.join("interval.json")).unwrap();
    assert!(sanitize_directory(&input, &output, true, &sanitizer()).is_err());
    fs::remove_file(input.join("interval.json")).unwrap();
    fs::create_dir(input.join("interval.json")).unwrap();
    assert!(sanitize_directory(&input, &output, true, &sanitizer()).is_err());
    assert_eq!(fs::read(output.join("session.json")).unwrap(), kept);

    // Nothing staged is left behind, and a sound replacement takes the place of the old one.
    fs::remove_dir(input.join("interval.json")).unwrap();
    sanitize_directory(&input, &output, true, &sanitizer()).unwrap();
    assert_ne!(fs::read(output.join("session.json")).unwrap(), kept);
    let mut left: Vec<_> = fs::read_dir(&root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    left.sort();
    assert_eq!(left, ["in", "out"]);
    let _ = fs::remove_dir_all(&root);
}

/// A destination that appears while the export was staged is not replaced unless replacement was asked for.
#[test]
fn a_destination_that_appears_during_staging_survives_an_ordinary_publish() {
    let root = scratch("publish-race");
    let staging = root.join("staging");
    let output = root.join("out");
    fs::create_dir(&staging).unwrap();
    fs::write(staging.join("new"), "new").unwrap();
    fs::create_dir(&output).unwrap();
    fs::write(output.join("theirs"), "theirs").unwrap();
    assert!(publish(&staging, &output, false).is_err());
    assert_eq!(fs::read_to_string(output.join("theirs")).unwrap(), "theirs");
    assert!(
        staging.join("new").exists(),
        "the staged export is kept for the caller to remove"
    );
    // An explicit replacement still works and removes the old directory.
    publish(&staging, &output, true).unwrap();
    assert_eq!(fs::read_to_string(output.join("new")).unwrap(), "new");
    assert!(!output.join("theirs").exists());
    // A free destination takes the staged directory.
    let second = root.join("second");
    fs::create_dir(&second).unwrap();
    let free = root.join("free");
    publish(&second, &free, false).unwrap();
    assert!(free.is_dir());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_output_naming_the_input_by_any_path_is_refused_and_the_input_survives() {
    let root = scratch("alias");
    let input = root.join("runs/in");
    fs::create_dir_all(&input).unwrap();
    fs::write(input.join("session.json"), r#"{"user":"alice"}"#).unwrap();
    let alias = root.join("alias");
    std::os::unix::fs::symlink(&input, &alias).unwrap();
    for output in [
        input.clone(),
        input.join("."),
        input.join("../in"),
        alias,
        root.join("runs"),
        root.clone(),
    ] {
        for force in [false, true] {
            let refused = sanitize_directory(&input, &output, force, &sanitizer());
            let error = refused.unwrap_err().to_string();
            assert!(error.contains("must not be or contain"), "{error}");
        }
    }
    assert_eq!(
        fs::read_to_string(input.join("session.json")).unwrap(),
        r#"{"user":"alice"}"#
    );
    let _ = fs::remove_dir_all(&root);
}

/// The home and working directories, and whatever contains them, are never an output. Only the refusal is asked here:
/// a test of a destructive guard must not depend on the guard to protect the real directories.
#[test]
fn the_home_and_working_directories_are_never_an_output() {
    let root = scratch("roots");
    let input = fs::canonicalize(&root).unwrap();
    let cwd = fs::canonicalize(std::env::current_dir().unwrap()).unwrap();
    let home = fs::canonicalize(std::env::var_os("HOME").expect("HOME is set")).unwrap();
    for protected in [&cwd, &home] {
        for output in protected.ancestors() {
            let error = refuse_unsafe_output(&input, output)
                .unwrap_err()
                .to_string();
            assert!(error.contains("must not be or contain"), "{error}");
        }
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn private_data_the_redaction_misses_fails_the_scan_and_publishes_nothing() {
    let root = scratch("scan");
    let (input, output) = (root.join("in"), root.join("out"));
    fs::create_dir_all(&input).unwrap();
    // The redaction rewrites whole words, so only the scan can catch a name inside a longer one.
    fs::write(input.join("session.json"), r#"{"comm":"xAlice"}"#).unwrap();
    let error = sanitize_directory(&input, &output, false, &sanitizer())
        .unwrap_err()
        .to_string();
    assert!(error.contains("obvious private data"), "{error}");
    let left: Vec<_> = fs::read_dir(&root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left, ["in"]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn account_identifiers_and_keys_are_redacted_as_well_as_values() {
    let s = sanitizer();
    let value = serde_json::json!({
        "comm": "alice-pc",
        "cmd": "run steamid=76561198000000001 account_id=42 Alice_saves",
        "steam_id": 76561198000000001_u64,
        "owner 76561198000000002": 1,
        "owner 76561198000000003": 2,
        "/home/alice/save": 3,
    });
    let out = s.json(value, None);
    assert_eq!(out["comm"], "sanitized-user-pc");
    assert_eq!(
        out["cmd"],
        "run steamid=0 account_id=0 sanitized-user_saves"
    );
    assert_eq!(out["steam_id"], 0);
    assert_eq!(out["owner SANITIZED-STEAM64"], 1);
    assert_eq!(out["owner SANITIZED-STEAM64-2"], 2);
    assert_eq!(out["/home/sanitized-user/save"], 3);
    let root = scratch("ids");
    fs::write(
        root.join("session.json"),
        serde_json::to_string(&out).unwrap(),
    )
    .unwrap();
    assert!(find_obvious_leaks(&root, &s).is_empty());
    for leftover in ["76561198000000001", r#"{"account_id":42}"#, "xALICE"] {
        fs::write(root.join("session.json"), leftover).unwrap();
        assert!(!find_obvious_leaks(&root, &s).is_empty(), "{leftover}");
    }
    let _ = fs::remove_dir_all(&root);
}

/// The second reading: forms this sanitizer let through while the evidence exporter caught them.
#[test]
fn bare_secret_keys_split_arguments_and_underscored_paths_do_not_survive() {
    for (input, leaked) in [
        (r#"{"token":"abc123def456"}"#, "abc123"),
        (r#"{"password":"abc123def456"}"#, "abc123"),
        ("game --auth-token abc123def456", "abc123"),
        ("log /mnt/my_games/holiday/save.dat", "holiday"),
        ("log /data/My Saves/holiday/save.dat", "holiday"),
    ] {
        let out = text(input, None);
        assert!(!out.contains(leaked), "{input} -> {out}");
    }
}
