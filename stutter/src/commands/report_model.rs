//! `stutter report-model`: read a saved report model and analyze, compare or render it with the report crate.

use std::path::PathBuf;

use stutter_report::{
    analysis::analyze_report_model,
    diff::diff_report_models,
    load::{ReportLoadRequest, load_report_model},
    model::ReportModel,
    render::{ReportRenderFormat, render_report_model},
};

#[derive(Debug)]
pub struct ReportModelCommandInput {
    pub path: PathBuf,
    pub baseline: Option<PathBuf>,
    pub analysis_json: bool,
    pub format: ReportRenderFormat,
}

pub(super) fn run_report_model_command(input: ReportModelCommandInput) -> anyhow::Result<()> {
    print!("{}", report_model_text(&input)?);
    Ok(())
}

fn load(path: &std::path::Path) -> anyhow::Result<ReportModel> {
    Ok(load_report_model(&ReportLoadRequest::from_path(path))?)
}

fn report_model_text(input: &ReportModelCommandInput) -> anyhow::Result<String> {
    let model = load(&input.path)?;
    if let Some(baseline) = &input.baseline {
        let diff = diff_report_models(&load(baseline)?, &model);
        if !diff.has_changes() {
            return Ok("no compared field changed\n".to_owned());
        }
        let changed = [
            (diff.score_changed, "score"),
            (diff.p95_latency_changed, "p95_latency_ns"),
            (diff.p99_latency_changed, "p99_latency_ns"),
            (diff.top_culprit_changed, "top_culprit"),
            (diff.data_quality_changed, "data_quality"),
        ];
        return Ok(changed
            .iter()
            .filter(|(changed, _)| *changed)
            .map(|(_, field)| format!("changed: {field}\n"))
            .collect());
    }
    if input.analysis_json {
        let mut json = serde_json::to_string_pretty(&analyze_report_model(&model))?;
        json.push('\n');
        return Ok(json);
    }
    Ok(render_report_model(&model, input.format))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_model_is_rendered_analyzed_and_compared() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, score: f64| {
            let mut model = ReportModel::new();
            model.score = Some(score);
            let path = dir.path().join(name);
            std::fs::write(&path, serde_json::to_vec(&model).unwrap()).unwrap();
            path
        };
        let mut input = ReportModelCommandInput {
            path: write("now.json", 2.0),
            baseline: None,
            analysis_json: false,
            format: ReportRenderFormat::Text,
        };
        assert!(
            report_model_text(&input)
                .unwrap()
                .contains("stutter report")
        );
        input.format = ReportRenderFormat::Html;
        assert!(
            report_model_text(&input)
                .unwrap()
                .contains("<!doctype html>")
        );
        input.analysis_json = true;
        assert!(
            report_model_text(&input)
                .unwrap()
                .contains("\"score\": 2.0")
        );
        input.baseline = Some(write("same.json", 2.0));
        assert_eq!(
            report_model_text(&input).unwrap(),
            "no compared field changed\n"
        );
        input.baseline = Some(write("before.json", 1.0));
        assert_eq!(report_model_text(&input).unwrap(), "changed: score\n");
        input.path = dir.path().join("missing.json");
        assert!(report_model_text(&input).is_err());
    }
}
