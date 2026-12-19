//! Reading a small operator-supplied file: a regular file of bounded size, opened without ever
//! waiting on a writer and without following a link.

use std::{fs::OpenOptions, io::Read, os::unix::fs::OpenOptionsExt, path::Path};

/// A path an operator names for durable research state: absolute and without `..`, so what it
/// means does not depend on the working directory or on a link-free walk.
pub(crate) fn require_plain_absolute(path: &Path, what: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        path.is_absolute()
            && !path
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir)),
        "{what} must be an absolute path without `..`: {}",
        path.display()
    );
    Ok(())
}

/// The contents of the regular file at `path`, which may be at most `max` bytes. A named pipe
/// would block an ordinary open until something wrote to it, and a link could point anywhere:
/// neither is read.
pub(crate) fn read_bounded(path: &Path, max: u64) -> anyhow::Result<Vec<u8>> {
    read_with(path, max, libc::O_NOFOLLOW)
}

/// As `read_bounded`, but a link to a regular file is followed: for the directories a package
/// manager fills with links into its store. What it ends up reading must still be a bounded
/// regular file, and opening it never waits.
pub(crate) fn read_bounded_following_links(path: &Path, max: u64) -> anyhow::Result<Vec<u8>> {
    read_with(path, max, 0)
}

fn read_with(path: &Path, max: u64, extra_flags: i32) -> anyhow::Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | extra_flags)
        .open(path)?;
    let meta = file.metadata()?;
    anyhow::ensure!(
        meta.is_file() && meta.len() <= max,
        "{} must be a regular file of at most {max} bytes",
        path.display()
    );
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() as u64 <= max,
        "{} grew past {max} bytes",
        path.display()
    );
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_at_the_bound_is_read_and_one_over_it_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().join("at");
        std::fs::write(&at, vec![b' '; 64]).unwrap();
        assert_eq!(read_bounded(&at, 64).unwrap().len(), 64);
        let over = dir.path().join("over");
        std::fs::write(&over, vec![b' '; 65]).unwrap();
        assert!(read_bounded(&over, 64).is_err());
    }

    #[test]
    fn a_pipe_a_link_and_a_directory_are_refused_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "x").unwrap();
        let fifo = dir.path().join("fifo");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success());
        assert!(read_bounded(&fifo, 64).is_err());
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(read_bounded(&link, 64).is_err());
        assert_eq!(read_bounded_following_links(&link, 64).unwrap(), b"x");
        assert!(read_bounded_following_links(&fifo, 64).is_err());
        assert!(read_bounded(dir.path(), 64).is_err());
    }
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn a_research_path_must_be_absolute_and_free_of_parent_steps() {
        assert!(require_plain_absolute(Path::new("/home/u/studies/one"), "x").is_ok());
        for bad in ["studies/one", "./studies", "/home/u/../v/studies", ""] {
            assert!(
                require_plain_absolute(Path::new(bad), "x").is_err(),
                "{bad}"
            );
        }
    }
}
