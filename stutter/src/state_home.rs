//! Where this user's durable state lives. Unit tests get a home of their own, so no test can read or write the state of
//! the person running them.

use std::path::PathBuf;

/// `$HOME`, or the account's home directory without one. Always absolute: a journal placed
/// relative to the working directory would be lost to the next process.
#[cfg(not(test))]
pub(crate) fn state_home() -> PathBuf {
    std::env::home_dir()
        .filter(|home| home.is_absolute())
        .unwrap_or_else(|| PathBuf::from("/var/lib/stutter"))
}

#[cfg(test)]
pub(crate) fn state_home() -> PathBuf {
    std::env::temp_dir().join(format!("stutter-test-home-{}", std::process::id()))
}
