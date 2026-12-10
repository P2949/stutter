use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, bail};

pub fn run_no_allow_attrs(root: &Path) -> anyhow::Result<()> {
    let matches = find_allow_attributes(root)?;
    if matches.is_empty() {
        return Ok(());
    }

    println!("Rust allow attributes are forbidden:");
    for allow_match in matches {
        println!(
            "{}:{}: {}",
            allow_match.path.display(),
            allow_match.line,
            allow_match.text.trim()
        );
    }

    bail!("remove Rust allow attributes and fix the lint directly")
}

#[derive(Debug, Eq, PartialEq)]
pub struct AllowAttributeMatch {
    pub path: PathBuf,
    pub line: usize,
    pub text: String,
}

pub fn find_allow_attributes(root: &Path) -> anyhow::Result<Vec<AllowAttributeMatch>> {
    let mut matches = Vec::new();
    for source_dir in rust_source_roots(root)? {
        collect_allow_attributes(root, &source_dir, &mut matches)?;
    }
    Ok(matches)
}

fn rust_source_roots(root: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let manifest = fs::read_to_string(root.join("Cargo.toml"))
        .with_context(|| format!("failed to read workspace manifest at {}", root.display()))?;
    let manifest: toml::Value = toml::from_str(&manifest).context("parse workspace manifest")?;
    let members = manifest
        .get("workspace")
        .and_then(|workspace| workspace.get("members"))
        .and_then(toml::Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("workspace manifest has no explicit member list"))?;
    members
        .iter()
        .map(|member| {
            let member = member
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("workspace member path is not a string"))?;
            if member.contains('*') {
                bail!("workspace source scan does not accept wildcard member {member:?}");
            }
            let path = PathBuf::from(member);
            if path.is_absolute()
                || path
                    .components()
                    .any(|component| component == std::path::Component::ParentDir)
            {
                bail!("workspace member path is not a safe relative path: {member:?}");
            }
            let source = root.join(path);
            if !source.is_dir() {
                bail!(
                    "workspace member directory is missing: {}",
                    source.display()
                );
            }
            Ok(source)
        })
        .collect()
}

fn collect_allow_attributes(
    root: &Path,
    dir: &Path,
    matches: &mut Vec<AllowAttributeMatch>,
) -> anyhow::Result<()> {
    if !dir.exists() {
        return Ok(());
    }

    for entry in fs::read_dir(dir).with_context(|| format!("failed to read {}", dir.display()))? {
        let entry = entry.with_context(|| format!("failed to read entry in {}", dir.display()))?;
        let path = entry.path();
        let file_type = entry
            .file_type()
            .with_context(|| format!("failed to read file type for {}", path.display()))?;

        if file_type.is_dir() {
            collect_allow_attributes(root, &path, matches)?;
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            scan_allow_attribute_file(root, &path, matches)?;
        }
    }

    Ok(())
}

const OUTER_ATTR_PREFIX: &str = "#[";
const INNER_ATTR_PREFIX: &str = "#![";
const ALLOW_CALL: &str = "allow(";

pub fn scan_allow_attribute_file(
    root: &Path,
    path: &Path,
    matches: &mut Vec<AllowAttributeMatch>,
) -> anyhow::Result<()> {
    let content =
        fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))?;
    let relative_path = path.strip_prefix(root).unwrap_or(path);

    let inner_allow = format!("{INNER_ATTR_PREFIX}{ALLOW_CALL}");
    let outer_allow = format!("{OUTER_ATTR_PREFIX}{ALLOW_CALL}");

    for (line_index, line) in content.lines().enumerate() {
        let compact = line.split_whitespace().collect::<String>();
        if compact.contains(&inner_allow)
            || compact.contains(&outer_allow)
            || (compact.contains("cfg_attr(") && compact.contains(ALLOW_CALL))
        {
            matches.push(AllowAttributeMatch {
                path: relative_path.to_path_buf(),
                line: line_index + 1,
                text: line.to_owned(),
            });
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_source_scan_follows_workspace_members_including_nondefault_members() {
        let root = std::env::temp_dir().join(format!("stutter-allow-roots-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for member in ["default-crate", "nondefault-crate"] {
            fs::create_dir_all(root.join(member).join("src")).unwrap();
            fs::write(
                root.join(member).join("Cargo.toml"),
                "[package]\nname='fixture'\nversion='0.1.0'\nedition='2024'\n",
            )
            .unwrap();
        }
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers=['default-crate','nondefault-crate']\n",
        )
        .unwrap();
        fs::write(root.join("default-crate/src/lib.rs"), "pub fn ok() {}\n").unwrap();
        let planted = ["#[", "allow(unused)]\npub fn planted() {}\n"].concat();
        fs::write(root.join("nondefault-crate/src/lib.rs"), planted).unwrap();

        let matches = find_allow_attributes(&root).unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].path, Path::new("nondefault-crate/src/lib.rs"));
        let _ = fs::remove_dir_all(root);
    }
}
