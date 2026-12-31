//! The intent's identity digests and tool set: every bound digest is a SHA-256, and the tools are distinct sources with
//! distinct identities, at most six.
use std::collections::BTreeSet;

use super::ResearchIntentV1;

pub(super) fn validate(intent: &ResearchIntentV1) -> anyhow::Result<()> {
    for digest in [
        &intent.source_sha256,
        &intent.policy_sha256,
        &intent.game_executable_sha256,
    ]
    .into_iter()
    .chain(intent.launcher_executable_sha256.iter())
    .chain(intent.game_content_sha256.iter())
    .chain(intent.display_sha256.iter())
    .chain(intent.tools.iter().map(|tool| &tool.identity_sha256))
    {
        anyhow::ensure!(
            digest.len() == 64
                && digest
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "invalid sha256 identity"
        );
    }
    anyhow::ensure!(
        !intent.tools.is_empty() && intent.tools.len() <= 6,
        "invalid tool count"
    );
    anyhow::ensure!(
        intent
            .tools
            .iter()
            .map(|t| t.source)
            .collect::<BTreeSet<_>>()
            .len()
            == intent.tools.len(),
        "duplicate tool source"
    );
    anyhow::ensure!(
        intent
            .tools
            .iter()
            .map(|t| &t.identity_sha256)
            .collect::<BTreeSet<_>>()
            .len()
            == intent.tools.len(),
        "duplicate tool identity"
    );
    Ok(())
}
