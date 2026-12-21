//! Descriptor-relative creation for campaign output written by the privileged runner.
//!
//! Campaign directories are owned by the campaign user and may be changed concurrently. Never
//! follow a path component, test existence by pathname, or reopen a created file by pathname.
use std::{
    ffi::CString,
    fs::File,
    io::{self, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{FileTypeExt, MetadataExt},
        },
    },
    path::{Component, Path},
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

fn name_cstring(name: &std::ffi::OsStr) -> io::Result<CString> {
    CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path component contains NUL"))
}

fn open_directory_at(parent: &File, name: &CString) -> io::Result<File> {
    // SAFETY: parent is an open directory fd and name is NUL terminated. The returned descriptor
    // is owned by this scope and is converted to File exactly once below.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a fresh descriptor owned by this function.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn open_directory_path(path: &Path) -> io::Result<File> {
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "campaign base path is not absolute",
        ));
    }
    let mut directory = File::open("/")?;
    for component in path.components() {
        match component {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(name) => {
                directory = open_directory_at(&directory, &name_cstring(name)?)?;
            }
            Component::ParentDir | Component::Prefix(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "campaign base path contains a non-normal component",
                ));
            }
        }
    }
    Ok(directory)
}

fn open_new_file_at(directory: &File, name: &CString, mode: u32) -> io::Result<File> {
    // SAFETY: directory is an open directory fd and name is one NUL-terminated child name.
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            mode,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a fresh descriptor owned by this function.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Create an absolute directory path component by component without following symlinks.
pub(crate) fn prepare_absolute_directory(
    path: &Path,
    owner: Option<(u32, u32)>,
    mode: u32,
) -> io::Result<()> {
    let mut directory = File::open("/")?;
    for component in path.components() {
        match component {
            Component::RootDir | Component::CurDir => continue,
            Component::Normal(name) => {
                let name = name_cstring(name)?;
                // SAFETY: directory is pinned and name is a single normal path component.
                let result = unsafe { libc::mkdirat(directory.as_raw_fd(), name.as_ptr(), mode) };
                let created = if result == 0 {
                    true
                } else {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::AlreadyExists {
                        return Err(error);
                    }
                    false
                };
                let child = open_directory_at(&directory, &name)?;
                if created {
                    if let Some((uid, gid)) = owner {
                        // SAFETY: child is the newly created directory descriptor.
                        if unsafe { libc::fchown(child.as_raw_fd(), uid, gid) } < 0 {
                            return Err(io::Error::last_os_error());
                        }
                    }
                    // SAFETY: child is the newly created directory descriptor.
                    if unsafe { libc::fchmod(child.as_raw_fd(), mode) } < 0 {
                        return Err(io::Error::last_os_error());
                    }
                } else if let Some((uid, _)) = owner {
                    let metadata = child.metadata()?;
                    // A sticky root-owned temporary directory is safe as a traversal ancestor:
                    // each child is opened relative to its pinned descriptor and the owned leaf
                    // is still checked. This keeps private test roots under /tmp usable.
                    let sticky_root = metadata.uid() == 0 && metadata.mode() & 0o1000 != 0;
                    if !sticky_root && (metadata.uid() != uid || metadata.mode() & 0o022 != 0) {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "existing directory has unsafe owner or mode",
                        ));
                    }
                }
                directory = child;
            }
            Component::ParentDir | Component::Prefix(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "directory path contains a non-normal component",
                ));
            }
        }
    }
    Ok(())
}

/// Prepare the parent of a privileged Unix socket and retire only an owned stale socket.
/// Privileged socket parents must be owned by root and not writable by the campaign user.
pub fn prepare_socket_parent(path: &Path, socket_owner_uid: u32) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "socket path has no parent"))?;
    let owner = if crate::sys::effective_uid() == 0 {
        Some((0, 0))
    } else {
        None
    };
    prepare_absolute_directory(parent, owner, 0o755)?;
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(metadata) if metadata.file_type().is_socket() && metadata.uid() == socket_owner_uid => {
            match std::os::unix::net::UnixStream::connect(path) {
                Ok(_) => Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    "socket path already has a listening owner",
                )),
                Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
                    remove_owned_socket(path, socket_owner_uid)
                }
                Err(error) => Err(error),
            }
        }
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "socket path contains a non-socket entry",
        )),
    }
}

/// Remove a stale endpoint only when the entry is still a socket with the expected owner.
/// The caller must first establish that the parent is protected from untrusted replacement.
pub(crate) fn remove_owned_socket(path: &Path, expected_uid: u32) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(metadata) if metadata.file_type().is_socket() && metadata.uid() == expected_uid => {
            std::fs::remove_file(path)
        }
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing to remove a replaced or foreign socket entry",
        )),
    }
}

/// Set the mode, and when given the owner, of the socket at `path` through one descriptor opened without following a
/// link, so a replacement of the name between the check and the change cannot redirect either to another file.
pub(crate) fn restrict_socket(path: &Path, mode: u32, owner: Option<(u32, u32)>) -> io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let pinned = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    if !pinned.metadata()?.file_type().is_socket() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing to change a replaced or foreign socket entry",
        ));
    }
    // The descriptor's own link names the pinned inode, never whatever the path names now.
    let through = std::path::PathBuf::from(format!("/proc/self/fd/{}", pinned.as_raw_fd()));
    std::fs::set_permissions(&through, std::fs::Permissions::from_mode(mode))?;
    if let Some((uid, gid)) = owner {
        std::os::unix::fs::chown(&through, Some(uid), Some(gid))?;
    }
    Ok(())
}

/// Atomically replace one file through its pinned parent directory, without following a parent
/// or temporary-file symlink.
pub(crate) fn atomic_write(
    path: &Path,
    bytes: &[u8],
    mode: u32,
    owner: Option<(u32, u32)>,
) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "atomic output has no parent")
    })?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "atomic output has no name"))?;
    let directory = open_directory_path(parent)?;
    validate_campaign_base(&directory, owner)?;
    let name = name_cstring(name)?;
    let mut file = None;
    let mut temp = None;
    for _ in 0..32 {
        let candidate = CString::new(format!(
            ".stutter-tmp-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ))
        .map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "generated temp name has a NUL")
        })?;
        match open_new_file_at(&directory, &candidate, 0o600) {
            Ok(created) => {
                file = Some(created);
                temp = Some(candidate);
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    let (mut file, temp) = file.zip(temp).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            "cannot allocate atomic temp file",
        )
    })?;
    let write_result = (|| {
        if let Some((uid, gid)) = owner {
            // SAFETY: file is an open descriptor for the new temporary file.
            if unsafe { libc::fchown(file.as_raw_fd(), uid, gid) } < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        // SAFETY: file is an open descriptor for the new temporary file.
        if unsafe { libc::fchmod(file.as_raw_fd(), mode) } < 0 {
            return Err(io::Error::last_os_error());
        }
        file.write_all(bytes)?;
        file.sync_all()
    })();
    if let Err(error) = write_result {
        drop(file);
        // SAFETY: this removes only the unique temporary file created above.
        unsafe { libc::unlinkat(directory.as_raw_fd(), temp.as_ptr(), 0) };
        let _ = directory.sync_all();
        return Err(error);
    }
    drop(file);
    // SAFETY: directory is pinned and both names are single child names. renameat replaces an
    // existing final symlink itself without following it.
    if unsafe {
        libc::renameat(
            directory.as_raw_fd(),
            temp.as_ptr(),
            directory.as_raw_fd(),
            name.as_ptr(),
        )
    } < 0
    {
        let error = io::Error::last_os_error();
        // SAFETY: this removes only the unique temporary file created above.
        unsafe { libc::unlinkat(directory.as_raw_fd(), temp.as_ptr(), 0) };
        let _ = directory.sync_all();
        return Err(error);
    }
    directory.sync_all()
}

/// Atomically replace one symlink through its pinned parent without following an existing link.
pub(crate) fn atomic_symlink(target: &Path, link: &Path) -> io::Result<()> {
    let parent = link.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "symlink destination has no parent",
        )
    })?;
    let name = name_cstring(link.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "symlink destination has no name",
        )
    })?)?;
    let directory = open_directory_path(parent)?;
    validate_campaign_base(&directory, Some((crate::sys::effective_uid(), 0)))?;
    let temp = CString::new(format!(
        ".stutter-link-{}-{}",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
    ))
    .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "generated link name has a NUL"))?;
    let target = CString::new(target.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "symlink target contains NUL"))?;
    // SAFETY: directory is pinned and both names are NUL-terminated.
    if unsafe { libc::symlinkat(target.as_ptr(), directory.as_raw_fd(), temp.as_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: renameat replaces the link entry itself and cannot follow the destination symlink.
    if unsafe {
        libc::renameat(
            directory.as_raw_fd(),
            temp.as_ptr(),
            directory.as_raw_fd(),
            name.as_ptr(),
        )
    } < 0
    {
        // SAFETY: unlinkat removes only the generated temporary child name.
        unsafe { libc::unlinkat(directory.as_raw_fd(), temp.as_ptr(), 0) };
        return Err(io::Error::last_os_error());
    }
    directory.sync_all()
}

/// Append and sync bytes to one protected regular file without following its path entry.
pub(crate) fn append_file(
    path: &Path,
    bytes: &[u8],
    mode: u32,
    owner: Option<(u32, u32)>,
) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "append destination has no parent",
        )
    })?;
    let name = name_cstring(path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "append destination has no name",
        )
    })?)?;
    let directory = open_directory_path(parent)?;
    validate_campaign_base(&directory, owner)?;
    // SAFETY: directory is pinned and name is one child component.
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            mode,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a fresh descriptor owned by this scope.
    let mut file = unsafe { File::from_raw_fd(fd) };
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || owner.is_some_and(|(uid, _)| metadata.uid() != uid)
        || metadata.mode() & 0o022 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "append destination has unsafe type, owner, or mode",
        ));
    }
    if metadata.len() == 0 {
        if let Some((uid, gid)) = owner {
            // SAFETY: file is an open descriptor for the protected journal.
            if unsafe { libc::fchown(file.as_raw_fd(), uid, gid) } < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        // SAFETY: file is an open descriptor for the protected journal.
        if unsafe { libc::fchmod(file.as_raw_fd(), mode) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    file.write_all(bytes)?;
    file.sync_all()?;
    directory.sync_all()
}

fn open_existing_beneath(base: &File, relative: &Path) -> io::Result<File> {
    let mut directory = base.try_clone()?;
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "campaign output path contains a non-normal component",
            ));
        };
        directory = open_directory_at(&directory, &name_cstring(name)?)?;
    }
    Ok(directory)
}

fn validate_campaign_base(directory: &File, owner: Option<(u32, u32)>) -> io::Result<()> {
    let metadata = directory.metadata()?;
    if !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            "campaign base is not a directory",
        ));
    }
    if let Some((uid, _)) = owner
        && metadata.uid() != uid
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "campaign base is not owned by the authorized user",
        ));
    }
    if metadata.mode() & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "campaign base is group or world writable",
        ));
    }
    Ok(())
}

fn validate_owned_directory(directory: &File, owner: Option<(u32, u32)>) -> io::Result<()> {
    let Some((uid, _)) = owner else {
        return Ok(());
    };
    let metadata = directory.metadata()?;
    if metadata.uid() != uid || metadata.mode() & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "campaign output directory has unsafe owner or mode",
        ));
    }
    Ok(())
}

/// Create each normal directory component below `base`, keeping each opened directory pinned.
pub(crate) fn prepare_directory(
    base: &Path,
    relative: &Path,
    owner: Option<(u32, u32)>,
) -> io::Result<()> {
    if relative.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "campaign output path must be relative",
        ));
    }
    let mut directory = open_directory_path(base)?;
    validate_campaign_base(&directory, owner)?;
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "campaign output path contains a non-normal component",
            ));
        };
        let name = name_cstring(name)?;
        // SAFETY: directory is an open directory fd and name is NUL terminated.
        let result = unsafe { libc::mkdirat(directory.as_raw_fd(), name.as_ptr(), 0o750) };
        let created = if result == 0 {
            true
        } else {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::AlreadyExists {
                return Err(error);
            }
            false
        };
        let child = open_directory_at(&directory, &name)?;
        if created {
            if let Some((uid, gid)) = owner {
                // SAFETY: child is an open descriptor for the directory created above.
                if unsafe { libc::fchown(child.as_raw_fd(), uid, gid) } < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            // SAFETY: child is an open descriptor for the directory created above.
            if unsafe { libc::fchmod(child.as_raw_fd(), 0o750) } < 0 {
                return Err(io::Error::last_os_error());
            }
        } else {
            validate_owned_directory(&child, owner)?;
        }
        directory = child;
    }
    Ok(())
}

/// Create a new regular log file below `base` without following or replacing an existing entry.
pub(crate) fn create_exclusive_file(
    base: &Path,
    relative: &Path,
    owner: Option<(u32, u32)>,
) -> io::Result<File> {
    if relative.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "campaign file path must be relative",
        ));
    }
    let name = relative.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "campaign file path has no name",
        )
    })?;
    if !matches!(
        relative.components().next_back(),
        Some(Component::Normal(_))
    ) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "campaign file path has a non-normal name",
        ));
    }
    let parent = relative.parent().unwrap_or_else(|| Path::new(""));
    let base_directory = open_directory_path(base)?;
    validate_campaign_base(&base_directory, owner)?;
    let directory = open_existing_beneath(&base_directory, parent)?;
    validate_owned_directory(&directory, owner)?;
    let name = name_cstring(name)?;
    // SAFETY: directory is an open directory fd; openat is constrained to one normal child name.
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a fresh descriptor owned by this function.
    let file = unsafe { File::from_raw_fd(fd) };
    if let Some((uid, gid)) = owner {
        // SAFETY: file is an open descriptor for the new file created above.
        if unsafe { libc::fchown(file.as_raw_fd(), uid, gid) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    // SAFETY: file is an open descriptor for the new file created above.
    if unsafe { libc::fchmod(file.as_raw_fd(), 0o600) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(file)
}

#[cfg(test)]
#[path = "secure_output_tests.rs"]
mod tests;
