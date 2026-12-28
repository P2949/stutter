//! `xtask release-install-smoke`: unpack the packaged tarball and exercise the installed binary on
//! the exact recording the candidate's own live observation produced. Every expectation (version,
//! git revision, Supported capability list, eBPF digest) comes from the package's own
//! `release-manifest.json`, so a release does not depend on a validation-campaign manifest. The
//! Core Validation campaign's install-smoke task calls the same implementation.
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use anyhow::bail;
use serde_json::Value;

use super::{MANIFEST_NAME, SUMS_NAME, check_expected_sums, verify::member_files};
use crate::{
    evidence_bundle::is_hex,
    validation_campaign::{
        repository::{file_sha256, reports_revision},
        shell::{Shell, SystemShell},
    },
};

#[derive(clap::Args, Clone, Debug, Eq, PartialEq)]
pub struct InstallSmokeArgs {
    /// The release directory written by `release-package`.
    #[arg(long)]
    pub package: PathBuf,
    /// The exact-RC observation recording (a directory holding `session.json`).
    #[arg(long)]
    pub recording: PathBuf,
    /// Scratch directory the tarball is unpacked into (replaced; defaults to a temporary one).
    #[arg(long)]
    pub install: Option<PathBuf>,
    /// Also require the package to be for exactly this commit.
    #[arg(long)]
    pub expect_commit: Option<String>,
    /// SHA-256 of the release's `SHA256SUMS`, obtained from outside the release directory. Required:
    /// this command runs the packaged binary, and only an outside digest says which binary that is.
    #[arg(long)]
    pub expect_sums_sha256: String,
}

/// What the package itself says it is, read back from the installed binary.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SmokeFacts {
    pub version: String,
    pub revision: String,
    pub supported: Vec<String>,
}

fn step(
    shell: &dyn Shell,
    binary: &str,
    args: &[&str],
    cwd: &Path,
    what: &str,
) -> Result<String, String> {
    let out = shell.run(binary, args, cwd);
    if out.ok() {
        Ok(out.stdout)
    } else {
        Err(format!(
            "{what} failed ({}): {}",
            out.code,
            out.stderr.lines().last().unwrap_or("")
        ))
    }
}

/// Path and digest of every file the manifest says the tarball holds.
fn packaged_digests(manifest: &Value) -> Result<BTreeMap<String, String>, String> {
    manifest["packaged_files"]
        .as_array()
        .ok_or("manifest has no packaged_files")?
        .iter()
        .map(
            |file| match (file["path"].as_str(), file["sha256"].as_str()) {
                (Some(path), Some(digest)) => Ok((path.to_owned(), digest.to_owned())),
                _ => Err("manifest lists a packaged file without a path and digest".to_owned()),
            },
        )
        .collect()
}

/// Unpacks `package` into `install` and checks the installed binary, capabilities, doctor, help
/// surfaces, the recording and the eBPF object against `release-manifest.json`.
pub fn smoke(
    shell: &dyn Shell,
    package: &Path,
    recording: &Path,
    install: &Path,
    expect_commit: Option<&str>,
) -> Result<SmokeFacts, String> {
    let manifest: Value = fs::read(package.join(MANIFEST_NAME))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or("release-manifest.json is missing or unreadable")?;
    let version = manifest["version"]
        .as_str()
        .ok_or("manifest has no version")?;
    let revision = manifest["git_revision"]
        .as_str()
        .ok_or("manifest has no revision")?;
    let mut expected: Vec<String> = manifest["supported_capabilities"]
        .as_array()
        .ok_or("manifest has no supported_capabilities")?
        .iter()
        .filter_map(|c| c.as_str().map(str::to_owned))
        .collect();
    let packaged = packaged_digests(&manifest)?;
    if !is_hex(revision, 40) {
        return Err("manifest git_revision is not a full commit id".to_owned());
    }
    if let Some(expected) = expect_commit
        && revision != expected
    {
        return Err(format!(
            "the package is for {revision}, not the expected commit {expected}"
        ));
    }
    // Nothing is extracted or run before the archive matches its digest and holds only plain
    // files under its own directory.
    let name = format!("stutter-{version}-linux-x86_64");
    let tarball = format!("{name}.tar.gz");
    let sums = fs::read_to_string(package.join(SUMS_NAME)).map_err(|e| e.to_string())?;
    let digest = file_sha256(&package.join(&tarball)).map_err(|e| e.to_string())?;
    if !sums
        .lines()
        .any(|line| line.split_once("  ") == Some((digest.as_str(), tarball.as_str())))
    {
        return Err("the tarball does not match SHA256SUMS".to_owned());
    }
    let listing = step(
        shell,
        "tar",
        &["-tvzf", &package.join(&tarball).to_string_lossy()],
        package,
        "listing the tarball",
    )?;
    let members = member_files(&listing, &name).map_err(|e| e.to_string())?;
    if !members.iter().eq(packaged.keys()) {
        return Err(format!(
            "the package holds {members:?}, the manifest lists {:?}",
            packaged.keys().collect::<Vec<_>>()
        ));
    }
    prepare_install(install)?;
    step(
        shell,
        "tar",
        &[
            "--strip-components=1",
            "-xzf",
            &package.join(&tarball).to_string_lossy(),
            "-C",
            &install.to_string_lossy(),
        ],
        install,
        "unpacking the tarball",
    )?;
    // Nothing from the package runs unless every file is byte for byte what the manifest names.
    for (path, digest) in &packaged {
        if file_sha256(&install.join(path)).ok().as_ref() != Some(digest) {
            return Err(format!("packaged digest differs for {path}"));
        }
    }
    let binary = install.join("bin/stutter");
    let bin = binary.to_string_lossy().into_owned();
    let reported = step(shell, &bin, &["--version"], install, "stutter --version")?;
    if !reported.starts_with(&format!("stutter {version} ("))
        || !reports_revision(&reported, revision)
    {
        return Err(format!(
            "the packaged binary reports {:?}, expected version {version} at {revision}",
            reported.trim()
        ));
    }
    let capabilities: Value = serde_json::from_str(&step(
        shell,
        &bin,
        &["capabilities", "--json"],
        install,
        "stutter capabilities",
    )?)
    .map_err(|e| format!("capabilities output: {e}"))?;
    let mut actual: Vec<String> = capabilities
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["tier"] == "supported")
        .filter_map(|c| c["id"].as_str().map(str::to_owned))
        .collect();
    expected.sort();
    actual.sort();
    if expected != actual {
        return Err(format!(
            "the packaged binary supports {actual:?}, the release manifest lists {expected:?}"
        ));
    }
    // Doctor must run to a verdict; an unprivileged host may legitimately report failures.
    let doctor = shell.run(&bin, &["doctor", "--json"], install);
    if serde_json::from_str::<Value>(&doctor.stdout).map_or(true, |v| v["overall"].is_null()) {
        return Err("stutter doctor produced no verdict".to_owned());
    }
    for help in [["restore", "--help"], ["audit", "--help"]] {
        step(shell, &bin, &help, install, &format!("stutter {}", help[0]))?;
    }
    if !recording.join("session.json").is_file() {
        return Err("no exact-RC observation recording to validate".to_owned());
    }
    // The recording must say which build made it, and that build must be this release's.
    let session: Value = fs::read(recording.join("session.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or("the observation recording's session.json cannot be read")?;
    let recorded = session["metadata"]["stutter_git_rev"]
        .as_str()
        .unwrap_or("");
    if recorded.len() < 7 || !revision.starts_with(recorded) {
        return Err(format!(
            "the observation recording was made by build {recorded:?}, not by {revision}"
        ));
    }
    let recording = recording.to_string_lossy().into_owned();
    step(
        shell,
        &bin,
        &["validate", &recording],
        install,
        "stutter validate",
    )?;
    let analysis: Value = serde_json::from_str(&step(
        shell,
        &bin,
        &["report", &recording, "--analysis-json"],
        install,
        "stutter report",
    )?)
    .map_err(|e| format!("report output: {e}"))?;
    if analysis.get("cluster_analysis").is_none() {
        return Err("the report carries no diagnosis analysis".to_owned());
    }
    let object = install.join("lib/stutter/stutter.bpf.o");
    let bytes = fs::read(&object).map_err(|e| format!("packaged eBPF object: {e}"))?;
    if !bytes.starts_with(b"\x7fELF")
        || file_sha256(&object).ok().as_deref() != manifest["bpf_object"]["sha256"].as_str()
    {
        return Err("the packaged eBPF object is not the manifest's ELF object".to_owned());
    }
    Ok(SmokeFacts {
        version: version.to_owned(),
        revision: revision.to_owned(),
        supported: actual,
    })
}

/// Marks a directory this smoke created and may therefore replace.
const INSTALL_MARKER: &str = ".stutter-install-smoke";

fn prepare_install(install: &Path) -> Result<(), String> {
    let occupied = match fs::read_dir(install) {
        Ok(mut entries) => entries.next().is_some(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(format!("install directory: {error}")),
    };
    if occupied {
        if !install.join(INSTALL_MARKER).is_file() {
            return Err(format!(
                "{} is not empty and was not made by this smoke; it is left alone",
                install.display()
            ));
        }
        fs::remove_dir_all(install).map_err(|e| e.to_string())?;
    }
    fs::create_dir_all(install).map_err(|e| e.to_string())?;
    fs::write(install.join(INSTALL_MARKER), "").map_err(|e| e.to_string())
}

pub fn run(args: &InstallSmokeArgs) -> anyhow::Result<()> {
    let scratch;
    let install = match &args.install {
        Some(path) => path.as_path(),
        None => {
            scratch = std::env::temp_dir().join(format!(
                "stutter-install-smoke-{}-{}",
                std::process::id(),
                crate::evidence_metadata::unix_ms()
            ));
            scratch.as_path()
        }
    };
    check_expected_sums(&args.package, Some(&args.expect_sums_sha256))?;
    let result = smoke(
        &SystemShell,
        &args.package,
        &args.recording,
        install,
        args.expect_commit.as_deref(),
    );
    if args.install.is_none() {
        let _ = fs::remove_dir_all(install);
    }
    match result {
        Ok(facts) => {
            println!(
                "install_smoke=PASS version={} revision={} supported={}",
                facts.version,
                facts.revision,
                facts.supported.join(",")
            );
            Ok(())
        }
        Err(summary) => bail!("install smoke failed: {summary}"),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use serde_json::json;

    use super::*;
    use crate::evidence_bundle::tests::Dir;

    const REVISION: &str = "0123456789abcdef0123456789abcdef01234567";
    const ELF: &[u8] = b"\x7fELF-fake-bpf-object";

    /// A package whose "binary" is a script answering the way the real one does.
    struct Package {
        dir: Dir,
        recording: Dir,
    }

    #[derive(Clone)]
    struct Spec {
        reported_version: String,
        reported_revision: String,
        capabilities: &'static str,
        bpf: &'static [u8],
        manifest_digest: Option<String>,
        recording: bool,
        recorded_revision: String,
        manifest_fault: Option<Fault>,
    }

    #[derive(Clone, Copy)]
    enum Fault {
        Unlisted,
        Altered,
    }

    fn spec() -> Spec {
        Spec {
            reported_version: "0.2.0".to_owned(),
            reported_revision: REVISION[..7].to_owned(),
            capabilities: r#"[{"id":"bounded_autotune_controller","tier":"supported"},{"id":"doctor","tier":"supported"},{"id":"uclamp_experiment","tier":"experimental"}]"#,
            bpf: ELF,
            manifest_digest: None,
            recording: true,
            recorded_revision: REVISION[..7].to_owned(),
            manifest_fault: None,
        }
    }

    fn package(spec: &Spec) -> Package {
        let dir = Dir::new("install-package");
        let tree = Dir::new("install-tree");
        let root = tree.join("stutter-0.2.0-linux-x86_64");
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(root.join("lib/stutter")).unwrap();
        let script = format!(
            "#!/bin/sh\ncase \"$1\" in\n\
             --version) echo 'stutter {} (git {})';;\n\
             capabilities) echo '{}';;\n\
             doctor) echo '{{\"overall\":\"warn\"}}';;\n\
             restore|audit) echo help;;\n\
             validate) [ -f \"$2/session.json\" ] || exit 1;;\n\
             report) echo '{{\"cluster_analysis\":{{}}}}';;\n\
             esac\n",
            spec.reported_version, spec.reported_revision, spec.capabilities
        );
        fs::write(root.join("bin/stutter"), script).unwrap();
        fs::set_permissions(root.join("bin/stutter"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(root.join("lib/stutter/stutter.bpf.o"), spec.bpf).unwrap();
        let tarball = dir.join("stutter-0.2.0-linux-x86_64.tar.gz");
        assert!(
            std::process::Command::new("tar")
                .args(["-czf"])
                .arg(&tarball)
                .arg("-C")
                .arg(&tree.0)
                .arg("stutter-0.2.0-linux-x86_64")
                .status()
                .unwrap()
                .success()
        );
        let mut packaged = ["bin/stutter", "lib/stutter/stutter.bpf.o"]
            .map(|path| json!({"path": path, "sha256": file_sha256(&root.join(path)).unwrap()}))
            .to_vec();
        match spec.manifest_fault {
            Some(Fault::Unlisted) => drop(packaged.pop()),
            Some(Fault::Altered) => packaged[0]["sha256"] = json!("0".repeat(64)),
            None => {}
        }
        let digest = spec
            .manifest_digest
            .clone()
            .unwrap_or_else(|| file_sha256(&root.join("lib/stutter/stutter.bpf.o")).unwrap());
        fs::write(
            dir.join(MANIFEST_NAME),
            serde_json::to_vec(&json!({
                "version": "0.2.0",
                "git_revision": REVISION,
                "supported_capabilities": ["bounded_autotune_controller", "doctor"],
                "bpf_object": {"sha256": digest},
                "packaged_files": packaged,
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join(SUMS_NAME),
            format!(
                "{}  stutter-0.2.0-linux-x86_64.tar.gz\n",
                file_sha256(&tarball).unwrap()
            ),
        )
        .unwrap();
        let recording = Dir::new("install-recording");
        if spec.recording {
            fs::write(
                recording.join("session.json"),
                serde_json::json!({"metadata": {"stutter_git_rev": spec.recorded_revision}})
                    .to_string(),
            )
            .unwrap();
        }
        Package { dir, recording }
    }

    fn smoke_of(spec: &Spec) -> Result<SmokeFacts, String> {
        let package = package(spec);
        let install = Dir::new("install-out");
        smoke(
            &SystemShell,
            &package.dir.0,
            &package.recording.0,
            &install.join("x"),
            None,
        )
    }

    #[test]
    fn a_recording_made_by_another_build_does_not_certify_this_release() {
        for recorded_revision in ["fedcba9", "", "0123"] {
            let error = smoke_of(&Spec {
                recorded_revision: recorded_revision.to_owned(),
                ..spec()
            })
            .unwrap_err();
            assert!(error.contains("was made by build"), "{error}");
        }
    }

    #[test]
    fn a_correct_package_passes_and_reports_what_the_manifest_says() {
        let facts = smoke_of(&spec()).unwrap();
        assert_eq!(facts.version, "0.2.0");
        assert_eq!(facts.revision, REVISION);
        assert_eq!(facts.supported, ["bounded_autotune_controller", "doctor"]);
    }

    #[test]
    fn a_wrong_version_or_revision_is_refused() {
        let wrong_version = Spec {
            reported_version: "0.1.0".to_owned(),
            ..spec()
        };
        assert!(smoke_of(&wrong_version).unwrap_err().contains("reports"));
        let wrong_revision = Spec {
            reported_revision: "fedcba9".to_owned(),
            ..spec()
        };
        assert!(smoke_of(&wrong_revision).unwrap_err().contains("reports"));
    }

    #[test]
    fn a_capability_mismatch_is_refused() {
        let extra = Spec {
            capabilities: r#"[{"id":"bounded_autotune_controller","tier":"supported"},{"id":"doctor","tier":"supported"},{"id":"nice_experiment","tier":"supported"}]"#,
            ..spec()
        };
        assert!(smoke_of(&extra).unwrap_err().contains("supports"));
        let missing = Spec {
            capabilities: r#"[{"id":"doctor","tier":"supported"}]"#,
            ..spec()
        };
        assert!(smoke_of(&missing).unwrap_err().contains("supports"));
    }

    #[test]
    fn a_missing_or_invalid_recording_is_refused() {
        let missing = Spec {
            recording: false,
            ..spec()
        };
        assert!(smoke_of(&missing).unwrap_err().contains("recording"));
    }

    #[test]
    fn a_non_elf_object_or_a_digest_mismatch_is_refused() {
        let not_elf = Spec {
            bpf: b"not an elf",
            ..spec()
        };
        assert!(smoke_of(&not_elf).unwrap_err().contains("eBPF"));
        let wrong_digest = Spec {
            manifest_digest: Some("0".repeat(64)),
            ..spec()
        };
        assert!(smoke_of(&wrong_digest).unwrap_err().contains("eBPF"));
    }

    #[test]
    fn a_file_the_manifest_does_not_describe_is_refused_before_anything_runs() {
        for (fault, expected) in [
            (Fault::Unlisted, "the manifest lists"),
            (Fault::Altered, "digest differs for bin/stutter"),
        ] {
            let spec = Spec {
                manifest_fault: Some(fault),
                // Had the binary run, its version would have been the refusal instead.
                reported_version: "0.1.0".to_owned(),
                ..spec()
            };
            let error = smoke_of(&spec).unwrap_err();
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn an_externally_expected_sums_digest_is_checked_and_a_short_revision_refused() {
        let package = package(&spec());
        let sums = file_sha256(&package.dir.join(SUMS_NAME)).unwrap();
        check_expected_sums(&package.dir.0, Some(&sums)).unwrap();
        check_expected_sums(&package.dir.0, None).unwrap();
        let other = "0".repeat(64);
        let error = check_expected_sums(&package.dir.0, Some(&other)).unwrap_err();
        assert!(error.to_string().contains("nothing was unpacked"));

        let manifest = package.dir.join(MANIFEST_NAME);
        let text = fs::read_to_string(&manifest).unwrap();
        fs::write(&manifest, text.replace(REVISION, &REVISION[..7])).unwrap();
        let install = Dir::new("install-short");
        let error = smoke(
            &SystemShell,
            &package.dir.0,
            &package.recording.0,
            &install.join("x"),
            None,
        )
        .unwrap_err();
        assert!(error.contains("full commit id"), "{error}");
    }

    #[test]
    fn the_command_does_not_run_a_package_nothing_outside_it_vouches_for() {
        #[derive(clap::Parser)]
        struct Cli {
            #[command(flatten)]
            args: InstallSmokeArgs,
        }
        let parse = |extra: &[&str]| {
            let words = ["x", "--package", "p", "--recording", "r"];
            <Cli as clap::Parser>::try_parse_from(words.iter().chain(extra))
        };
        assert!(parse(&[]).is_err());
        assert!(parse(&["--expect-commit", REVISION]).is_err());
        let digest = "a".repeat(64);
        let parsed = parse(&["--expect-sums-sha256", &digest]).unwrap();
        assert_eq!(parsed.args.expect_sums_sha256, digest);
    }

    #[test]
    fn a_foreign_directory_and_an_unsafe_archive_are_refused() {
        let package = package(&spec());
        let install = Dir::new("install-foreign");
        fs::write(install.join("keep"), "mine").unwrap();
        let error = smoke(
            &SystemShell,
            &package.dir.0,
            &package.recording.0,
            &install.0,
            None,
        )
        .unwrap_err();
        assert!(error.contains("left alone"), "{error}");
        assert!(install.join("keep").is_file());
        for listing in [
            "lrwxrwxrwx u/g 0 d t name/link",
            "-rw-r--r-- u/g 1 d t /etc/passwd",
            "-rw-r--r-- u/g 1 d t name/../escape",
        ] {
            assert!(member_files(listing, "name").is_err(), "{listing}");
        }
    }

    #[test]
    fn a_package_without_a_manifest_is_refused() {
        let package = package(&spec());
        fs::remove_file(package.dir.join(MANIFEST_NAME)).unwrap();
        let install = Dir::new("install-out");
        let error = smoke(
            &SystemShell,
            &package.dir.0,
            &package.recording.0,
            &install.join("x"),
            None,
        )
        .unwrap_err();
        assert!(error.contains("release-manifest.json"));
    }
}
