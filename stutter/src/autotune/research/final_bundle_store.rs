//! Writing a final bundle: its identity is its content, and the campaign evidence cap is asked before anything is written.

use std::fs::File;

use serde_json::Value;

use super::{super::report_store::write_new, build, feature};

/// Write the bundle under `dir` as `bundle-<first 16 hex of its manifest digest>/`: the identity of a
/// bundle is its content, so a repeated identical verification finds every file already there and
/// compares it byte for byte (a mismatch is refused, never accepted as stale output), and a changed
/// verification result is a new bundle beside the old one, which is never overwritten.
#[cfg(test)]
pub fn write(dir: &File, report: &Value, response: &Value) -> anyhow::Result<String> {
    write_within(dir, report, response, &|_| Ok(()))
}

/// As `write`, but `room` is asked, before anything is written, whether the files not yet on disk fit in the
/// campaign's evidence cap. The redacted copy is written beside the bundle, so both are asked for.
pub fn write_within(
    dir: &File,
    report: &Value,
    response: &Value,
    room: &dyn Fn(u64) -> anyhow::Result<()>,
) -> anyhow::Result<String> {
    use std::os::fd::AsFd;
    super::semantics::verdict(&response["verdict"])
        .map_err(|reason| anyhow::anyhow!("{reason}"))?;
    super::semantics::studies(response).map_err(|reason| anyhow::anyhow!("{reason}"))?;
    let files = build(report, response);
    let manifest = files
        .last()
        .map(|(_, bytes)| bytes.as_slice())
        .unwrap_or(&[]);
    let name = format!("bundle-{}", &stutter_core::hash::sha256_hex(manifest)[..16]);
    let unwritten: u64 = files
        .iter()
        .filter(|(file, _)| {
            let bundle = crate::syscall::openat_dir_nofollow(dir.as_fd(), &name).ok();
            bundle
                .is_none_or(|bundle| crate::syscall::openat_nofollow(bundle.as_fd(), file).is_err())
        })
        .map(|(_, bytes)| bytes.len() as u64)
        .sum();
    // The copy is exactly as large as the redaction of these files, not a multiple of the bundle.
    room(unwritten.saturating_add(feature::export::unwritten_bytes(dir, &files, &name)?))?;
    match crate::syscall::mkdir_private_at(dir.as_fd(), &name) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let bundle = File::from(crate::syscall::openat_dir_nofollow(dir.as_fd(), &name)?);
    let uid = crate::syscall::geteuid();
    for (file, bytes) in &files {
        // A file already there is compared, not published over: a refused publication keeps its temporary, and a
        // bundle holding anything beside its own files no longer verifies.
        match crate::syscall::openat_nofollow(bundle.as_fd(), file) {
            Ok(_) => {
                anyhow::ensure!(
                    super::super::report_store::read_private(&bundle, file, uid)? == *bytes,
                    "{name}/{file} differs from the verification it claims to record"
                );
                // A replay by an earlier build left its refused temporary here, which no verification accepts.
                super::super::atomic_recovery::remove_uncommitted_temp(
                    &bundle,
                    &format!(".{file}.tmp"),
                    file,
                    uid,
                    bytes.len() as u64,
                )?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                write_new(&bundle, file, bytes)?;
            }
            Err(error) => return Err(error.into()),
        }
    }
    feature::export::beside(dir, &files, name)
}

/// Write the bundle for a verified report and say what happened. A verdict with no durable bundle is
/// not a final one, so a failure is returned for the response to carry, not merely logged.
pub fn write_reporting(
    dir: &File,
    report: &impl serde::Serialize,
    response: &Value,
    room: &dyn Fn(u64) -> anyhow::Result<()>,
) -> Result<String, String> {
    let report = serde_json::to_value(report).map_err(|error| format!("{error:#}"))?;
    write_within(dir, &report, response, room).map_err(|error| {
        log::warn!("final bundle not written: {error:#}");
        format!("{error:#}")
    })
}
