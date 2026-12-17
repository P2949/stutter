//! Operator commands that produce GPU qualification evidence (A48-03). Local and read-only towards the machine: they
//! watch a game the owner is running, change no setting, start no load and install nothing.

use std::path::{Path, PathBuf};

use crate::autotune::research::{
    gpu_health::{GpuResetProbe, JournalGpuResetProbe},
    gpu_qualification::{self as qualification, RECEIPT_FILE},
    gpu_qualification_facts::MAX_CAPTURE_BYTES,
    gpu_qualification_producer::{self as producer, CaptureRequest, RunInput},
    report_store::write_new_bounded,
};

#[derive(Debug)]
pub enum QualificationCommand {
    Capture {
        out: PathBuf,
        run_id: String,
        pid: u32,
        seconds: u64,
        game_app_id: u32,
        game_build: String,
        tool: String,
    },
    Assemble {
        out: PathBuf,
        journalctl: PathBuf,
        /// `<capture>` or `<capture>:<benchmark summary>`, both names inside `out`.
        runs: Vec<String>,
    },
}

fn private_dir(path: &Path, uid: u32) -> anyhow::Result<std::fs::File> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path)?;
    anyhow::ensure!(
        meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 == 0,
        "the evidence directory must be a private directory owned by this user"
    );
    Ok(std::fs::File::open(path)?)
}

pub fn run(command: &QualificationCommand, uid: u32) -> anyhow::Result<()> {
    match command {
        QualificationCommand::Capture {
            out,
            run_id,
            pid,
            seconds,
            game_app_id,
            game_build,
            tool,
        } => {
            let dir = private_dir(out, uid)?;
            let gate = qualification::production_gate(out);
            let request = CaptureRequest {
                run_id: run_id.clone(),
                pid: stutter_core::ids::Pid::from(*pid),
                seconds: *seconds,
                game_app_id: *game_app_id,
                game_build: game_build.clone(),
                tool: tool.clone(),
                boot_id: stutter_core::boot::current_boot_id()?,
                proc_root: Path::new("/proc"),
                device: &gate.device,
            };
            let taken = producer::capture(
                &request,
                &|| gate.current_identity(),
                &mut producer::host_clock,
                &mut || std::thread::sleep(std::time::Duration::from_secs(1)),
            )?;
            let name = format!("{run_id}.capture");
            write_new_bounded(&dir, &name, &serde_json::to_vec(&taken)?, MAX_CAPTURE_BYTES)?;
            println!(
                "{name}: {} samples, {} loaded seconds",
                taken.samples.len(),
                taken.loaded_seconds()
            );
        }
        QualificationCommand::Assemble {
            out,
            journalctl,
            runs,
        } => {
            let dir = private_dir(out, uid)?;
            let mut probe = JournalGpuResetProbe::trusted(journalctl.clone())?;
            if let Some(bdf) = qualification::sole_amd_bdf() {
                probe = probe.with_gpu_bdf(bdf);
            }
            let inputs: Vec<_> = runs
                .iter()
                .map(|run| match run.split_once(':') {
                    Some((capture, summary)) => RunInput {
                        capture_file: capture.to_owned(),
                        summary_file: Some(summary.to_owned()),
                    },
                    None => RunInput {
                        capture_file: run.clone(),
                        summary_file: None,
                    },
                })
                .collect();
            let config = qualification::production_gate(out)
                .current_identity()
                .map_err(|error| anyhow::anyhow!("{error}"))?;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_secs();
            let (receipt, status) = producer::assemble(out, &config, &inputs, now, &mut |from| {
                probe
                    .resets_since(from)
                    .map(|scan| scan.count)
                    .map_err(|_| ())
            })?;
            write_new_bounded(
                &dir,
                RECEIPT_FILE,
                &serde_json::to_vec_pretty(&receipt)?,
                MAX_CAPTURE_BYTES,
            )?;
            println!(
                "{RECEIPT_FILE}: {} (sustained {} s)",
                status.code(),
                receipt.sustained_seconds
            );
            anyhow::ensure!(status.is_qualified(), "{}", receipt.claimed_outcome);
        }
    }
    Ok(())
}
