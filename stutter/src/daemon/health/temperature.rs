//! CPU and GPU temperature ceilings read from thermal zones and hwmon.

use std::path::Path;

use super::{MAX_HEALTH_PROBE_ENTRIES, SystemHealthInputs, read_trimmed};

/// Drivers that report the processor's own temperature.
const MANDATORY_CPU_CHIPS: [&str; 3] = ["coretemp", "k10temp", "zenpower"];

pub(super) fn read(sys_root: &Path, inputs: &mut SystemHealthInputs) {
    read_thermal_zones(&sys_root.join("class/thermal"), inputs);
    read_hwmon(&sys_root.join("class/hwmon"), inputs);
}

fn read_thermal_zones(root: &Path, inputs: &mut SystemHealthInputs) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };

    for entry in entries.take(MAX_HEALTH_PROBE_ENTRIES).flatten() {
        let path = entry.path();
        let Some(temp) = read_trimmed(&path.join("temp")).and_then(|value| value.parse().ok())
        else {
            continue;
        };
        let label = read_trimmed(&path.join("type"))
            .unwrap_or_default()
            .to_ascii_lowercase();
        if label.contains("gpu") {
            update_max(&mut inputs.max_gpu_temp_millidegrees, temp);
        } else {
            update_max(&mut inputs.max_cpu_temp_millidegrees, temp);
        }
    }
}

fn read_hwmon(root: &Path, inputs: &mut SystemHealthInputs) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let chip_name = read_trimmed(&path.join("name"))
            .unwrap_or_default()
            .to_ascii_lowercase();
        let is_gpu = chip_name.contains("gpu")
            || chip_name.contains("nvidia")
            || chip_name.contains("nouveau");
        let Ok(files) = std::fs::read_dir(&path) else {
            continue;
        };
        for file in files.take(MAX_HEALTH_PROBE_ENTRIES).flatten() {
            let path = file.path();
            let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !file_name.starts_with("temp") || !file_name.ends_with("_input") {
                continue;
            }
            let Some(temp) = read_trimmed(&path).and_then(|value| value.parse().ok()) else {
                // A hot channel must not vanish because a cooler one on the same guard still reads.
                if is_gpu || MANDATORY_CPU_CHIPS.contains(&chip_name.as_str()) {
                    inputs.probe_errors.push(format!(
                        "temperature_channel_unreadable:{chip_name}:{file_name}"
                    ));
                }
                continue;
            };
            if is_gpu {
                update_max(&mut inputs.max_gpu_temp_millidegrees, temp);
            } else {
                update_max(&mut inputs.max_cpu_temp_millidegrees, temp);
            }
        }
    }
}

fn update_max(slot: &mut Option<i64>, value: i64) {
    *slot = Some(slot.map_or(value, |current| current.max(value)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_processor_or_gpu_channel_is_a_probe_error_and_another_chips_is_not() {
        let root = std::env::temp_dir().join(format!(
            "stutter-temperature-{}",
            crate::audit::unix_nanos_now()
        ));
        for (dir, chip, second) in [
            ("hwmon0", "coretemp", "not a number"),
            ("hwmon1", "iwlwifi_1", "not a number"),
            ("hwmon2", "amdgpu", "not a number"),
        ] {
            let chip_dir = root.join("class/hwmon").join(dir);
            std::fs::create_dir_all(&chip_dir).unwrap();
            std::fs::write(chip_dir.join("name"), chip).unwrap();
            std::fs::write(chip_dir.join("temp1_input"), "50000\n").unwrap();
            std::fs::write(chip_dir.join("temp2_input"), second).unwrap();
        }

        let mut inputs = SystemHealthInputs::default();
        read(&root, &mut inputs);
        std::fs::remove_dir_all(root).ok();

        inputs.probe_errors.sort();
        assert_eq!(
            inputs.probe_errors,
            vec![
                "temperature_channel_unreadable:amdgpu:temp2_input".to_owned(),
                "temperature_channel_unreadable:coretemp:temp2_input".to_owned(),
            ]
        );
        assert_eq!(inputs.max_cpu_temp_millidegrees, Some(50_000));
    }
}
