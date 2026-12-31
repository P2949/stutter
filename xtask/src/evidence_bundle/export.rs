//! Raw live-acceptance output → canonical bundle: sanitize first, scan second,
//! manifest last, then re-verify with the independent verifier before publishing.
use std::{fs, path::Path};

use anyhow::{Context, bail, ensure};
use serde_json::{Value, json};

use super::{
    BUNDLE_SCHEMA_VERSION, ENVIRONMENT_FIELDS, EvidenceKind, MAX_FILE_BYTES,
    REQUIRED_ENVIRONMENT_FIELDS, field,
    privacy::{PLACEHOLDERS, Redactor},
    read_json,
    sha256::sha256_hex,
    string_field, summary_json,
    verify::{forbidden_name, list_files, run_checks},
};

/// A private, never-before-existing staging directory next to `out`: created exclusively, so a pre-existing path of any
/// name is never adopted, emptied or removed. Only this directory is cleaned up on failure.
fn staging_dir(out: &Path) -> anyhow::Result<std::path::PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let name = out
        .file_name()
        .context("bundle output has no file name")?
        .to_string_lossy();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let partial = out.with_file_name(format!(".{name}.partial-{}-{nanos}", std::process::id()));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&partial)
        .with_context(|| format!("cannot create the staging directory {}", partial.display()))?;
    Ok(partial)
}

/// Read a regular file of at most `max` bytes, deciding by the opened descriptor and never allocating past the bound.
pub(super) fn read_bounded(path: &Path, max: u64) -> anyhow::Result<Vec<u8>> {
    use std::{io::Read, os::unix::fs::OpenOptionsExt};
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "not a regular file");
    ensure!(metadata.len() <= max, "larger than {max} bytes");
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= max,
        "grew past {max} bytes while being read"
    );
    Ok(bytes)
}

fn is_log(relative: &str) -> bool {
    ["stdout", "stderr", "log", "txt"]
        .iter()
        .any(|suffix| relative.ends_with(&format!(".{suffix}")))
}

/// Fields that describe the platform rather than this machine's owner, kept as they are when they read as one.
const PROVENANCE_FIELDS: [&str; 4] = ["distribution", "kernel_release", "cpu_model", "rust"];

/// Whether a provenance field holds only what its schema allows; anything else is sanitized like any other text.
fn reads_as_provenance(field: &str, text: &str) -> bool {
    let made_of = |text: &str, others: &str| {
        text.chars()
            .all(|c| c.is_ascii_alphanumeric() || others.contains(c))
    };
    let lines = |test: &dyn Fn(&str) -> bool| text.len() <= 1_000 && text.lines().all(test);
    match field {
        "kernel_release" => text.len() <= 100 && made_of(text, "._+-"),
        "cpu_model" => text.len() <= 200 && made_of(text, " _.()@+-"),
        "distribution" => lines(&|line| {
            line.split_once('=').is_some_and(|(key, value)| match key {
                "ID" | "VERSION_ID" | "NAME" | "VERSION" | "PRETTY_NAME" | "VERSION_CODENAME"
                | "BUILD_ID" => made_of(value, " ._\"()-"),
                "HOME_URL" => value.starts_with("\"https://") && made_of(value, "._\"-:/"),
                _ => false,
            })
        }),
        "rust" => lines(&|line| {
            [
                "rustc ",
                "binary: ",
                "commit-hash: ",
                "commit-date: ",
                "host: ",
                "release: ",
                "LLVM version: ",
            ]
            .iter()
            .any(|start| line.starts_with(start))
                && made_of(line, " _-.():+")
        }),
        _ => false,
    }
}

fn local_redactor(root: &Path, raw: &Path) -> anyhow::Result<Redactor> {
    let identity = crate::sanitize_run::local_identity()
        .context("the local identity is unknown, so it cannot be redacted")?;
    let environment_home = std::env::var("HOME").ok();
    let homes: Vec<&str> = [identity.home.as_deref(), environment_home.as_deref()]
        .into_iter()
        .flatten()
        .collect();
    Ok(Redactor::for_machine(
        &raw.to_string_lossy(),
        &root.to_string_lossy(),
        &homes,
        &identity.users,
        Some(&identity.hostname),
    ))
}

/// The portable environment: the listed fields only, each sanitized unless it is platform provenance.
fn portable_environment(environment: &Value, redactor: &Redactor) -> anyhow::Result<String> {
    let mut portable = serde_json::Map::new();
    for name in ENVIRONMENT_FIELDS {
        let Some(value) = environment.get(name) else {
            continue;
        };
        let kept = PROVENANCE_FIELDS.contains(&name)
            && value
                .as_str()
                .is_some_and(|text| reads_as_provenance(name, text));
        let value = if kept {
            value.clone()
        } else {
            serde_json::from_str(&redactor.sanitize(&serde_json::to_string(value)?))
                .with_context(|| format!("environment field {name} did not survive sanitizing"))?
        };
        portable.insert(name.to_owned(), value);
    }
    Ok(serde_json::to_string_pretty(&portable)?)
}

/// A file name that may be published: ordinary characters and placeholders, and no hidden or relative part.
fn publishable_name(name: &str) -> bool {
    name.split('/').all(|part| {
        !part.is_empty()
            && !part.starts_with('.')
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_-.<>+=@:,".contains(c))
    })
}

pub fn export_bundle(root: &Path, raw: &Path, out: &Path) -> anyhow::Result<()> {
    ensure!(
        !out.exists(),
        "bundle output {} already exists",
        out.display()
    );
    let raw = fs::canonicalize(raw).with_context(|| format!("raw evidence {}", raw.display()))?;
    let result = read_json(&raw.join("result.json"))
        .context("raw evidence has no result.json; the suite did not finish")?;
    let environment = read_json(&raw.join("environment.json")).context(
        "raw evidence has no environment.json (e.g. a BLOCKED preflight); nothing to export",
    )?;
    for name in REQUIRED_ENVIRONMENT_FIELDS {
        if field(&environment, name).is_err() {
            bail!(
                "raw evidence lacks provenance field {name}; rerun the suite from the exact \
                 committed source (historical metadata is never reconstructed)"
            );
        }
    }
    let kind = EvidenceKind::parse(string_field(&environment, "evidence_kind")?)?;
    let redactor = local_redactor(root, &raw)?;
    let partial = staging_dir(out)?;
    let built = (|| -> anyhow::Result<()> {
        fs::create_dir(partial.join("logs"))?;
        fs::create_dir(partial.join("artifacts"))?;
        // 1. Sanitize and stage every regular text file.
        let (mut logs, mut artifacts) = (0_usize, 0_usize);
        for relative in list_files(&raw)? {
            ensure!(!forbidden_name(&relative), "refusing to export {relative}");
            if relative == "environment.json" {
                continue;
            }
            // The disposable workload binaries a suite installed are not evidence, wherever a case put them:
            // at the top of the output or under a per-case directory.
            if relative.starts_with("steamapps/") || relative.contains("/steamapps/") {
                continue;
            }
            let bytes = read_bounded(&raw.join(&relative), MAX_FILE_BYTES).with_context(|| {
                format!("{relative} exceeds the bundle size limit or cannot be read")
            })?;
            let text = String::from_utf8(bytes)
                .ok()
                .filter(|text| !text.contains('\0'))
                .with_context(|| format!("refusing non-text artifact {relative}"))?;
            let clean = redactor.sanitize(&text);
            // A file name can carry identity as well as its text can.
            let name = redactor.sanitize(&relative);
            ensure!(
                publishable_name(&name)
                    && super::privacy::scan(&name, &Default::default()).is_empty(),
                "refusing a file whose name cannot be published"
            );
            // What sanitizing again would still change is something it cannot settle.
            ensure!(
                redactor.sanitize(&clean) == clean && redactor.sanitize(&name) == name,
                "{name} does not come out of sanitizing clean"
            );
            let target = if is_log(&relative) {
                logs += 1;
                partial.join("logs").join(&name)
            } else {
                artifacts += 1;
                partial.join("artifacts").join(&name)
            };
            ensure!(
                !target.exists(),
                "two raw files share the sanitized name {name}"
            );
            fs::create_dir_all(target.parent().context("no parent")?)?;
            fs::write(target, clean)?;
        }
        // 2. Whitelisted, sanitized environment.
        fs::write(
            partial.join("environment.json"),
            portable_environment(&environment, &redactor)?,
        )?;
        // 3. Receipt.
        let cases = result["cases"]
            .as_array()
            .map(|cases| {
                cases
                    .iter()
                    .map(|case| {
                        json!({
                            "name": case["checkpoint"].as_str().or(case["name"].as_str()),
                            "status": case["status"],
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let receipt = json!({
            "schema_version": BUNDLE_SCHEMA_VERSION,
            "suite": environment["suite"],
            "evidence_kind": kind.as_str(),
            "status": result["status"],
            "capture_id": environment["capture_id"],
            "captured_unix_ms": environment["captured_unix_ms"],
            "finished_unix_ms": result["finished_unix_ms"],
            "source": {
                "commit": environment["commit"],
                "dirty": environment["source_dirty"],
                "matches_binary": environment["source_matches_binary"],
            },
            "binary": {"version": environment["binary_version"], "sha256": environment["binary_sha256"]},
            "cargo_lock_sha256": environment["cargo_lock_sha256"],
            "artifact_schema": environment["artifact_schema"],
            "environment": "environment.json",
            "scope": result["scope"],
            "limitations": result["scope"],
            "not_claimed": result["not_claimed"],
            "error": result["error"],
            "cases": cases,
            "files": {"logs": logs, "artifacts": artifacts},
            "sanitization": {
                "placeholders": PLACEHOLDERS.iter().map(|(k, v)| (k.to_string(), json!(v))).collect::<serde_json::Map<_, _>>()
            },
        });
        fs::write(
            partial.join("receipt.json"),
            redactor.sanitize(&serde_json::to_string_pretty(&receipt)?),
        )?;
        // 4. Pre-manifest validation record, README, then the manifest last.
        // The README says nothing the sanitized receipt does not.
        let published: Value =
            serde_json::from_str(&redactor.sanitize(&serde_json::to_string_pretty(&receipt)?))
                .context("the receipt did not survive sanitizing")?;
        fs::write(partial.join("README.md"), readme(&published))?;
        let pre = run_checks(&partial)?
            .into_iter()
            .filter(|(name, _, _)| name != "required_files" && name != "manifest")
            .collect::<Vec<_>>();
        fs::write(
            partial.join("validation.json"),
            serde_json::to_string_pretty(&json!({
                "schema_version": BUNDLE_SCHEMA_VERSION,
                "note": "checks run by the exporter before the manifest existed; \
                         `xtask evidence-verify` recomputes everything independently",
                "checks": summary_json(&pre),
            }))?,
        )?;
        let mut manifest = String::new();
        for relative in list_files(&partial)? {
            if relative == "MANIFEST.sha256" {
                continue;
            }
            manifest.push_str(&super::manifest_line(
                &sha256_hex(&read_bounded(&partial.join(&relative), MAX_FILE_BYTES)?),
                &relative,
            ));
        }
        fs::write(partial.join("MANIFEST.sha256"), manifest)?;
        // 5. The independent verifier must accept what we are about to publish.
        super::fail_if_any(&run_checks(&partial)?)
    })();
    if let Err(error) = built {
        let _ = fs::remove_dir_all(&partial);
        return Err(error.context("evidence export refused; nothing was published"));
    }
    // Published without replacing: a destination that appeared while staging (even an empty directory) is never
    // overwritten, and the finished staging is removed rather than left behind.
    if let Err(error) = publish_no_replace(&partial, out) {
        let _ = fs::remove_dir_all(&partial);
        return Err(error)
            .with_context(|| format!("cannot publish {} without replacing it", out.display()));
    }
    println!("evidence_exported={}", out.display());
    Ok(())
}

fn readme(receipt: &Value) -> String {
    format!(
        "# Evidence bundle: {suite}\n\n\
         - status: **{status}**\n- evidence kind: `{kind}`\n- capture: `{capture}`\n\
         - source commit: `{commit}`\n- binary sha256: `{binary}`\n\n\
         Verify with `cargo run -p xtask -- evidence-verify <this directory>`.\n\
         Local paths, account and host names are replaced by documented placeholders \
         (see `receipt.json` → `sanitization`); the platform fields of `environment.json` are kept.\n\
         See `not_claimed` in `receipt.json` for what this evidence does not establish.\n",
        suite = receipt["suite"].as_str().unwrap_or("?"),
        status = receipt["status"].as_str().unwrap_or("?"),
        kind = receipt["evidence_kind"].as_str().unwrap_or("?"),
        capture = receipt["capture_id"].as_str().unwrap_or("?"),
        commit = receipt["source"]["commit"].as_str().unwrap_or("?"),
        binary = receipt["binary"]["sha256"].as_str().unwrap_or("?"),
    )
}

/// Rename `from` to `to` only if `to` does not exist (`renameat2` with `RENAME_NOREPLACE`).
pub(crate) fn publish_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let cstr = |path: &Path| {
        CString::new(path.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))
    };
    let (from, to) = (cstr(from)?, cstr(to)?);
    crate::ffi::rename_with(&from, &to, libc::RENAME_NOREPLACE)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A52-06 review: the multi-line provenance fields were rewritten whenever they held the account's name.
    #[test]
    fn multi_line_provenance_keeps_a_word_that_is_also_a_local_name() {
        let redactor = Redactor::for_machine("/r", "/c", &[], &["nixos".to_owned()], Some("nixos"));
        let distribution = "NAME=NixOS\nID=nixos\nHOME_URL=\"https://nixos.org/\"\n";
        let environment = json!({"distribution": distribution, "suite": "nixos"});

        let portable: Value =
            serde_json::from_str(&portable_environment(&environment, &redactor).unwrap()).unwrap();

        assert_eq!(portable["distribution"], distribution);
        assert_eq!(portable["suite"], "<USER>");
        for (field, text) in [
            ("distribution", "NAME=x\nDIR=/home/x"),
            ("cpu_model", "CPU of /home/x"),
            ("kernel_release", "6.18 x"),
            ("rust", "rustc 1.0\nsysroot: /opt/x"),
        ] {
            assert!(!reads_as_provenance(field, text), "{text}");
        }
    }
}
