//! Controlled-real and unattended real-game evidence (package D): the frozen manifest, the paired
//! statistics and the preregistered classification, and the honest inventory of what can run.
mod frames;
mod health;
mod inventory;
mod manifest;
mod outcome;
mod run;
#[cfg(test)]
mod run_tests;
#[cfg(test)]
mod tests;

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, bail};
use clap::{Args, Subcommand};
pub use manifest::Manifest;

#[derive(Args, Clone, Debug, Eq, PartialEq)]
pub struct RealWorkloadArgs {
    #[command(subcommand)]
    pub command: RealWorkloadCommand,
}

#[derive(Subcommand, Clone, Debug, Eq, PartialEq)]
pub enum RealWorkloadCommand {
    /// Check a frozen manifest and print its digest.
    Validate { manifest: PathBuf },
    /// Classify caller-supplied pairs by a frozen manifest. The result is unqualified.
    Evaluate {
        manifest: PathBuf,
        /// JSON: {"facts": {...}, "pairs": [...]}.
        results: PathBuf,
    },
    /// Run, or resume, the frozen comparison with supervised executions. An existing output
    /// directory with the same manifest is resumed; a different manifest is refused.
    Run {
        manifest: PathBuf,
        #[arg(long)]
        out: PathBuf,
        /// The stutter binary whose SHA-256 the manifest froze.
        #[arg(long)]
        stutter_bin: PathBuf,
    },
    /// Record what real-workload material this host has and its disposition.
    Inventory {
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        steamapps: Option<PathBuf>,
        /// One title per line: games with a repeatable unattended benchmark or replay.
        #[arg(long)]
        allowlist: Option<PathBuf>,
    },
}

#[derive(serde::Deserialize)]
struct Results {
    facts: outcome::RunFacts,
    pairs: Vec<outcome::PairResult>,
}

/// What `evaluate` prints. Its facts and pairs come from the caller and are bound to no run, so the
/// classification is arithmetic over them and never proof of anything.
#[derive(serde::Serialize)]
struct Evaluation {
    qualified: bool,
    qualification: &'static str,
    verdict: outcome::Verdict,
}

fn evaluate(manifest: &Manifest, results: &Results) -> Evaluation {
    let mut verdict = outcome::classify(manifest, &results.facts, &results.pairs);
    verdict.engineering_pass = false;
    Evaluation {
        qualified: false,
        qualification: "facts and pairs were supplied by the caller; only a supervised run is evidence",
        verdict,
    }
}

fn read_manifest(path: &Path) -> anyhow::Result<Manifest> {
    let manifest: Manifest = serde_json::from_slice(&fs::read(path)?)
        .with_context(|| format!("{} is not a manifest", path.display()))?;
    manifest.validate()?;
    Ok(manifest)
}

/// The frozen manifest says what was built and on what: the pinned binary must report that commit, and the running
/// kernel must be the one recorded (YX-13). The binary is run only after its bytes match the frozen digest.
fn bind_to_host(manifest: &Manifest, stutter_bin: &Path) -> anyhow::Result<()> {
    let digest = crate::evidence_bundle::sha256::sha256_hex(
        &fs::read(stutter_bin).context("read the stutter binary")?,
    );
    anyhow::ensure!(
        digest == manifest.binary_sha256,
        "the stutter binary differs from the frozen manifest"
    );
    let version = std::process::Command::new(stutter_bin)
        .arg("--version")
        .output()
        .context("ask the stutter binary for its version")?;
    let kernel =
        fs::read_to_string("/proc/sys/kernel/osrelease").context("read the kernel release")?;
    check_binding(
        manifest,
        &String::from_utf8_lossy(&version.stdout),
        kernel.trim(),
    )
}

fn check_binding(manifest: &Manifest, version: &str, kernel: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        crate::validation_campaign::repository::reports_revision(version, &manifest.source_commit),
        "the stutter binary reports {:?}, not a build of source_commit {}",
        version.trim(),
        manifest.source_commit
    );
    let recorded = manifest.context.get("kernel").map(String::as_str);
    anyhow::ensure!(
        recorded == Some(kernel),
        "context.kernel is {recorded:?}; the running kernel is {kernel:?}"
    );
    Ok(())
}

pub fn run(args: &RealWorkloadArgs) -> anyhow::Result<()> {
    match &args.command {
        RealWorkloadCommand::Validate { manifest } => {
            println!("{}", read_manifest(manifest)?.frozen_digest()?);
            Ok(())
        }
        RealWorkloadCommand::Run {
            manifest,
            out,
            stutter_bin,
        } => {
            bind_to_host(&read_manifest(manifest)?, stutter_bin)?;
            let report = run::run_guarded(
                manifest,
                out,
                stutter_bin,
                true,
                &crate::owned_study::host::require_idle_host,
            )?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(())
        }
        RealWorkloadCommand::Evaluate { manifest, results } => {
            let manifest = read_manifest(manifest)?;
            let results: Results = serde_json::from_slice(&fs::read(results)?)?;
            let evaluation = evaluate(&manifest, &results);
            println!("{}", serde_json::to_string_pretty(&evaluation)?);
            Ok(())
        }
        RealWorkloadCommand::Inventory {
            out,
            steamapps,
            allowlist,
        } => {
            let steamapps = steamapps.clone().unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                    .join(".local/share/Steam/steamapps")
            });
            let allowed: Vec<String> = match allowlist {
                Some(path) => fs::read_to_string(path)
                    .with_context(|| format!("cannot read {}", path.display()))?
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty() && !line.starts_with('#'))
                    .map(str::to_owned)
                    .collect(),
                None => Vec::new(),
            };
            let inventory = inventory::collect(&steamapps, &allowed)?;
            if inventory.steam_titles.is_empty() && !steamapps.exists() {
                bail!("{} does not exist; pass --steamapps", steamapps.display());
            }
            fs::write(out, serde_json::to_string_pretty(&inventory)?)?;
            println!("{}", inventory.real_game_disposition);
            Ok(())
        }
    }
}
