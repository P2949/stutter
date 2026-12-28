//! The exact directives of every packaged systemd unit.
//!
//! A substring check lets a unit gain a capability, lose a sandboxing directive or move its restore hook and still
//! pass. Each unit is parsed and compared as a whole, so any added, removed or altered directive is a failure that has
//! to be reviewed here. `Description` and `Documentation` carry no behaviour and are not compared. The shell scripts
//! the low-risk and observe units run are pinned by digest, so any change to one has to be reviewed here too.

use std::{collections::BTreeSet, path::Path};

use anyhow::bail;

use crate::evidence_bundle::sha256::sha256_hex;

const SHELL: &str = "/bin/sh -eu -c";

/// A capability list is a set: its tokens in one order, each once. Every other value is as written.
fn ordered(key: &str, value: &str) -> String {
    if matches!(key, "CapabilityBoundingSet" | "AmbientCapabilities") {
        let tokens: BTreeSet<&str> = value.split_whitespace().collect();
        tokens.into_iter().collect::<Vec<_>>().join(" ")
    } else {
        value.to_owned()
    }
}

/// `Section.Key=value` for every directive, with continued lines joined and capability sets in a fixed order.
fn directives(unit: &str) -> anyhow::Result<Vec<String>> {
    let mut found = Vec::new();
    let mut section = "";
    let mut continued: Option<String> = None;
    for line in unit.lines() {
        let line = line.trim();
        if continued.is_none() {
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                section = name;
                continue;
            }
        }
        let mut whole = continued.take().unwrap_or_default();
        if let Some(head) = line.strip_suffix('\\') {
            whole.push_str(head);
            continued = Some(whole);
            continue;
        }
        whole.push_str(line);
        let Some((key, value)) = whole.split_once('=') else {
            bail!("unit line is not a directive: {whole}");
        };
        let (key, mut value) = (key.trim(), value.trim().to_owned());
        if matches!(key, "Description" | "Documentation") {
            continue;
        }
        value = ordered(key, &value);
        if key == "ExecStart" && value.starts_with(SHELL) {
            let script = &value[SHELL.len()..];
            value = format!("{SHELL} sha256={}", sha256_hex(script.as_bytes()));
        }
        found.push(format!("{section}.{key}={value}"));
    }
    if continued.is_some() {
        bail!("unit ends inside a continued line");
    }
    found.sort();
    Ok(found)
}

/// Fails unless `unit` holds exactly the `expected` directives, each as often as listed.
fn check_unit(name: &str, unit: &str, expected: &[&str]) -> anyhow::Result<()> {
    let found = directives(unit)?;
    let mut pinned: Vec<String> = expected
        .iter()
        .map(|line| match line.split_once('=') {
            Some((path, value)) => {
                let key = path.rsplit('.').next().unwrap_or(path);
                format!("{path}={}", ordered(key, value))
            }
            None => (*line).to_owned(),
        })
        .collect();
    pinned.sort();
    if found == pinned {
        return Ok(());
    }
    let unexpected: Vec<_> = found.iter().filter(|l| !pinned.contains(l)).collect();
    let missing: Vec<_> = pinned.iter().filter(|l| !found.contains(l)).collect();
    bail!(
        "{name} differs from its pinned directives: unexpected {unexpected:?}, missing {missing:?}"
    )
}

pub(super) fn check_packaged_units(systemd: &Path) -> anyhow::Result<()> {
    for (name, expected) in UNITS {
        check_unit(name, &super::read(systemd.join(name))?, expected)?;
    }
    Ok(())
}

const UNITS: &[(&str, &[&str])] = &[
    (
        "stutter-advisor.service",
        &[
            "Service.ExecStart=%h/.local/bin/stutter advisor --watch-runs",
            "Service.Restart=on-failure",
            "Service.RestartSec=5",
            "Install.WantedBy=default.target",
        ],
    ),
    (
        "stutter-agent.service",
        &[
            "Unit.After=network-online.target",
            "Unit.Wants=network-online.target",
            "Service.Type=simple",
            "Service.EnvironmentFile=-/etc/stutter/agent.env",
            "Service.Environment=HOME=/var/lib/stutter",
            "Service.ExecStart=/usr/bin/stutter agent --unix-socket /run/stutter/agent.sock",
            "Service.ExecStopPost=/usr/bin/stutter daemon emergency-restore",
            "Service.Restart=on-failure",
            "Service.RestartSec=5s",
            "Service.TimeoutStopSec=30s",
            "Service.KillMode=control-group",
            "Service.StateDirectory=stutter",
            "Service.LogsDirectory=stutter",
            "Service.RuntimeDirectory=stutter",
            "Service.PrivateTmp=true",
            "Service.ProtectSystem=full",
            "Service.NoNewPrivileges=true",
            "Service.RestrictSUIDSGID=true",
            "Service.LockPersonality=true",
            "Service.ReadWritePaths=/var/lib/stutter /var/log/stutter /run",
            "Install.WantedBy=multi-user.target",
        ],
    ),
    (
        "stutter-autotune-bounded@.service",
        &[
            "Unit.Requires=stutter-privileged-worker@%i.service",
            "Unit.BindsTo=stutter-privileged-worker@%i.service",
            "Unit.After=stutter-privileged-worker@%i.service",
            "Service.Type=simple",
            "Service.User=%i",
            "Service.Delegate=yes",
            "Service.Environment=HOME=/var/lib/stutter/autotune-%i",
            "Service.Environment=STUTTER_SERVICE_WORKER_SOCKET=/run/stutter-worker-%i/worker.sock",
            "Service.ExecStart=@BINARY@ autotune --config @CONFIG_DIR@/autotune-bounded-%i.toml --mode apply-medium-risk --allow-medium-risk --auto-focus --focus-source heuristic --preset lightweight",
            "Service.ExecStopPost=@BINARY@ daemon emergency-restore",
            "Service.Restart=on-failure",
            "Service.RestartSec=5",
            "Service.StateDirectory=stutter/autotune-%i",
            "Service.StateDirectoryMode=0700",
            "Service.RuntimeDirectory=stutter-autotune-%i",
            "Service.RuntimeDirectoryMode=0700",
            "Service.LogsDirectory=stutter-autotune-%i",
            "Service.LogsDirectoryMode=0700",
            "Service.CapabilityBoundingSet=CAP_BPF CAP_PERFMON CAP_SYS_RESOURCE CAP_DAC_READ_SEARCH",
            "Service.AmbientCapabilities=CAP_BPF CAP_PERFMON CAP_SYS_RESOURCE CAP_DAC_READ_SEARCH",
            "Service.NoNewPrivileges=true",
            "Service.ProtectSystem=strict",
            "Service.ProtectHome=read-only",
            "Service.PrivateTmp=true",
            "Service.UMask=0077",
            "Install.WantedBy=multi-user.target",
        ],
    ),
    (
        "stutter-autotune-low-risk.service",
        &[
            "Unit.After=network.target",
            "Service.Type=simple",
            "Service.EnvironmentFile=-/etc/stutter/autotune-low-risk.env",
            "Service.Environment=HOME=/var/lib/stutter",
            "Service.Environment=STUTTER_AUTOTUNE_MODE=apply-low-risk",
            "Service.Environment=STUTTER_AUTOTUNE_PRESET=diagnosis",
            "Service.Environment=STUTTER_AUTOTUNE_SUMMARY_MS=1000",
            "Service.Environment=STUTTER_AUTOTUNE_FOCUS_SOURCE=hybrid",
            "Service.Environment=STUTTER_AUTOTUNE_CANDIDATE_SECONDS=30",
            "Service.ExecStart=/bin/sh -eu -c sha256=4249ba41d2edc705e61b03a4c02eb1c66fb5253620a2c4ec617b2075bbdacd41",
            "Service.ExecStopPost=/usr/bin/stutter daemon emergency-restore",
            "Service.Restart=on-failure",
            "Service.RestartSec=5s",
            "Service.TimeoutStopSec=30s",
            "Service.KillMode=control-group",
            "Service.StateDirectory=stutter",
            "Service.LogsDirectory=stutter",
            "Service.RuntimeDirectory=stutter",
            "Service.PrivateTmp=true",
            "Service.ProtectSystem=full",
            "Service.NoNewPrivileges=true",
            "Service.RestrictSUIDSGID=true",
            "Service.LockPersonality=true",
            "Service.ReadWritePaths=/var/lib/stutter /var/log/stutter /run",
            "Install.WantedBy=multi-user.target",
        ],
    ),
    (
        "stutter-autotune-observe.service",
        &[
            "Unit.After=network.target",
            "Service.Type=simple",
            "Service.EnvironmentFile=-/etc/stutter/autotune-observe.env",
            "Service.Environment=HOME=/var/lib/stutter",
            "Service.Environment=STUTTER_AUTOTUNE_MODE=observe",
            "Service.Environment=STUTTER_AUTOTUNE_PRESET=diagnosis",
            "Service.Environment=STUTTER_AUTOTUNE_SUMMARY_MS=1000",
            "Service.Environment=STUTTER_AUTOTUNE_FOCUS_SOURCE=hybrid",
            "Service.ExecStart=/bin/sh -eu -c sha256=c39b4b9616f4440c8c0039c53705489692deb2b84d3b9e3fe093a692a9d240a2",
            "Service.Restart=on-failure",
            "Service.RestartSec=5s",
            "Service.StateDirectory=stutter",
            "Service.LogsDirectory=stutter",
            "Service.RuntimeDirectory=stutter",
            "Service.PrivateTmp=true",
            "Service.ProtectSystem=full",
            "Service.NoNewPrivileges=true",
            "Service.RestrictSUIDSGID=true",
            "Service.LockPersonality=true",
            "Service.ReadWritePaths=/var/lib/stutter /var/log/stutter /run",
            "Install.WantedBy=multi-user.target",
        ],
    ),
    (
        "stutter-privileged-worker@.service",
        &[
            "Unit.Before=stutter-autotune-bounded@%i.service",
            "Service.Type=simple",
            "Service.User=root",
            "Service.Environment=STUTTER_SERVICE_CONFIG=@CONFIG_DIR@/autotune-bounded-%i.toml",
            "Service.Environment=STUTTER_SERVICE_BACKEND=systemd",
            "Service.Environment=HOME=/var/lib/stutter/worker-%i",
            "Service.ExecStart=@BINARY@ privileged-worker --socket /run/stutter-worker-%i/worker.sock --controller-user %i",
            "Service.ExecStartPost=-@SYSTEMCTL@ --no-block start stutter-autotune-bounded@%i.service",
            "Service.ExecStopPost=@BINARY@ privileged-worker --socket /run/stutter-worker-%i/worker.sock --controller-user %i --recover-only",
            "Service.Restart=on-failure",
            "Service.RestartSec=1",
            "Service.StateDirectory=stutter/worker-%i",
            "Service.StateDirectoryMode=0700",
            "Service.RuntimeDirectory=stutter-worker-%i",
            "Service.RuntimeDirectoryMode=0711",
            "Service.RuntimeDirectoryPreserve=restart",
            "Service.UMask=0077",
            "Service.NoNewPrivileges=true",
            "Service.CapabilityBoundingSet=CAP_SYS_NICE CAP_SYS_PTRACE CAP_CHOWN CAP_DAC_OVERRIDE",
            "Service.ProtectSystem=strict",
            "Service.ReadWritePaths=/sys/fs/cgroup",
            "Service.ProtectHome=read-only",
            "Service.PrivateTmp=true",
            "Service.ProtectKernelModules=true",
            "Service.ProtectClock=true",
            "Service.ProtectHostname=true",
            "Service.RestrictAddressFamilies=AF_UNIX",
            "Service.RestrictNamespaces=true",
            "Service.LockPersonality=true",
            "Service.SystemCallArchitectures=native",
            "Install.WantedBy=multi-user.target",
        ],
    ),
    (
        "stutter-validation-resume.service",
        &[
            "Unit.After=local-fs.target stutter-validation-runner.service",
            "Unit.Requires=stutter-validation-runner.service",
            "Unit.Before=multi-user.target",
            "Unit.ConditionPathExists=/var/lib/stutter-validation/current/authorization.json",
            "Service.Type=oneshot",
            "Service.ExecStart=/var/lib/stutter-validation/bin/stutter-validation-runner resume --all --wait-for-runner 120",
            "Service.RemainAfterExit=no",
            "Service.KillMode=process",
            "Install.WantedBy=multi-user.target",
        ],
    ),
    (
        "stutter-validation-runner.service",
        &[
            "Unit.After=local-fs.target",
            "Unit.ConditionPathExists=/var/lib/stutter-validation/current/authorization.json",
            "Service.Type=simple",
            "Service.ExecStart=/var/lib/stutter-validation/bin/stutter-validation-runner serve --authorization /var/lib/stutter-validation/current/authorization.json --state-dir /var/lib/stutter-validation/current",
            "Service.RuntimeDirectory=stutter-validation",
            "Service.RuntimeDirectoryMode=0755",
            "Service.StateDirectory=stutter-validation",
            "Service.StateDirectoryMode=0700",
            "Service.Restart=on-failure",
            "Service.RestrictAddressFamilies=AF_UNIX",
            "Service.PrivateTmp=true",
            "Service.ProtectHome=read-only",
            "Service.ProtectSystem=full",
            "Service.NoNewPrivileges=false",
            "Service.CapabilityBoundingSet=CAP_SETUID CAP_SETGID CAP_SETPCAP CAP_BPF CAP_PERFMON CAP_SYS_RESOURCE CAP_SYS_NICE CAP_SYS_BOOT CAP_SYS_PTRACE CAP_CHOWN CAP_DAC_OVERRIDE CAP_DAC_READ_SEARCH",
            "Service.AmbientCapabilities=",
            "Service.LockPersonality=true",
            "Service.RestrictRealtime=false",
            "Install.WantedBy=multi-user.target",
        ],
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn packaged(name: &str) -> (String, &'static [&'static str]) {
        let systemd = Path::new(env!("CARGO_MANIFEST_DIR")).join("../packaging/systemd");
        let (_, expected) = UNITS.iter().find(|(unit, _)| *unit == name).unwrap();
        (
            std::fs::read_to_string(systemd.join(name)).unwrap(),
            expected,
        )
    }

    #[test]
    fn every_packaged_systemd_unit_is_pinned() {
        let systemd = Path::new(env!("CARGO_MANIFEST_DIR")).join("../packaging/systemd");
        check_packaged_units(&systemd).unwrap();
        let shipped: BTreeSet<String> = std::fs::read_dir(&systemd)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        let pinned: BTreeSet<String> = UNITS.iter().map(|(name, _)| (*name).to_owned()).collect();
        assert_eq!(shipped, pinned);
    }

    #[test]
    fn any_altered_removed_or_added_directive_fails() {
        let (unit, expected) = packaged("stutter-autotune-observe.service");
        assert!(unit.contains("--mode"));
        let altered = unit.replacen("--mode", "--allow-medium-risk --mode", 1);
        assert!(check_unit("stutter-autotune-observe.service", &altered, expected).is_err());
        for (name, _) in UNITS {
            let (unit, expected) = packaged(name);
            let lines: Vec<&str> = unit.lines().collect();
            for (index, line) in lines.iter().enumerate() {
                let behaviour = line.contains('=')
                    && !line.starts_with(['#', ' ', 'D'])
                    && !line.starts_with("ExecStart=/bin/sh")
                    && expected
                        .iter()
                        .any(|pin| pin.ends_with(&format!(".{line}")));
                if !behaviour {
                    continue;
                }
                let mut removed = lines.clone();
                removed.remove(index);
                assert!(
                    check_unit(name, &removed.join("\n"), expected).is_err(),
                    "{name}: {line}"
                );
                let mut altered = lines.clone();
                let changed = format!("{line}x");
                altered[index] = &changed;
                assert!(
                    check_unit(name, &altered.join("\n"), expected).is_err(),
                    "{name}: {line}"
                );
            }
            let added = unit.replace(
                "[Service]",
                "[Service]\nCapabilityBoundingSet=CAP_SYS_ADMIN",
            );
            assert!(check_unit(name, &added, expected).is_err(), "{name}");
        }
    }

    #[test]
    fn an_extra_capability_or_a_restore_hook_beside_a_live_process_fails() {
        let (worker, expected) = packaged("stutter-privileged-worker@.service");
        let wider = worker.replace(
            "CAP_SYS_NICE CAP_SYS_PTRACE",
            "CAP_SYS_NICE CAP_SYS_ADMIN CAP_SYS_PTRACE",
        );
        assert_ne!(wider, worker);
        assert!(check_unit("worker", &wider, expected).is_err());
        let (agent, expected) = packaged("stutter-agent.service");
        let live = agent.replace("ExecStopPost=", "ExecStop=");
        assert_ne!(live, agent);
        assert!(check_unit("agent", &live, expected).is_err());
    }
}
