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

/// Review of A52-06: a unit is not an email address, and a path whose first part is the account keeps nothing.
#[test]
fn unit_names_survive_and_a_path_behind_an_account_name_does_not() {
    let redactor = Redactor::for_machine("/raw", "/checkout", &[], &["alice".to_owned()], None);
    let unit = "/user.slice/user-1000.slice/user@1000.service/app.slice/stutter@1000.service";
    assert_eq!(redactor.sanitize(unit), unit);
    let clean = redactor.sanitize("opened /alice/private/taxes.txt");
    assert!(
        !clean.contains("taxes") && !clean.contains("alice"),
        "{clean}"
    );
    assert!(scan(&clean, &BTreeSet::new()).is_empty(), "{clean}");
}

#[test]
fn scanner_accepts_ordinary_evidence_text() {
    let text = "rollback_token present\nPATH_MAX\n\"token\": {\"kind\":\"cpu-affinity-restore-file\"}\n\
                sched_setaffinity(1, 128, [0]) = 0\n/proc/12/task/12/status\nkernel 6.18.55\nsha 4c72c9c8";
    assert!(scan(text, &BTreeSet::new()).is_empty());
}
