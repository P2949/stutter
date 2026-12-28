use super::*;
use crate::artifacts::ArtifactSelection;

pub(crate) fn load_report_input(path: &Path) -> Result<ReportInputModel, ReportError> {
    let validation =
        session_io::validate_run_dir_shallow(path).map_err(|source| ReportError::Load {
            path: path.to_path_buf(),
            source,
        })?;
    log_run_validation(path, &validation);

    let artifacts =
        session_io::load_run_artifacts(path, ArtifactSelection::report()).map_err(|source| {
            ReportError::Load {
                path: path.to_path_buf(),
                source,
            }
        })?;
    refuse_newer_schema(path, &artifacts.session).map_err(|source| ReportError::Load {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(ReportInputModel::from_artifacts(artifacts))
}

/// A newer run may mean something else by the same fields: a report or diff must not read it as understood.
pub(crate) fn refuse_newer_schema(path: &Path, session: &SessionFile) -> anyhow::Result<()> {
    anyhow::ensure!(
        !session
            .core
            .schema_version
            .is_newer_than(crate::recorder::SESSION_SCHEMA_VERSION),
        "{} has session schema {}, newer than this build reads ({})",
        path.display(),
        session.core.schema_version,
        crate::recorder::SESSION_SCHEMA_VERSION
    );
    Ok(())
}

pub(crate) fn load_report_session(path: &Path) -> anyhow::Result<SessionFile> {
    let validation = session_io::validate_run_dir_shallow(path)?;
    log_run_validation(path, &validation);

    let session = session_io::load_session(path)?;
    refuse_newer_schema(path, &session)?;
    Ok(session)
}

fn log_run_validation(path: &Path, validation: &session_io::RunValidationReport) {
    if !validation.is_ok() {
        for err in &validation.errors {
            log::error!("run_dir_validation_error path={} err={err}", path.display());
        }
    }
    for warning in &validation.warnings {
        log::warn!(
            "run_dir_validation_warning path={} warn={warning}",
            path.display()
        );
    }
}
