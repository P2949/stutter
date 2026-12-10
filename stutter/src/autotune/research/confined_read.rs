//! Reading a file that lives inside a directory a game writes to. A Wine prefix holds symlinks the game may create or
//! replace (some point into the player's real home), so a path below it is walked one component at a time without
//! following any, only a regular file is accepted, and the read is bounded before it starts.

use std::{
    fs::File,
    io::{self, Read},
    os::fd::AsFd,
    path::{Component, Path},
};

/// Open the regular file `relative` below `root`. No component of either may be a symlink.
pub(crate) fn open_regular(root: &Path, relative: &str) -> io::Result<File> {
    let refused = || io::Error::new(io::ErrorKind::InvalidInput, "not a confined regular file");
    let mut names = Vec::new();
    for component in Path::new(relative).components() {
        match component {
            Component::Normal(name) => names.push(name.to_str().ok_or_else(refused)?),
            _ => return Err(refused()),
        }
    }
    let last = names.pop().ok_or_else(refused)?;
    let mut directory = File::from(crate::syscall::open_dir_no_symlinks(root)?);
    for name in names {
        directory = File::from(crate::syscall::openat_dir_nofollow(
            directory.as_fd(),
            name,
        )?);
    }
    let file = crate::syscall::openat_nofollow(directory.as_fd(), last)?;
    if !file.metadata()?.is_file() {
        return Err(refused());
    }
    Ok(file)
}

/// The whole of that file, refused when it is larger than `limit` bytes.
pub(crate) fn read_regular(root: &Path, relative: &str, limit: u64) -> anyhow::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    open_regular(root, relative)?
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(
        u64::try_from(bytes.len()).is_ok_and(|length| length <= limit),
        "file is too large"
    );
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_regular_file_reached_without_any_link_is_read() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().join("prefix");
        std::fs::create_dir_all(root.join("pfx/AppData")).unwrap();
        std::fs::write(root.join("pfx/AppData/settings.json"), b"1234").unwrap();
        assert_eq!(
            read_regular(&root, "pfx/AppData/settings.json", 4).unwrap(),
            b"1234"
        );
        assert!(read_regular(&root, "pfx/AppData/settings.json", 3).is_err());
        assert!(read_regular(&root, "pfx/AppData", 64).is_err());
        assert!(read_regular(&root, "../prefix/pfx/AppData/settings.json", 64).is_err());
        assert!(read_regular(&root, "pfx/AppData/missing.json", 64).is_err());

        // The player's own file behind a linked directory, or a linked file, is never read.
        let player = temp.path().join("player");
        std::fs::create_dir(&player).unwrap();
        std::fs::write(player.join("settings.json"), b"real").unwrap();
        std::os::unix::fs::symlink(&player, root.join("pfx/linked")).unwrap();
        std::os::unix::fs::symlink(
            player.join("settings.json"),
            root.join("pfx/AppData/link.json"),
        )
        .unwrap();
        assert!(read_regular(&root, "pfx/linked/settings.json", 64).is_err());
        assert!(read_regular(&root, "pfx/AppData/link.json", 64).is_err());
    }
}
