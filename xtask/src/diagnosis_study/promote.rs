//! Calibration eligibility. A family's fixtures enter the calibration corpus only after that
//! family's target-impact study passed; each promoted copy carries the study metadata that
//! links it to its matched pair, its intervention verification and the impact report digest.
//! The acceptance-time fixtures are never modified.
use std::{fs, path::Path};

use anyhow::{Context, ensure};

use super::store::{RunRecord, StudyDir};
use crate::validation_campaign::state::write_atomic;

/// Copies evidence into independent files: a hard link would let a change to one study rewrite
/// the other. An existing file is never overwritten and must already hold the same bytes.
pub fn copy_tree(from: &Path, to: &Path) -> anyhow::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            ensure!(
                kind.is_file(),
                "{} is not a regular file",
                entry.path().display()
            );
            copy_immutable(&entry.path(), &target)?;
        }
    }
    Ok(())
}

pub fn copy_immutable(from: &Path, to: &Path) -> anyhow::Result<()> {
    let bytes = fs::read(from).with_context(|| format!("read {}", from.display()))?;
    match fs::read(to) {
        Ok(existing) => {
            ensure!(
                existing == bytes,
                "{} already exists with different content",
                to.display()
            );
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => write_atomic(to, &bytes),
        Err(error) => Err(error).with_context(|| format!("read {}", to.display())),
    }
}

/// Adds the study provenance to a fixture's `[provenance]` table.
pub fn annotate(text: &str, extra: &[(&str, String)]) -> anyhow::Result<String> {
    let mut table: toml::Table = text.parse().context("fixture.toml")?;
    let provenance = table
        .get_mut("provenance")
        .and_then(toml::Value::as_table_mut)
        .context("fixture has no [provenance]")?;
    for (key, value) in extra {
        provenance.insert((*key).to_owned(), toml::Value::String(value.clone()));
    }
    Ok(toml::to_string(&table)?)
}

/// Copies one accepted capture into the calibration corpus with its study provenance.
pub fn promote(
    study: &StudyDir,
    study_id: &str,
    run: &RunRecord,
    group: &str,
    impact_sha256: &str,
) -> anyhow::Result<()> {
    let name = run
        .fixture
        .as_deref()
        .context("accepted run has no fixture")?;
    let from = study.fixtures().join(name);
    let to = study.calibration().join("fixtures").join(name);
    // Assembled outside the corpus and renamed in: a failed promotion leaves no half fixture.
    let partial = study.calibration().join("promoting").join(name);
    if partial.exists() {
        fs::remove_dir_all(&partial)?;
    }
    copy_tree(&from, &partial)?;
    let original = fs::read_to_string(from.join("fixture.toml"))?;
    let verification = run.metrics["supporting"].to_string();
    let annotated = annotate(
        &original,
        &[
            ("study", "diagnosis-v2".to_owned()),
            ("study_id", study_id.to_owned()),
            ("matched_group", group.to_owned()),
            ("intervention_verification", verification),
            ("target_impact_report_sha256", impact_sha256.to_owned()),
        ],
    )?;
    write_atomic(&partial.join("fixture.toml"), annotated.as_bytes())?;
    fs::create_dir_all(study.calibration().join("fixtures"))?;
    if to.exists() {
        // An earlier promotion, possibly cut short: every file present must be identical, a missing one is added.
        copy_tree(&partial, &to)?;
        fs::remove_dir_all(&partial)?;
    } else {
        fs::rename(&partial, &to)?;
    }
    Ok(())
}
