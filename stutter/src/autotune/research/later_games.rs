//! The titles PLAN section 9 leaves for later adapters. Only Cyberpunk is implemented and exercised; each of these is
//! listed as not tested, with whether a registered Steam library holds its app manifest.

use std::{os::fd::AsFd, path::PathBuf};

use serde_json::{Value, json};

/// Steam AppID and title.
const LATER_GAMES: [(u32, &str); 9] = [
    (397_540, "Borderlands 3"),
    (1_174_180, "Red Dead Redemption 2"),
    (379_430, "Kingdom Come: Deliverance"),
    (208_650, "Batman: Arkham Knight"),
    (49_520, "Borderlands 2"),
    (552_520, "Far Cry 5"),
    (3_240_220, "Grand Theft Auto V Enhanced"),
    (8_870, "BioShock Infinite"),
    (870_780, "CONTROL Ultimate Edition"),
];

/// One row per later title. A manifest only shows that Steam lists the title as installed: nothing here runs it.
pub(crate) fn later_games(libraries: &[PathBuf]) -> anyhow::Result<Value> {
    let mut rows = Vec::new();
    for (app_id, title) in LATER_GAMES {
        let mut manifest_present = false;
        for steamapps in libraries {
            let dir = crate::syscall::open_dir_no_symlinks(steamapps)?;
            let name = format!("appmanifest_{app_id}.acf");
            match crate::syscall::openat_nofollow(dir.as_fd(), name.as_str()) {
                Ok(_) => manifest_present = true,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        rows.push(json!({ "app_id": app_id, "title": title,
            "manifest_present": manifest_present, "status": "NOT_TESTED" }));
    }
    Ok(Value::Array(rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_later_title_is_listed_as_not_tested_whether_or_not_it_is_installed() {
        let library = tempfile::tempdir().unwrap();
        std::fs::write(library.path().join("appmanifest_49520.acf"), b"x").unwrap();
        let rows = later_games(&[library.path().canonicalize().unwrap()]).unwrap();
        let rows = rows.as_array().unwrap();
        assert_eq!(rows.len(), 9);
        assert!(rows.iter().all(|row| row["status"] == "NOT_TESTED"));
        let present: Vec<_> = rows
            .iter()
            .filter(|row| row["manifest_present"] == true)
            .map(|row| row["app_id"].as_u64().unwrap())
            .collect();
        assert_eq!(present, [49_520]);
    }
}
