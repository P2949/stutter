//! CycloneDX SBOM derived from the source tree alone (no external tooling): the lockfile's packages and dependency
//! graph, the pinned toolchain, and which crates only development reaches.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use anyhow::Context;
use serde_json::json;
use toml::Table;

/// The workspace crates whose code is in the released package. A crate reached from them through normal or build
/// dependencies is `required`; one reached only otherwise (tests, repository tooling) is `excluded`.
const SHIPPED: [&str; 2] = ["stutter", "stutter-ebpf"];

struct Package {
    name: String,
    version: String,
    source: Option<String>,
    checksum: Option<String>,
    dependencies: Vec<String>,
}

impl Package {
    /// A git dependency is not the registry crate of the same name and version, so its source is part of its identity.
    fn purl(&self) -> String {
        let purl = format!("pkg:cargo/{}@{}", self.name, self.version);
        match &self.source {
            Some(source) if source.starts_with("git+") => {
                format!("{purl}?vcs_url={}", percent_encoded(source))
            }
            _ => purl,
        }
    }
}

fn percent_encoded(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

pub(super) fn cyclonedx_from_source(root: &Path, version: &str) -> anyhow::Result<String> {
    let read = |path: &Path| -> anyhow::Result<Table> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        text.parse()
            .with_context(|| format!("cannot parse {}", path.display()))
    };
    let packages = packages(&read(&root.join("Cargo.lock"))?)?;
    let toolchain = read(&root.join("rust-toolchain.toml"))?;
    let channel = toolchain
        .get("toolchain")
        .and_then(|table| table.get("channel"))
        .and_then(toml::Value::as_str)
        .context("rust-toolchain.toml names no channel")?;
    let workspace = read(&root.join("Cargo.toml"))?;
    let members = workspace
        .get("workspace")
        .and_then(|table| table.get("members"))
        .and_then(toml::Value::as_array)
        .context("Cargo.toml lists no workspace members")?;
    let mut development = BTreeMap::new();
    for member in members {
        let member = member.as_str().context("workspace member")?;
        let manifest = read(&root.join(member).join("Cargo.toml"))?;
        let name = manifest
            .get("package")
            .and_then(|table| table.get("name"))
            .and_then(toml::Value::as_str)
            .context("member has no package name")?;
        development.insert(name.to_owned(), development_only(&manifest));
    }
    let required = reached(&packages, &development)?;

    let mut components = Vec::new();
    let mut graph = Vec::new();
    for (index, package) in packages.iter().enumerate() {
        let scope = if required.contains(&index) {
            "required"
        } else {
            "excluded"
        };
        let mut component = json!({
            "type": "library",
            "bom-ref": package.purl(),
            "name": package.name,
            "version": package.version,
            "purl": package.purl(),
            "scope": scope,
        });
        if let Some(checksum) = &package.checksum {
            component["hashes"] = json!([{"alg":"SHA-256","content":checksum}]);
        }
        if let Some(source) = &package.source {
            component["externalReferences"] = json!([{"type":"distribution","url":source}]);
        }
        components.push(component);
        let mut depends = package
            .dependencies
            .iter()
            .map(|spec| Ok(packages[resolve(&packages, spec)?].purl()))
            .collect::<anyhow::Result<Vec<_>>>()?;
        depends.sort();
        graph.push(json!({"ref": package.purl(), "dependsOn": depends}));
    }
    let sbom = json!({
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "version": 1,
        "metadata": {
            "component": {"type":"application","name":"stutter","version":version},
            "properties": [
                {"name": "stutter:rust-toolchain", "value": channel},
                {"name": "stutter:scope", "value": "required: reached from the shipped crates through \
                 normal or build dependencies; excluded: only tests or repository tooling reach it. \
                 Resolution is Cargo.lock's, for every target."},
            ],
        },
        "components": components,
        "dependencies": graph,
    });
    serde_json::to_string_pretty(&sbom).context("serialize SBOM")
}

/// The lockfile's packages, ordered by name and version.
fn packages(lock: &Table) -> anyhow::Result<Vec<Package>> {
    let mut packages = Vec::new();
    for entry in lock
        .get("package")
        .and_then(toml::Value::as_array)
        .context("Cargo.lock lists no packages")?
    {
        let field = |name: &str| {
            entry
                .get(name)
                .and_then(toml::Value::as_str)
                .map(str::to_owned)
        };
        packages.push(Package {
            name: field("name").context("package without a name")?,
            version: field("version").context("package without a version")?,
            source: field("source"),
            checksum: field("checksum"),
            dependencies: entry
                .get("dependencies")
                .and_then(toml::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|value| value.as_str().map(str::to_owned))
                .collect(),
        });
    }
    anyhow::ensure!(!packages.is_empty(), "Cargo.lock lists no packages");
    packages.sort_by(|a, b| (&a.name, &a.version).cmp(&(&b.name, &b.version)));
    Ok(packages)
}

/// A lockfile dependency is `name`, or `name version` (then perhaps a source) when the name alone is ambiguous.
fn resolve(packages: &[Package], spec: &str) -> anyhow::Result<usize> {
    let mut words = spec.split_whitespace();
    let name = words.next().context("empty dependency")?;
    let version = words.next();
    packages
        .iter()
        .position(|package| {
            package.name == name && version.is_none_or(|version| package.version == version)
        })
        .with_context(|| format!("Cargo.lock names no package for {spec}"))
}

/// The dependencies a member declares for tests and examples only.
fn development_only(manifest: &Table) -> BTreeSet<String> {
    let mut tables = vec![manifest];
    if let Some(targets) = manifest.get("target").and_then(toml::Value::as_table) {
        tables.extend(targets.values().filter_map(toml::Value::as_table));
    }
    let names = |kind: &str| -> BTreeSet<String> {
        tables
            .iter()
            .filter_map(|table| table.get(kind).and_then(toml::Value::as_table))
            .flatten()
            .map(|(key, value)| {
                value
                    .get("package")
                    .and_then(toml::Value::as_str)
                    .unwrap_or(key)
                    .to_owned()
            })
            .collect()
    };
    let shipped = &names("dependencies") | &names("build-dependencies");
    &names("dev-dependencies") - &shipped
}

fn reached(
    packages: &[Package],
    development: &BTreeMap<String, BTreeSet<String>>,
) -> anyhow::Result<BTreeSet<usize>> {
    let mut queue = SHIPPED
        .iter()
        .map(|name| resolve(packages, name))
        .collect::<anyhow::Result<Vec<_>>>()?;
    let mut reached = BTreeSet::new();
    while let Some(index) = queue.pop() {
        if !reached.insert(index) {
            continue;
        }
        let package = &packages[index];
        // Only a workspace member (which has no source) records development dependencies in the lockfile.
        let skipped = package
            .source
            .is_none()
            .then(|| development.get(&package.name))
            .flatten();
        for spec in &package.dependencies {
            let dependency = resolve(packages, spec)?;
            if !skipped.is_some_and(|names| names.contains(&packages[dependency].name)) {
                queue.push(dependency);
            }
        }
    }
    Ok(reached)
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::{super::verify::Scratch, *};

    fn tree(lock: &str) -> Scratch {
        let root = Scratch::new().unwrap();
        let write = |path: &str, text: &str| {
            let path = root.0.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("Cargo.lock", lock);
        write(
            "Cargo.toml",
            "[workspace]\nmembers = [\"stutter\", \"stutter-ebpf\", \"xtask\"]\n",
        );
        write(
            "rust-toolchain.toml",
            "[toolchain]\nchannel = \"nightly-x\"\n",
        );
        write(
            "stutter/Cargo.toml",
            "[package]\nname = \"stutter\"\n[dependencies]\nrenamed = { package = \"b\" }\n\
             [dev-dependencies]\nfixtures = \"1\"\n",
        );
        write(
            "stutter-ebpf/Cargo.toml",
            "[package]\nname = \"stutter-ebpf\"\n",
        );
        write(
            "xtask/Cargo.toml",
            "[package]\nname = \"xtask\"\n[dependencies]\ntool = \"1\"\n",
        );
        root
    }

    const LOCK: &str = r#"
[[package]]
name = "stutter"
version = "0.1.0"
dependencies = ["b 2.0.0", "fixtures"]

[[package]]
name = "stutter-ebpf"
version = "0.1.0"

[[package]]
name = "xtask"
version = "0.1.0"
dependencies = ["tool"]

[[package]]
name = "b"
version = "2.0.0"
source = "registry+https://x"
checksum = "abcd"
dependencies = ["deep"]

[[package]]
name = "deep"
version = "1.0.0"
source = "registry+https://x"

[[package]]
name = "fixtures"
version = "1.0.0"
source = "registry+https://x"

[[package]]
name = "tool"
version = "1.0.0"
source = "registry+https://x"
"#;

    #[test]
    fn components_carry_identity_scope_and_graph_from_the_source_tree() {
        let root = tree(LOCK);
        let sbom: Value =
            serde_json::from_str(&cyclonedx_from_source(&root.0, "0.1.0").unwrap()).unwrap();
        let components = sbom["components"].as_array().unwrap();
        let scopes: Vec<_> = components
            .iter()
            .map(|c| (c["name"].as_str().unwrap(), c["scope"].as_str().unwrap()))
            .collect();
        assert_eq!(
            scopes,
            [
                ("b", "required"),
                ("deep", "required"),
                ("fixtures", "excluded"),
                ("stutter", "required"),
                ("stutter-ebpf", "required"),
                ("tool", "excluded"),
                ("xtask", "excluded"),
            ]
        );
        assert_eq!(components[0]["purl"], "pkg:cargo/b@2.0.0");
        assert_eq!(components[0]["hashes"][0]["content"], "abcd");
        assert_eq!(
            sbom["dependencies"][0],
            json!({"ref": "pkg:cargo/b@2.0.0", "dependsOn": ["pkg:cargo/deep@1.0.0"]})
        );
        assert_eq!(sbom["metadata"]["properties"][0]["value"], "nightly-x");
    }

    #[test]
    fn a_git_dependency_is_not_identified_as_the_registry_crate_of_the_same_name() {
        let lock = LOCK.replace(
            "version = \"1.0.0\"\nsource = \"registry+https://x\"\n\n[[package]]\nname = \"fixtures\"",
            "version = \"1.0.0\"\nsource = \"git+https://h/r?rev=1#abc\"\n\n[[package]]\nname = \"fixtures\"",
        );
        let root = tree(&lock);
        let sbom: Value =
            serde_json::from_str(&cyclonedx_from_source(&root.0, "0.1.0").unwrap()).unwrap();
        let purl = "pkg:cargo/deep@1.0.0?vcs_url=git%2Bhttps%3A%2F%2Fh%2Fr%3Frev%3D1%23abc";
        assert_eq!(sbom["components"][1]["purl"], purl);
        assert_eq!(sbom["dependencies"][0]["dependsOn"], json!([purl]));
    }

    #[test]
    fn a_lockfile_that_names_no_package_for_a_dependency_is_refused() {
        let root = tree(&LOCK.replace("[\"deep\"]", "[\"absent\"]"));
        assert!(cyclonedx_from_source(&root.0, "0.1.0").is_err());
        assert!(cyclonedx_from_source(&tree("").0, "0.1.0").is_err());
    }
}
