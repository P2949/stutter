//! The whole disk of each partition, for the program that records who queued a block request.
//!
//! `block_getrq` names the partition and the request tracepoints name the disk. A device that
//! appears after the programs are loaded is not in the map: its requests are not measured, and a
//! sector they use is not measured on any disk again, until the next load.

use std::{fs, path::Path};

use anyhow::Context;
use aya::{Ebpf, maps::HashMap as AyaHashMap};

const BLOCK_DISK_MAP: &str = "BLOCK_DISK";

/// The kernel's `dev_t`, as tracepoint records carry it, from the `major:minor` sysfs shows.
fn kernel_dev(path: &Path) -> anyhow::Result<u32> {
    let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let (major, minor) = text
        .trim()
        .split_once(':')
        .with_context(|| format!("no major:minor in {}", path.display()))?;
    let (major, minor): (u32, u32) = (major.parse()?, minor.parse()?);
    anyhow::ensure!(
        major < (1 << 12) && minor < (1 << 20),
        "device number out of range in {}",
        path.display()
    );
    Ok((major << 20) | minor)
}

/// `(partition, disk)` for every partition listed under `class_block`. A partition's directory is
/// inside its disk's.
pub(crate) fn partition_disks(class_block: &Path) -> anyhow::Result<Vec<(u32, u32)>> {
    let mut pairs = Vec::new();
    for entry in
        fs::read_dir(class_block).with_context(|| format!("listing {}", class_block.display()))?
    {
        let device = entry?.path();
        if !device.join("partition").try_exists()? {
            continue;
        }
        let device = fs::canonicalize(&device)?;
        let disk = device
            .parent()
            .with_context(|| format!("no disk above {}", device.display()))?;
        pairs.push((
            kernel_dev(&device.join("dev"))?,
            kernel_dev(&disk.join("dev"))?,
        ));
    }
    pairs.sort_unstable();
    Ok(pairs)
}

/// Every device listed under `class_block` that is not a partition, as its own disk.
pub(crate) fn whole_disks(class_block: &Path) -> anyhow::Result<Vec<(u32, u32)>> {
    let mut pairs = Vec::new();
    for entry in
        fs::read_dir(class_block).with_context(|| format!("listing {}", class_block.display()))?
    {
        let device = entry?.path();
        // A hidden device, such as one path of a multipath disk, has no number and takes no requests of its own.
        if !device.join("partition").try_exists()? && device.join("dev").try_exists()? {
            let dev = kernel_dev(&device.join("dev"))?;
            pairs.push((dev, dev));
        }
    }
    pairs.sort_unstable();
    Ok(pairs)
}

pub(crate) fn fill_partition_disks(ebpf: &mut Ebpf, class_block: &Path) -> anyhow::Result<()> {
    let mut pairs = partition_disks(class_block)?;
    pairs.extend(whole_disks(class_block)?);
    let mut map: AyaHashMap<_, u32, u32> = AyaHashMap::try_from(
        ebpf.map_mut(BLOCK_DISK_MAP)
            .context("eBPF load failed: BLOCK_DISK map not found")?,
    )
    .context("eBPF load failed: BLOCK_DISK map init")?;
    for (partition, disk) in pairs {
        map.insert(partition, disk, 0)
            .context("eBPF load failed: recording a partition's disk")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    fn device(dir: &Path, dev: &str, partition: bool) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("dev"), format!("{dev}\n")).unwrap();
        if partition {
            fs::write(dir.join("partition"), "1\n").unwrap();
        }
    }

    #[test]
    fn partitions_map_to_the_disk_their_directory_is_in() {
        let root = tempfile::tempdir().unwrap();
        let (devices, class) = (root.path().join("devices"), root.path().join("class"));
        fs::create_dir_all(&class).unwrap();
        for (path, dev, partition) in [
            ("sda", "8:0", false),
            ("sda/sda1", "8:1", true),
            ("nvme0n1", "259:0", false),
            ("nvme0n1/nvme0n1p2", "259:5", true),
        ] {
            let directory = devices.join(path);
            device(&directory, dev, partition);
            symlink(&directory, class.join(directory.file_name().unwrap())).unwrap();
        }

        assert_eq!(
            partition_disks(&class).unwrap(),
            vec![((8 << 20) | 1, 8 << 20), ((259 << 20) | 5, 259 << 20)]
        );

        let hidden = devices.join("nvme0c0n1");
        fs::create_dir_all(&hidden).unwrap();
        symlink(&hidden, class.join("nvme0c0n1")).unwrap();
        assert_eq!(
            whole_disks(&class).unwrap(),
            vec![(8 << 20, 8 << 20), (259 << 20, 259 << 20)]
        );

        fs::write(devices.join("sda/dev"), "garbled\n").unwrap();
        assert!(partition_disks(&class).is_err());
    }
}
