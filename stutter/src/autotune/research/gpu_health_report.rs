//! The result types of a standalone GPU health inspection.

/// What a standalone health inspection found.
#[derive(Debug, serde::Serialize)]
pub struct HealthReport {
    /// `blocked` (an unacknowledged incident is on record), `unverified` (the journal could not be
    /// qualified, so nothing is proven either way) or `clear` (journal readable, nothing
    /// unacknowledged).
    pub state: &'static str,
    /// This inspection wrote a new incident record.
    pub recorded_now: bool,
    /// The reason the journal could not be qualified, when it could not.
    pub probe_error: Option<String>,
    pub incidents: Vec<IncidentView>,
    /// The qualification gate status code, or `not-configured`.
    pub qualification: &'static str,
    /// `clear`, `active` (an unsealed attempt marker is on record) or `unreadable`.
    pub attempt_marker: &'static str,
    /// Read-only platform evidence (preserved crash archives); informational, never a block.
    pub platform: super::platform_evidence::PlatformEvidence,
}

#[derive(Debug, serde::Serialize)]
pub struct IncidentView {
    pub file: String,
    pub acknowledged: bool,
    /// The exact line to append to `gpu-stability-acks` once the incident has been reviewed.
    pub acknowledgement_line: String,
}
