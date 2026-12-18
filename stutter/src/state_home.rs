//! Where this user's durable state lives. Unit tests get a home of their own, so no test can read or write the state of
//! the person running them.

use std::path::PathBuf;

/// The home to keep state in: the given one if it is absolute, else a fixed system directory. A
/// journal placed relative to the working directory would be lost to the next process.
fn absolute_home_or_system(home: Option<PathBuf>) -> PathBuf {
    home.filter(|home| home.is_absolute())
        .unwrap_or_else(|| PathBuf::from("/var/lib/stutter"))
}

/// `$HOME`, or the account's home directory without one. Always absolute.
#[cfg(not(test))]
pub(crate) fn state_home() -> PathBuf {
    absolute_home_or_system(std::env::home_dir())
}

#[cfg(test)]
pub(crate) fn state_home() -> PathBuf {
    std::env::temp_dir().join(format!("stutter-test-home-{}", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unset_or_relative_home_never_places_state_in_the_working_directory() {
        assert_eq!(
            absolute_home_or_system(Some("/home/u".into())),
            PathBuf::from("/home/u")
        );
        for home in [
            None,
            Some(PathBuf::new()),
            Some("relative/home".into()),
            Some(".".into()),
        ] {
            let chosen = absolute_home_or_system(home.clone());
            assert!(chosen.is_absolute(), "{home:?}");
            assert_eq!(chosen, PathBuf::from("/var/lib/stutter"), "{home:?}");
        }
    }
}
