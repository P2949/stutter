//! What real-workload material this host actually has, and the honest disposition of it.
use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::process::executable_on_path;

#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub struct Inventory {
    pub controlled_tools: Vec<ToolStatus>,
    pub steam_titles: Vec<String>,
    /// Titles on the preregistered allowlist of games with a repeatable unattended benchmark or
    /// replay. Empty means no real game qualifies, whatever is installed.
    pub qualifying_titles: Vec<String>,
    pub real_game_disposition: String,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub struct ToolStatus {
    pub name: String,
    pub path: Option<PathBuf>,
}

/// `"name"` of a Steam `appmanifest_*.acf`.
pub fn manifest_name(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let mut parts = line.split('"').filter(|part| !part.trim().is_empty());
        (parts.next()? == "name").then(|| parts.next().map(str::to_owned))?
    })
}

/// An absent library has no titles; an unreadable one is an error, never "no match".
pub fn steam_titles(steamapps: &Path) -> anyhow::Result<Vec<String>> {
    let entries = match fs::read_dir(steamapps) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("read {}", steamapps.display())),
    };
    let mut titles = Vec::new();
    for entry in entries {
        let entry = entry?;
        let file = entry.file_name();
        let file = file.to_string_lossy();
        if !(file.starts_with("appmanifest_") && file.ends_with(".acf")) {
            continue;
        }
        let text = fs::read_to_string(entry.path())
            .with_context(|| format!("read {}", entry.path().display()))?;
        // Runtimes and tools are not games.
        if let Some(name) = manifest_name(&text).filter(|name| {
            !name.starts_with("Proton")
                && !name.starts_with("Steam Linux Runtime")
                && !name.starts_with("Steamworks")
        }) {
            titles.push(name);
        }
    }
    titles.sort();
    titles.dedup();
    Ok(titles)
}

pub fn collect(steamapps: &Path, allowlist: &[String]) -> anyhow::Result<Inventory> {
    let controlled_tools = ["vkcube", "mangohud", "glxgears", "gamescope", "vkmark"]
        .into_iter()
        .map(|name| ToolStatus {
            name: name.to_owned(),
            path: executable_on_path(name),
        })
        .collect();
    let titles = steam_titles(steamapps)?;
    let qualifying: Vec<String> = titles
        .iter()
        .filter(|title| allowlist.contains(title))
        .cloned()
        .collect();
    let real_game_disposition = if qualifying.is_empty() {
        "BlockedResource: no installed title is on the allowlist of games with a repeatable unattended benchmark or replay; no human play is requested and no synthetic run is presented as a game".to_owned()
    } else {
        "eligible: run the preregistered comparison on the qualifying titles".to_owned()
    };
    Ok(Inventory {
        controlled_tools,
        steam_titles: titles,
        qualifying_titles: qualifying,
        real_game_disposition,
    })
}
