use std::{
    fs,
    path::Path,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use super::model::{NvidiaSample, NvidiaState, NvidiaWorker};

/// The PCI address of the device at `device`, if it is an NVIDIA one.
pub(super) fn nvidia_address_of(device: &Path) -> Option<String> {
    let vendor = fs::read_to_string(device.join("vendor")).ok()?;
    if vendor.trim() != "0x10de" {
        return None;
    }
    let real = fs::canonicalize(device).ok()?;
    real.file_name()?.to_str().map(str::to_owned)
}

/// The address of the only NVIDIA display device, or nothing when there is none or a choice.
pub(super) fn sole_nvidia_gpu(pci_root: &Path) -> Option<String> {
    let mut gpus = fs::read_dir(pci_root)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|device| {
            // Class 0x03 is a display controller; the card's audio function is not.
            fs::read_to_string(device.join("class"))
                .is_ok_and(|class| class.trim().starts_with("0x03"))
        })
        .filter_map(|device| nvidia_address_of(&device));
    let first = gpus.next()?;
    gpus.next().is_none().then_some(first)
}

/// Samples the one device at `address`; without `-i`, `nvidia-smi` lists every GPU and the first
/// line would be read as the game's.
pub(super) fn start_nvidia_smi_thread(address: String) -> NvidiaWorker {
    let state = Arc::new(NvidiaState::new());

    let state_clone = state.clone();
    std::thread::spawn(move || {
        while !state_clone.shutdown.load(Ordering::Relaxed) {
            let output = std::process::Command::new("nvidia-smi")
                .args(["-i", address.as_str()])
                .args([
                    "--query-gpu=utilization.gpu,memory.used,memory.total",
                    "--format=csv,noheader,nounits",
                ])
                .output();

            if let Ok(out) = output
                && let Ok(s) = String::from_utf8(out.stdout)
                && let Some(sample) = parse_nvidia_smi_sample(&s)
                && let Ok(mut latest) = state_clone.latest.lock()
            {
                *latest = Some(sample);
            }

            // Sleep in small increments but with a larger total interval to
            // avoid spawning `nvidia-smi` frequently. Default total wait is
            // 5s, checked every 100ms so the worker can shut down promptly.
            let total_ms = 5_000u64;
            let step_ms = 100u64;
            let iterations = (total_ms / step_ms) as usize;
            for _ in 0..iterations {
                if state_clone.shutdown.load(Ordering::Relaxed) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(step_ms));
            }
        }
    });

    NvidiaWorker { state }
}

pub(super) fn parse_nvidia_smi_sample(output: &str) -> Option<NvidiaSample> {
    let line = output.lines().next()?;
    let mut parts = line.split(',').map(str::trim);
    let busy = parts.next()?.parse::<u32>().ok()?;
    let used_mb = parts.next()?.parse::<u64>().ok()?;
    let total_mb = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }

    Some(NvidiaSample {
        gpu_busy_percent: busy,
        vram_used_bytes: used_mb * 1024 * 1024,
        vram_total_bytes: total_mb * 1024 * 1024,
    })
}
