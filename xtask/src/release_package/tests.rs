use std::os::unix::fs::PermissionsExt;

use super::*;

struct Repo(PathBuf);
impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(root: &Path, args: &[&str]) -> String {
    run(root, "git", args).unwrap()
}

/// A minimal committed repository with the packaged layout and a stub binary whose
/// `--version` names the real HEAD, so package/verify exercise real git, tar and gzip.
fn repo(name: &str) -> (Repo, PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("stutter-release-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for dir in [
        "packaging/tarball",
        "packaging/systemd",
        "packaging/openrc",
        "docs",
        "docs/evidence",
    ] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    fs::create_dir_all(root.join("stutter")).unwrap();
    fs::create_dir_all(root.join("stutter-ebpf")).unwrap();
    for (path, text) in [
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"stutter\", \"stutter-ebpf\"]\n",
        ),
        (
            "rust-toolchain.toml",
            "[toolchain]\nchannel = \"nightly\"\n",
        ),
        ("stutter/Cargo.toml", "[package]\nname = \"stutter\"\n"),
        (
            "stutter-ebpf/Cargo.toml",
            "[package]\nname = \"stutter-ebpf\"\n",
        ),
    ] {
        fs::write(root.join(path), text).unwrap();
    }
    fs::write(
        root.join("Cargo.lock"),
        "[[package]]\nname = \"stutter\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"serde\"\nversion = \"1.0.0\"\nchecksum = \"abc\"\n\n[[package]]\nname = \"stutter-ebpf\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(
        root.join("packaging/tarball/MANIFEST.txt"),
        "bin/stutter\nlib/stutter/stutter.bpf.o\nshare/doc/stutter/INSTALL.md\nshare/stutter/systemd/a.service\nshare/stutter/openrc/a\netc/stutter/\n",
    )
    .unwrap();
    fs::write(root.join("docs/INSTALL.md"), "install").unwrap();
    fs::write(root.join("packaging/systemd/a.service"), "[Unit]").unwrap();
    fs::write(root.join("packaging/openrc/a"), "#!/sbin/openrc-run").unwrap();
    fs::write(
        root.join("docs/evidence/index.json"),
        r#"{"schema_version":1,"entries":[]}"#,
    )
    .unwrap();
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "t@example.org"],
        &["config", "user.name", "t"],
        &["add", "-A"],
        &["commit", "-qm", "release"],
    ] {
        git(&root, args);
    }
    let short = git(&root, &["rev-parse", "--short=7", "HEAD"]);
    let scratch =
        std::env::temp_dir().join(format!("stutter-release-bin-{name}-{}", std::process::id()));
    fs::create_dir_all(&scratch).unwrap();
    let binary = scratch.join("stutter");
    let mut elf = b"\x7fELF".to_vec();
    elf.extend(vec![0_u8; 128]);
    // The stub stops reading its script at `exit`, and carries the object after it as a real binary does.
    let mut bytes = format!("#!/bin/sh\necho 'stutter 0.1.0 (git {short})'\nexit 0\n").into_bytes();
    bytes.extend(&elf);
    fs::write(&binary, bytes).unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
    let object = scratch.join("stutter.bpf.o");
    fs::write(&object, elf).unwrap();
    (Repo(root), binary, object)
}

fn package(root: &Path, binary: &Path, object: &Path, out: &Path) -> anyhow::Result<()> {
    package_release(
        root,
        &PackageArgs {
            binary: binary.to_owned(),
            bpf_object: object.to_owned(),
            out: out.to_owned(),
        },
    )
}

fn verify(dir: &Path, require_acceptance: bool) -> anyhow::Result<()> {
    verify_release(&VerifyArgs {
        // Pinned to the directory as it stands: these tests tamper with what verification itself must catch.
        expect_sums_sha256: Some(crate::validation_campaign::repository::file_sha256(
            &dir.join(SUMS_NAME),
        )?),
        expect_commit: None,
        dir: dir.to_owned(),
        require_acceptance,
        acceptance_bundle: Vec::new(),
    })
}

#[test]
fn packaged_release_verifies_and_every_tamper_is_detected() {
    let (repo, binary, object) = repo("ok");
    let out = repo
        .0
        .join("../")
        .join(format!("stutter-release-out-{}", std::process::id()));
    let out = out.components().collect::<PathBuf>();
    let _ = fs::remove_dir_all(&out);
    package(&repo.0, &binary, &object, &out).unwrap();
    verify(&out, false).unwrap();
    let manifest: Value =
        serde_json::from_slice(&fs::read(out.join(MANIFEST_NAME)).unwrap()).unwrap();
    assert_eq!(manifest["bpf_object"]["required_in_package"], true);
    let supported: Vec<&str> = stutter::api::capabilities::capability_registry()
        .iter()
        .filter(|c| c.tier == stutter::api::capabilities::CapabilityTier::Supported)
        .map(|c| c.id)
        .collect();
    assert_eq!(manifest["supported_capabilities"], json!(supported));
    // Reproducible: the same commit yields byte-identical archives.
    let again = out.with_extension("again");
    let _ = fs::remove_dir_all(&again);
    package(&repo.0, &binary, &object, &again).unwrap();
    assert_eq!(
        fs::read(out.join("stutter-0.1.0-linux-x86_64.tar.gz")).unwrap(),
        fs::read(again.join("stutter-0.1.0-linux-x86_64.tar.gz")).unwrap()
    );
    let _ = fs::remove_dir_all(&again);
    for name in [
        "stutter-0.1.0-linux-x86_64.tar.gz",
        "stutter-0.1.0-source.tar.gz",
        "sbom.cdx.json",
        "SUPPORT.md",
        MANIFEST_NAME,
    ] {
        let path = out.join(name);
        let original = fs::read(&path).unwrap();
        let mut tampered = original.clone();
        tampered.push(b'x');
        fs::write(&path, tampered).unwrap();
        assert!(verify(&out, false).is_err(), "{name} tamper must fail");
        fs::write(&path, original).unwrap();
        verify(&out, false).unwrap();
    }
    // A forged support claim fails even with matching digests.
    let mut forged = manifest.clone();
    forged["supported_capabilities"] = json!(["cpu_affinity_experiment"]);
    fs::write(
        out.join(MANIFEST_NAME),
        serde_json::to_vec_pretty(&forged).unwrap(),
    )
    .unwrap();
    assert!(verify(&out, false).is_err());
    let _ = fs::remove_dir_all(&out);
}

#[test]
fn packaging_fails_closed_on_missing_object_wrong_binary_and_dirty_tree() {
    let (repo, binary, object) = repo("fail");
    let out = |n: &str| {
        std::env::temp_dir().join(format!("stutter-release-fail-{n}-{}", std::process::id()))
    };
    // Missing or non-ELF eBPF object is a release failure, never a warning.
    assert!(package(&repo.0, &binary, &repo.0.join("absent.o"), &out("missing")).is_err());
    let fake = repo.0.join("../fake.o");
    fs::write(&fake, b"not elf").unwrap();
    assert!(package(&repo.0, &binary, &fake, &out("elf")).is_err());
    // Binary built from another revision.
    let stale = binary.with_file_name("stale");
    fs::write(&stale, "#!/bin/sh\necho 'stutter 0.1.0 (git 0000000)'\n").unwrap();
    fs::set_permissions(&stale, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(package(&repo.0, &stale, &object, &out("stale")).is_err());
    // Dirty tree.
    fs::write(repo.0.join("untracked"), "x").unwrap();
    assert!(package(&repo.0, &binary, &object, &out("dirty")).is_err());
    for n in ["missing", "elf", "stale", "dirty"] {
        assert!(!out(n).join("SHA256SUMS").exists());
        let _ = fs::remove_dir_all(out(n));
    }
}

#[test]
fn acceptance_for_the_exact_commit_is_required_when_asked() {
    let (repo, binary, object) = repo("accept");
    let out =
        std::env::temp_dir().join(format!("stutter-release-accept-out-{}", std::process::id()));
    let _ = fs::remove_dir_all(&out);
    package(&repo.0, &binary, &object, &out).unwrap();
    // Nothing is Supported, so a release claiming supported behavior has no basis.
    assert!(verify(&out, true).is_err());
    let _ = fs::remove_dir_all(&out);
}

#[test]
fn binary_version_parsing_requires_a_git_revision() {
    assert_eq!(
        parse_binary_version("stutter 0.1.0 (git abc1234)").unwrap(),
        ("0.1.0".to_owned(), "abc1234".to_owned())
    );
    assert!(parse_binary_version("stutter 0.1.0").is_err());
    assert!(parse_binary_version("other 0.1.0 (git x)").is_err());
}

#[test]
fn an_object_the_binary_does_not_embed_is_refused_even_when_it_is_a_valid_elf() {
    let (repo, binary, object) = repo("foreign-object");
    // A different, perfectly well-formed object: what a stale build directory leaves behind.
    let mut other = b"\x7fELF".to_vec();
    other.extend(vec![1_u8; 128]);
    let foreign = object.with_file_name("stale.bpf.o");
    fs::write(&foreign, &other).unwrap();
    let out = repo
        .0
        .join("../")
        .join(format!("stutter-release-foreign-{}", std::process::id()));
    let out = out.components().collect::<PathBuf>();
    let _ = fs::remove_dir_all(&out);
    let error = package(&repo.0, &binary, &foreign, &out).unwrap_err();
    assert!(format!("{error:#}").contains("does not embed"), "{error:#}");
    assert!(!out.exists(), "nothing is written for a mismatched object");
    assert!(binary_embeds(&binary, &fs::read(&object).unwrap()).unwrap());
    assert!(!binary_embeds(&binary, &other).unwrap());
    assert!(!binary_embeds(&binary, &[]).unwrap());
}

/// Every digest in a hand-built package agrees, but its binary does not carry its eBPF object.
#[test]
fn a_self_consistent_package_whose_binary_lacks_its_object_is_refused_by_verification() {
    let (repo, binary, object) = repo("rebuilt");
    let base =
        std::env::temp_dir().join(format!("stutter-release-handbuilt-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let (out, tree) = (base.join("out"), base.join("tree"));
    fs::create_dir_all(&tree).unwrap();
    package(&repo.0, &binary, &object, &out).unwrap();
    verify(&out, false).unwrap();

    let name = "stutter-0.1.0-linux-x86_64";
    let tarball = format!("{name}.tar.gz");
    let tar = |args: &[&str]| {
        let status = std::process::Command::new("tar")
            .args(args)
            .current_dir(&tree)
            .status()
            .unwrap();
        assert!(status.success());
    };
    let packed = out.join(&tarball).to_string_lossy().into_owned();
    tar(&["-xzf", &packed]);
    let mut other = b"\x7fELF".to_vec();
    other.extend(vec![1_u8; 128]);
    let member = "lib/stutter/stutter.bpf.o";
    fs::write(tree.join(name).join(member), &other).unwrap();
    tar(&["-czf", &packed, name]);

    let manifest_path = out.join(MANIFEST_NAME);
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest["bpf_object"]["sha256"] = json!(sha256_hex(&other));
    let rewrite = |list: &mut Value, key: &str, wanted: &str, digest: String| {
        let entry = list
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|entry| entry[key] == wanted)
            .unwrap();
        entry["sha256"] = json!(digest);
    };
    let tar_digest = file_sha256(&out.join(&tarball)).unwrap();
    rewrite(
        &mut manifest["packaged_files"],
        "path",
        member,
        sha256_hex(&other),
    );
    rewrite(&mut manifest["artifacts"], "name", &tarball, tar_digest);
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    let sums: String = fs::read_to_string(out.join(SUMS_NAME))
        .unwrap()
        .lines()
        .map(|line| {
            let file = line.split_once("  ").unwrap().1;
            format!("{}  {file}\n", file_sha256(&out.join(file)).unwrap())
        })
        .collect();
    fs::write(out.join(SUMS_NAME), sums).unwrap();

    let error = format!("{:#}", verify(&out, false).unwrap_err());
    assert!(error.contains("does not embed"), "{error}");
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn nothing_is_run_from_a_release_that_is_not_pinned_from_outside() {
    let unpinned = verify_release(&VerifyArgs {
        expect_sums_sha256: None,
        expect_commit: None,
        dir: std::env::temp_dir(),
        require_acceptance: false,
        acceptance_bundle: Vec::new(),
    })
    .unwrap_err();
    assert!(
        unpinned
            .to_string()
            .contains("--expect-sums-sha256 is required"),
        "{unpinned:#}"
    );
}
