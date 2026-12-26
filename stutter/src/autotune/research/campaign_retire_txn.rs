//! The durable record of one retirement (Audit 30 section 2). It is written before anything moves, names exactly which directory
//! is leaving (device, inode, intent, chain) and where it goes, and is marked complete only after the archive has been
//! re-verified and the empty private location is back. A crash at any point therefore leaves one of three provable states, never
//! "some sibling with the right prefix": the campaign still in place (nothing moved), the archive in place with the active
//! location missing or empty (finish it), or a record that matches neither (refuse, and keep admission blocked).

use std::{fs::File, os::unix::fs::MetadataExt, path::Path};

use serde::{Deserialize, Serialize};

use crate::autotune::research::report_store::{read_private, replace_private, write_new};

const MARKER: &str = ".retiring-";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    /// An intact terminal current-schema lease.
    TerminalLease,
    /// A schema-1 campaign settled from an earlier boot, retired on its sealed receipt.
    HistoricalReceipt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum State {
    Prepared,
    Completed,
    /// The crash came before anything moved; the campaign is untouched and still where it was.
    Abandoned,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Txn {
    pub schema_version: u32,
    pub kind: Kind,
    pub intent_sha256: String,
    pub events: u32,
    pub dir_device: u64,
    pub dir_inode: u64,
    pub destination: String,
    pub state: State,
    /// The stronger evidence this retirement stands on (a historical receipt's digest), when there is one; a retry must match it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding_sha256: Option<String>,
    /// The exact lease chain (its head digest) of a historical campaign that left; the archive must still be that chain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_head_sha256: Option<String>,
}

pub(super) fn file_name(name: &str, digest: &str) -> String {
    format!("{name}{MARKER}{digest}.json")
}

impl Txn {
    pub(super) fn new(
        kind: Kind,
        proved: (&str, u32),
        dir: &std::fs::Metadata,
        destination: &str,
    ) -> Self {
        Self {
            schema_version: 2,
            kind,
            intent_sha256: proved.0.to_owned(),
            events: proved.1,
            dir_device: dir.dev(),
            dir_inode: dir.ino(),
            destination: destination.to_owned(),
            state: State::Prepared,
            binding_sha256: None,
            archive_head_sha256: None,
        }
    }

    /// Durably record the intention. It never replaces an earlier record of the same retirement.
    pub(super) fn prepare(&self, parent: &File, name: &str) -> anyhow::Result<()> {
        write_new(
            parent,
            &file_name(name, &self.intent_sha256),
            &serde_json::to_vec(self)?,
        )
    }

    pub(super) fn mark(&mut self, parent: &File, name: &str, state: State) -> anyhow::Result<()> {
        self.state = state;
        replace_private(
            parent,
            &file_name(name, &self.intent_sha256),
            &serde_json::to_vec(self)?,
        )
    }

    /// Whether `meta` is the directory this record was written for: the recorded inode, on the filesystem of the
    /// `parent` it lives in. `dir_device` is not compared: a later boot may number the same filesystem differently.
    pub(super) fn is_dir(&self, meta: &std::fs::Metadata, parent: &std::fs::Metadata) -> bool {
        meta.is_dir() && meta.dev() == parent.dev() && meta.ino() == self.dir_inode
    }
}

/// Every retirement record for `name` in `parent`, each validated as a private record of ours bound to its own file name.
pub(super) fn read_all(
    parent: &File,
    parent_path: &Path,
    name: &str,
    uid: u32,
) -> anyhow::Result<Vec<Txn>> {
    let prefix = format!("{name}{MARKER}");
    let mut found = Vec::new();
    for entry in std::fs::read_dir(parent_path)? {
        let file = entry?.file_name();
        let Some(file) = file.to_str() else {
            continue;
        };
        if !file.starts_with(&prefix) {
            continue;
        }
        let txn: Txn = serde_json::from_slice(&read_private(parent, file, uid)?)?;
        // A historical retirement stands on its receipt binding and the archived chain head; a record without both (an earlier,
        // weaker version) proves neither and is refused until it is requalified, never read as a lesser proof.
        anyhow::ensure!(
            txn.kind != Kind::HistoricalReceipt
                || (txn.schema_version == 2
                    && txn.binding_sha256.is_some()
                    && txn.archive_head_sha256.is_some()),
            "HistoricalRetirementRecordIncomplete: a historical retirement record lacks its full proof"
        );
        anyhow::ensure!(
            matches!(txn.schema_version, 1 | 2)
                && file == file_name(name, &txn.intent_sha256)
                && txn.destination == format!("{name}.retired-{}", txn.intent_sha256),
            "a retirement record is malformed or not its own"
        );
        found.push(txn);
        anyhow::ensure!(found.len() <= 4_096, "too many retirement records");
    }
    Ok(found)
}
