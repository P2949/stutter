//! Which GPU the target is actually rendering on (PLAN K-09), read from the DRM accounting of its open descriptors.

use std::{collections::BTreeSet, fs, path::Path};

/// Processes followed below the named ones.
const MAX_PROCESSES: usize = 512;

/// The `cardN` of the one GPU that the named processes and their children have spent engine time on. `None` when
/// that is no device or more than one: a card is never chosen between two.
pub(crate) fn card_used_by(proc_root: &Path, drm_class: &Path, roots: &[u32]) -> Option<String> {
    let mut queue = roots.to_vec();
    let mut seen = BTreeSet::new();
    let mut devices = BTreeSet::new();
    while let Some(pid) = queue.pop() {
        if seen.len() >= MAX_PROCESSES || !seen.insert(pid) {
            continue;
        }
        let process = proc_root.join(pid.to_string());
        for task in fs::read_dir(process.join("task"))
            .into_iter()
            .flatten()
            .flatten()
        {
            if let Ok(children) = fs::read_to_string(task.path().join("children")) {
                queue.extend(
                    children
                        .split_whitespace()
                        .filter_map(|child| child.parse::<u32>().ok()),
                );
            }
        }
        for descriptor in fs::read_dir(process.join("fdinfo"))
            .into_iter()
            .flatten()
            .flatten()
        {
            if let Ok(info) = fs::read_to_string(descriptor.path()) {
                devices.extend(rendering_device(&info).map(str::to_owned));
            }
        }
    }
    let mut devices = devices.into_iter();
    let (Some(device), None) = (devices.next(), devices.next()) else {
        return None;
    };
    card_of_device(drm_class, &device)
}

/// The PCI address a descriptor has spent engine time on; a device merely opened to enumerate it shows none.
fn rendering_device(fdinfo: &str) -> Option<&str> {
    let busy = fdinfo.lines().any(|line| {
        line.starts_with("drm-engine-")
            && !line.starts_with("drm-engine-capacity-")
            && line
                .split_whitespace()
                .nth(1)
                .and_then(|value| value.parse::<u64>().ok())
                .is_some_and(|nanos| nanos > 0)
    });
    let device = fdinfo
        .lines()
        .find_map(|line| line.strip_prefix("drm-pdev:"))?;
    busy.then(|| device.trim())
}

fn card_of_device(drm_class: &Path, device: &str) -> Option<String> {
    fs::read_dir(drm_class).ok()?.flatten().find_map(|entry| {
        let name = entry.file_name().into_string().ok()?;
        let number = name.strip_prefix("card")?;
        if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let resolved = fs::canonicalize(entry.path().join("device")).ok()?;
        (resolved.file_name()?.to_str()? == device).then_some(name)
    })
}

/// How many `cardN` devices the DRM class holds; connectors are not cards.
pub(crate) fn drm_card_count(drm_class: &Path) -> usize {
    fs::read_dir(drm_class).map_or(0, |entries| {
        entries
            .flatten()
            .filter(|entry| {
                let name = entry.file_name();
                name.to_str()
                    .and_then(|name| name.strip_prefix("card"))
                    .is_some_and(|number| {
                        !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
                    })
            })
            .count()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptor(root: &Path, pid: u32, fd: u32, device: &str, nanos: u64) {
        let dir = root.join(format!("proc/{pid}/fdinfo"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(fd.to_string()),
            format!(
                "pos:\t0\ndrm-driver:\tamdgpu\ndrm-pdev:\t{device}\ndrm-engine-gfx:\t{nanos} ns\n"
            ),
        )
        .unwrap();
    }

    #[test]
    fn the_card_is_the_one_the_targets_tree_renders_on_and_never_one_of_two() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let (first, second) = ("0000:03:00.0", "0000:0a:00.0");
        for (card, device) in [("card0", first), ("card1", second)] {
            let target = root.join("pci").join(device);
            fs::create_dir_all(&target).unwrap();
            fs::create_dir_all(root.join("drm").join(card)).unwrap();
            std::os::unix::fs::symlink(&target, root.join("drm").join(card).join("device"))
                .unwrap();
        }
        fs::create_dir_all(root.join("drm/card1-DP-1")).unwrap();
        let used = |pids: &[u32]| card_used_by(&root.join("proc"), &root.join("drm"), pids);

        // A launcher whose child renders on the second card while merely holding the first open.
        fs::create_dir_all(root.join("proc/10/task/10")).unwrap();
        fs::write(root.join("proc/10/task/10/children"), "11 ").unwrap();
        descriptor(root, 11, 3, first, 0);
        assert_eq!(used(&[10]), None);
        descriptor(root, 11, 4, second, 5_000);
        assert_eq!(used(&[10]).as_deref(), Some("card1"));
        // Engine time on both: no choice is made.
        descriptor(root, 11, 3, first, 1);
        assert_eq!(used(&[10]), None);
        assert_eq!(used(&[999]), None);
        assert_eq!(drm_card_count(&root.join("drm")), 2);
    }
}
