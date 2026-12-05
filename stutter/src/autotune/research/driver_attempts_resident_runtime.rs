//! Runtime identity checks factored from resident evidence archive handling.

/// Whether an attempt's own result authenticates the renderer without the frame provider: for a benchmark, it completed
/// for the attempt's process with the arm's own installation loaded; for a long session, what the game had mapped when the
/// route completed was that installation's complete runtime. Which GPU it rendered on is the observed window's to show
/// (one render node the game held open, with one adapter behind it).
pub(crate) fn renderer_authenticated_natively(
    evidence: Option<&crate::autotune::research::report::AttemptEvidenceV1>,
) -> bool {
    evidence.is_some_and(|item| {
        let native = item.native_completion.as_deref().is_some_and(|native| {
            native.runtime_binding
                == Some(crate::autotune::research::loaded_runtime::RuntimeBinding::Matched)
        });
        let long = item
            .long_session
            .as_ref()
            .and_then(|session| session.runtime.as_ref())
            .is_some_and(crate::autotune::research::loaded_runtime::RuntimeWitness::matched);
        native || long
    })
}
