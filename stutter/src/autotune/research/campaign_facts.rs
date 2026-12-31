//! The live host facts a frozen campaign intent is compared with.
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::{ResearchIntentV1, ResearchTool, SteamClientIdentity};

/// Facts must be obtained independently by the resident service, not accepted from an IPC peer.
/// This data model alone does not prove the stated facts or grant any launch/mutation authority.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CampaignFacts {
    pub uid: u32,
    pub boot_id: String,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub study_root: Option<super::StudyRootIdentity>,
    /// The filesystem the study root was on; absent from records made before it was read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub study_filesystem: Option<u64>,
    pub steam_client: SteamClientIdentity,
    pub source_sha256: String,
    pub policy_sha256: String,
    pub game_executable_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launcher_executable_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game_content_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_sha256: Option<String>,
    pub build_id: u64,
    pub tools: Vec<ResearchTool>,
    pub validation_override_present: bool,
    pub mutable_action_present: bool,
}

impl CampaignFacts {
    pub(super) fn validate(&self, intent: &ResearchIntentV1) -> anyhow::Result<()> {
        intent.validate()?;
        anyhow::ensure!(
            !self.validation_override_present && !self.mutable_action_present,
            "conflicting mutation or validation override"
        );
        anyhow::ensure!(
            self.uid == intent.uid
                && self.boot_id == intent.boot_id
                && self.session_id == intent.session_id
                && self.study_root == intent.study_root
                && self.steam_client == intent.steam_client
                && self.source_sha256 == intent.source_sha256
                && self.policy_sha256 == intent.policy_sha256,
            "campaign context mismatch"
        );
        anyhow::ensure!(
            self.game_executable_sha256 == intent.game_executable_sha256
                && self.launcher_executable_sha256 == intent.launcher_executable_sha256
                && self.game_content_sha256 == intent.game_content_sha256
                && self.build_id == intent.build_id,
            "BlockedGameUpdate: campaign context mismatch"
        );
        anyhow::ensure!(
            intent
                .display_sha256
                .as_ref()
                .is_none_or(|expected| self.display_sha256.as_ref() == Some(expected)),
            "BlockedDisplayChanged: the display differs from the frozen intent"
        );
        anyhow::ensure!(self.tools.len() <= 6, "tool inventory exceeds six sources");
        let requested: BTreeSet<_> = intent
            .tools
            .iter()
            .map(|tool| (tool.source, &tool.identity_sha256))
            .collect();
        let observed: BTreeSet<_> = self
            .tools
            .iter()
            .map(|tool| (tool.source, &tool.identity_sha256))
            .collect();
        let sources: BTreeSet<_> = self.tools.iter().map(|tool| tool.source).collect();
        let identities: BTreeSet<_> = self
            .tools
            .iter()
            .map(|tool| &tool.identity_sha256)
            .collect();
        anyhow::ensure!(
            self.tools.iter().all(|tool| {
                tool.identity_sha256.len() == 64
                    && tool
                        .identity_sha256
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            }) && sources.len() == self.tools.len()
                && identities.len() == self.tools.len()
                && requested.is_subset(&observed),
            "ProtonIdentityChanged: tool inventory mismatch"
        );
        Ok(())
    }

    pub(super) fn canonical(&self) -> Self {
        let mut facts = self.clone();
        facts.tools.sort_by_key(|tool| tool.source);
        facts
    }

    /// These facts as `recorded` would hold them, for matching a campaign being recovered. A record made before the
    /// filesystem was read has none. The display is taken as recorded: a monitor changed or unreadable since
    /// admission must not stop recovery and restoration, and admission and every launch compare it.
    pub(super) fn canonical_as_recorded(&self, recorded: &Self) -> Self {
        let mut facts = self.canonical();
        facts.display_sha256.clone_from(&recorded.display_sha256);
        if recorded.study_filesystem.is_none() {
            facts.study_filesystem = None;
        }
        facts
    }
}
