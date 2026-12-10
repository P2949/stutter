//! Where this user's durable state lives. Unit tests get a home of their own, so no test can read or write the state of
//! the person running them.

use std::path::PathBuf;

/// `$HOME`, or the working directory without one.
#[cfg(not(test))]
pub(crate) fn state_home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("."), PathBuf::from)
}

#[cfg(test)]
pub(crate) fn state_home() -> PathBuf {
    std::env::temp_dir().join(format!("stutter-test-home-{}", std::process::id()))
}
