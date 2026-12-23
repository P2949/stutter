use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use serde::de::DeserializeOwned;

use crate::{
    error::ReportError,
    model::{REPORT_MODEL_SCHEMA_VERSION, ReportModel},
};

/// Request describing where a report model should be loaded from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReportLoadRequest {
    path: PathBuf,
}

impl ReportLoadRequest {
    pub fn from_path(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

const MAX_MODEL_BYTES: u64 = 256 * 1024 * 1024;

pub(crate) fn load_json_file<T: DeserializeOwned>(path: &Path) -> Result<T, ReportError> {
    let failed = |error| ReportError::Load {
        path: path.to_path_buf(),
        error,
    };
    // A FIFO or device would block or never end, so only a regular file of bounded size is read.
    let metadata = fs::metadata(path).map_err(failed)?;
    if !metadata.is_file() || metadata.len() > MAX_MODEL_BYTES {
        return Err(ReportError::invalid_model(
            "report input is not a regular file within the size limit".to_owned(),
        ));
    }
    let file = fs::File::open(path).map_err(failed)?;
    serde_json::from_reader(file.take(MAX_MODEL_BYTES))
        .map_err(|e| ReportError::invalid_model(e.to_string()))
}

/// Load a report model from the requested path.
pub fn load_report_model(request: &ReportLoadRequest) -> Result<ReportModel, ReportError> {
    let model: ReportModel = load_json_file(request.path())?;
    if model.schema_version > REPORT_MODEL_SCHEMA_VERSION {
        return Err(ReportError::invalid_model(format!(
            "report model schema {} is newer than this binary reads ({REPORT_MODEL_SCHEMA_VERSION})",
            model.schema_version
        )));
    }
    model
        .validate_identity_strings()
        .map_err(|err| ReportError::invalid_model(err.to_string()))?;
    Ok(model)
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use tempfile::tempdir;

    use super::{ReportLoadRequest, load_report_model};
    use crate::model::ReportModel;

    #[test]
    fn load_request_preserves_source_path() {
        let request = ReportLoadRequest::from_path("runs/run-001");

        assert_eq!(request.path(), Path::new("runs/run-001"));
    }

    #[test]
    fn load_report_model_reads_json_file() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("report.json");
        let model = ReportModel::new();
        fs::write(&path, serde_json::to_string(&model).unwrap()).unwrap();

        let request = ReportLoadRequest::from_path(&path);
        let loaded = load_report_model(&request).unwrap();
        assert_eq!(loaded.run_id, model.run_id);
    }

    #[test]
    fn an_unversioned_model_is_version_one_and_a_newer_one_is_refused() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("report.json");
        let mut model = serde_json::to_value(ReportModel::new()).unwrap();
        let request = ReportLoadRequest::from_path(&path);

        model.as_object_mut().unwrap().remove("schema_version");
        fs::write(&path, model.to_string()).unwrap();
        assert_eq!(load_report_model(&request).unwrap().schema_version, 1);

        model["schema_version"] = 2.into();
        fs::write(&path, model.to_string()).unwrap();
        let error = load_report_model(&request).unwrap_err();
        assert!(error.to_string().contains("newer"), "{error}");
    }

    #[test]
    fn load_report_model_rejects_empty_run_id() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("report.json");

        fs::write(
            &path,
            r#"{
                "run_id": "",
                "source_path": null,
                "generated_at_unix_nanos": null,
                "score": null,
                "p95_latency_ns": null,
                "p99_latency_ns": null,
                "top_culprit": null,
                "header": null,
                "data_quality": null,
                "clusters": [],
                "frames": [],
                "correlations": null
            }"#,
        )
        .unwrap();

        let request = ReportLoadRequest::from_path(&path);
        let err = load_report_model(&request).expect_err("empty run_id should be rejected");

        assert!(
            err.to_string().contains("RunId cannot be empty"),
            "unexpected error: {err}"
        );
    }
}
