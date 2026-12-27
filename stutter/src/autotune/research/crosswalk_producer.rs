//! The crosswalk's observations, derived from the campaign's own sealed raw evidence rather than asserted: at
//! finalization every child's `resident-windows.json` (the resident runtime's raw per-attempt counters) is read back,
//! and a dossier whose own signal the runtime really received for the whole of every attempt of every measuring child is
//! written down as observed, with an immutable, content-named evidence artifact (`crosswalk-evidence-<sha>.json`) the
//! report later reopens and verifies. Only dossiers whose signal the runtime itself feeds are produced here:
//!
//! * 5.22 PSI: pressure readings in the game's interval records (`psi_samples`).
//! * 5.13 GPU owner/observe: GPU samples (`gpu_samples`).
//! * 5.17 CPU frequency and power guardrail: CPU frequency events (`cpu_freq_samples`).
//! * 5.9 CPU topology, 5.19 one online NUMA node and 5.20 memory guardrail: the kernel's own files (`resident_observer::host_probe`),
//!   looked at once per interval in which the runtime saw the game.
//!
//! A dossier with a single attempt short of the sample floor, or no window at all, is not produced: absence stays
//! `NotObservedInThisCampaign`. Nothing at all is produced while a child's sealed evidence holds a completed attempt
//! that had to be observed and no window covers it: what another child saw does not stand for it. Nothing here upgrades a dossier from a plan or a fixture.

use std::{collections::BTreeSet, fs::File, os::fd::AsFd};

use serde_json::json;

use super::{
    crosswalk::OBSERVATIONS_FILE,
    crosswalk_evidence::file_name,
    report_store::write_new,
    resident_observation::MIN_SAMPLES,
    resident_observer::{WINDOWS_FILE, archive},
};

/// What an inventory reading does not show, by provider: the closure note of a dossier that stands on one. A direct
/// provider has none.
pub(super) fn does_not_show(provider: &str) -> Option<&'static str> {
    Some(match provider {
        "host-cpu-topology-files" => "which CPUs the game ran on, or what its placement cost",
        "host-numa-node-online" => {
            "anything beyond there being one online node: no latency or locality was measured"
        }
        "host-memory-guard-files" => {
            "that memory pressure, swapping or an OOM kill did or did not happen: values are not compared"
        }
        "host-irq-affinity-files" => {
            "where interrupts were handled while the game ran, or any delay from them"
        }
        "host-power-policy-files" => {
            "the clocks reached or a throttle; only that the first CPU's governor and preference exist"
        }
        "host-sched-ext-state-file" => {
            "which scheduler served the game's threads or how it behaved"
        }
        "host-damon-admin-interface" => "any access pattern: only that the DAMON interface answers",
        "host-cpu-rdt-flags" => {
            "cache or memory bandwidth contention: only that allocation is not offered here"
        }
        "host-io-pressure-files" => "any stall: only that the pressure files can be read",
        "host-kernel-cmdline" => {
            "the effect of any boot option: only that the command line can be read"
        }
        _ => return None,
    })
}

/// The dossiers produced, with the provider that fed each and the raw counter that shows it.
/// A reading of a host file or the process list says what exists and could be read: an inventory fact, not an observation
/// of what it did while the game ran. Event streams and a tool's own answered owner state are direct.
fn source_quality(provider: &str) -> &'static str {
    if provider.starts_with("host-") {
        "inventory"
    } else {
        "direct"
    }
}

const PRODUCED: [(&str, &str, &str); 19] = [
    ("5.22", "psi-interval-records", "psi_samples"),
    ("5.13", "gpu-sample-events", "gpu_samples"),
    ("5.17", "cpu-frequency-events", "cpu_freq_samples"),
    ("5.9", "host-cpu-topology-files", "topology_samples"),
    ("5.19", "host-numa-node-online", "single_numa_samples"),
    ("5.20", "host-memory-guard-files", "memory_guard_samples"),
    ("5.18", "host-irq-affinity-files", "irq_placement_samples"),
    ("5.16", "host-power-policy-files", "power_policy_samples"),
    ("5.6", "host-sched-ext-state-file", "sched_ext_samples"),
    ("5.8", "host-damon-admin-interface", "damon_samples"),
    ("5.24", "host-cpu-rdt-flags", "resctrl_absent_samples"),
    ("5.26", "host-io-pressure-files", "io_pressure_samples"),
    ("extra.boot", "host-kernel-cmdline", "boot_cmdline_samples"),
    ("5.1", "gamemode-dbus-owner-state", "owner_gamemode_samples"),
    (
        "5.7",
        "scx-loader-dbus-owner-state",
        "owner_scx_loader_samples",
    ),
    ("5.2", "process-probe-ananicy", "owner_ananicy_samples"),
    (
        "5.3",
        "process-probe-system76-scheduler",
        "owner_system76_samples",
    ),
    ("5.4", "process-probe-tuned", "owner_tuned_samples"),
    ("5.5", "process-probe-bpftune", "owner_bpftune_samples"),
];

/// Whether the resident runtime produces observation evidence for this dossier at all.
pub(super) fn produces(id: &str) -> bool {
    PRODUCED.iter().any(|produced| produced.0 == id)
}

/// The raw windows of every child of a campaign, each child's file digest and the span they cover.
struct Raw {
    /// The counters some window saw fewer than the floor of.
    short: BTreeSet<&'static str>,
    sources: Vec<(String, String)>,
    start: u64,
    end: u64,
}

/// `None` when the campaign kept no window with an observation interval.
fn raw(campaign: &File, uid: u32) -> anyhow::Result<Option<Raw>> {
    // Only a studies directory that is not there kept no windows; a link, a file where it belongs or a refused open may
    // hide them and is a gap in the coverage, never an absence.
    let studies = match crate::syscall::openat_dir_nofollow(campaign.as_fd(), "studies") {
        Ok(dir) => File::from(dir),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => anyhow::bail!("CrosswalkChildWindowsUnreadable"),
    };
    let mut names: Vec<String> = std::fs::read_dir(format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(&studies)
    ))?
    .map(|entry| {
        // A child that cannot be listed or named is a gap in the coverage, never a skip.
        entry?.file_name().into_string().map_err(|name| {
            anyhow::anyhow!("a child of the studies directory has no text name: {name:?}")
        })
    })
    .collect::<anyhow::Result<_>>()?;
    names.sort();
    // Only what a claim stands on is kept of each window, so an archive of any size the writer accepts can be read.
    let mut short = BTreeSet::new();
    let mut uncovered = false;
    let (mut start, mut end) = (None::<u64>, None::<u64>);
    // The raw window files the observations stand on, by child and digest: the evidence names each, so it can be
    // reopened and checked against exactly what was read.
    let mut sources = Vec::new();
    for name in names {
        // A plain file among the children, or an entry that is gone, holds no child. A link where a directory belongs, or a
        // directory that cannot be opened (no permission), may hold windows: that is a gap in the coverage, never a skip.
        let child = match crate::syscall::openat_dir_nofollow(studies.as_fd(), &name) {
            Ok(dir) => File::from(dir),
            Err(error) => {
                let entry = std::fs::symlink_metadata(format!(
                    "/proc/self/fd/{}/{name}",
                    std::os::fd::AsRawFd::as_raw_fd(&studies)
                ));
                let holds_nothing = match entry {
                    Err(missing) => missing.kind() == std::io::ErrorKind::NotFound,
                    Ok(meta) => meta.file_type().is_file(),
                };
                if holds_nothing {
                    continue;
                }
                let _ = error;
                anyhow::bail!("CrosswalkChildWindowsUnreadable");
            }
        };
        let expected = attempts_to_observe(&studies, &child, &name, uid)?;
        let mut covered = BTreeSet::new();
        // A child with no window file kept none, which covers no attempt. One whose file is there but cannot be read
        // whole is a gap in the coverage, never a silent skip.
        let bytes = match archive::for_each_chunk(
            &child,
            WINDOWS_FILE,
            uid,
            archive::MAX_ARCHIVE_BYTES,
            |_, window| {
                covered.extend(window["attempt"].as_u64());
                for (_, _, counter) in PRODUCED {
                    if window[counter].as_u64().unwrap_or(0) < MIN_SAMPLES {
                        short.insert(counter);
                    }
                }
                if let Some(at) = window["started_unix"].as_u64() {
                    start = Some(start.map_or(at, |first| first.min(at)));
                }
                end = end.max(window["ended_unix"].as_u64());
                Ok(())
            },
        ) {
            Ok(manifest) => Some(manifest),
            Err(error) if is_absent(&error) => None,
            Err(_) => anyhow::bail!("CrosswalkChildWindowsUnreadable"),
        };
        uncovered |= !expected.is_subset(&covered);
        let Some(bytes) = bytes else { continue };
        sources.push((name, stutter_core::hash::sha256_hex(&bytes)));
    }
    if uncovered {
        short.extend(PRODUCED.map(|(_, _, counter)| counter));
    }
    Ok(match (start, end) {
        (Some(start), Some(end)) if start < end => Some(Raw {
            short,
            sources,
            start,
            end,
        }),
        _ => None,
    })
}

/// The slots of the child's completed attempts that the resident runtime had to observe, from its sealed evidence.
fn attempts_to_observe(
    studies: &File,
    child: &File,
    name: &str,
    uid: u32,
) -> anyhow::Result<BTreeSet<u64>> {
    let evidence = match crate::syscall::openat_dir_nofollow(child.as_fd(), "evidence") {
        Ok(dir) => File::from(dir),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(_) => anyhow::bail!("CrosswalkChildWindowsUnreadable"),
    };
    let evidence = super::report_store::read_evidence(&evidence, uid)
        .map_err(|_| anyhow::anyhow!("CrosswalkChildWindowsUnreadable"))?;
    let processes = super::child_verify_rules::processes_of(&evidence);
    Ok(
        super::child_verify_rules::observable(studies, name, uid, &processes)
            .into_iter()
            .map(|process| u64::from(process.slot))
            .collect(),
    )
}

/// What an observation artifact claims about its dossier.
pub(super) struct Claim<'a> {
    pub dossier: &'a str,
    pub provider: &'a str,
    pub source_quality: &'a str,
    pub start: u64,
    pub end: u64,
    pub sources: Vec<(String, String)>,
}

/// Whether the campaign's raw windows, read again now, produce exactly this claim: the provider
/// and quality the dossier is fed by, the floor met in every window, the interval they span and
/// every child that kept windows, none left out.
pub(super) fn replays(campaign: &File, uid: u32, mut claim: Claim<'_>) -> bool {
    let Some((_, provider, counter)) = PRODUCED.iter().find(|row| row.0 == claim.dossier) else {
        return false;
    };
    let Ok(Some(raw)) = raw(campaign, uid) else {
        return false;
    };
    claim.sources.sort();
    claim.provider == *provider
        && claim.source_quality == source_quality(provider)
        && !raw.short.contains(counter)
        && (claim.start, claim.end) == (raw.start, raw.end)
        && claim.sources == raw.sources
}

/// Write the campaign's observations record and its evidence artifacts from the children's raw windows.
pub fn produce(campaign: &File, uid: u32, campaign_sha256: &str) -> anyhow::Result<()> {
    let Some(Raw {
        short,
        sources,
        start,
        end,
    }) = raw(campaign, uid)?
    else {
        return Ok(());
    };
    let mut rows = Vec::new();
    for (id, provider, counter) in PRODUCED {
        if short.contains(counter) {
            continue;
        }
        let artifact = serde_json::to_vec(&json!({
            "schema": 1, "dossier": id, "campaign_sha256": campaign_sha256, "provider": provider,
            "source_quality": source_quality(provider), "start_unix": start, "end_unix": end,
            "sources": sources
                .iter()
                .map(|(child, sha256)| json!({ "child": child, "sha256": sha256 }))
                .collect::<Vec<_>>(),
        }))?;
        let digest = stutter_core::hash::sha256_hex(&artifact);
        write_once(campaign, &file_name(&digest), &artifact)?;
        rows.push(json!({ "id": id, "evidence_sha256": digest }));
    }
    if rows.is_empty() {
        return Ok(());
    }
    write_once(
        campaign,
        OBSERVATIONS_FILE,
        &serde_json::to_vec(&json!({ "rows": rows }))?,
    )
}

fn write_once(dir: &File, name: &str, bytes: &[u8]) -> anyhow::Result<()> {
    match write_new(dir, name, bytes) {
        Ok(()) => Ok(()),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists) =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// Whether a read failed only because the file is not there.
fn is_absent(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
}

#[cfg(test)]
#[path = "crosswalk_producer_tests.rs"]
mod tests;
