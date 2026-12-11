use anyhow::Context;

use super::super::*;

pub(crate) fn render_html_report(model: &HtmlReportModel) -> anyhow::Result<String> {
    let model_json = escape_json_for_script_tag(
        &serde_json::to_string(model).context("failed to serialize HTML report model")?,
    );
    let session_json = escape_json_for_script_tag(
        &serde_json::to_string(&model.session).context("failed to serialize HTML session data")?,
    );
    let spike_events_json = escape_json_for_script_tag(
        &serde_json::to_string(&model.spike_events)
            .context("failed to serialize HTML spike event data")?,
    );
    let spike_density_json = escape_json_for_script_tag(
        &serde_json::to_string(&model.spike_density)
            .context("failed to serialize HTML spike density data")?,
    );
    let artifacts_json = escape_json_for_script_tag(
        &serde_json::to_string(&model.chart_artifacts)
            .context("failed to serialize HTML chart artifact data")?,
    );
    let cluster_analysis_json = escape_json_for_script_tag(
        &serde_json::to_string(&model.cluster_analysis)
            .context("failed to serialize HTML cluster data")?,
    );

    let template = include_str!("../../report_template.html");

    Ok(fill_template(
        template,
        &[
            ("{html_report_model_json}", &model_json),
            ("{session_json}", &session_json),
            ("{spike_events_json}", &spike_events_json),
            ("{spike_density_json}", &spike_density_json),
            ("{artifacts_json}", &artifacts_json),
            ("{cluster_analysis_json}", &cluster_analysis_json),
            ("{top}", &model.top_limit.to_string()),
        ],
    ))
}

/// Fills the placeholders in one pass over the template: a placeholder spelt inside run data (a
/// thread name, say) is data and is never expanded.
fn fill_template(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(at) = rest.find('{') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        match values.iter().find(|(name, _)| rest.starts_with(name)) {
            Some((name, value)) => {
                out.push_str(value);
                rest = &rest[name.len()..];
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn escape_json_for_script_tag(s: &str) -> String {
    s.replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace("</", "<\\/")
}

#[cfg(test)]
mod tests {
    use super::{escape_json_for_script_tag, fill_template};

    #[test]
    fn a_placeholder_inside_data_is_not_expanded() {
        assert_eq!(
            fill_template("a {x} {y} {z} {", &[("{x}", "{y}"), ("{y}", "2")]),
            "a {y} 2 {z} {"
        );
    }

    #[test]
    fn html_json_escaping_remains_script_tag_safe() {
        assert_eq!(
            escape_json_for_script_tag(r#"<script>&</script>"#),
            r#"\u003cscript\u003e\u0026\u003c/script\u003e"#
        );
    }
}
