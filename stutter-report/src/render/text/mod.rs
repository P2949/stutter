pub mod cluster;
pub mod correlation;
pub mod diagnosis;
pub mod frame;
pub mod header;
pub mod quality;

/// A run written under another schema than this report reads is said so in the report, not left for the reader to compare
/// two numbers.
pub(crate) fn push_schema_mismatch(output: &mut String, found: u32, expected: u32) {
    if found != expected {
        pushln(
            output,
            format!(
                "schema_mismatch: run schema {found} is not the schema {expected} this report reads; values may be misread"
            ),
        );
    }
}

pub(crate) fn pushln(output: &mut String, line: impl AsRef<str>) {
    output.push_str(line.as_ref());
    output.push('\n');
}

pub fn render_report(model: &crate::model::ReportModel) -> String {
    let mut output = String::new();

    if let Some(header) = &model.header {
        output.push_str(&header::render_header(header));
    }

    if let Some(data_quality) = &model.data_quality {
        output.push_str(&quality::render_data_quality(data_quality));
    }

    if !model.clusters.is_empty() {
        pushln(&mut output, "spike clusters");
        pushln(&mut output, "--------------");
        for (i, cluster) in model.clusters.iter().enumerate() {
            pushln(&mut output, cluster::render_cluster(i + 1, cluster));
        }
        pushln(&mut output, "");
    }

    if !model.frames.is_empty() {
        pushln(&mut output, "frame diagnosis");
        pushln(&mut output, "---------------");
        for (i, frame) in model.frames.iter().enumerate() {
            pushln(&mut output, frame::render_frame_diagnosis(i + 1, frame));
        }
        pushln(&mut output, "");
    }

    if let Some(correlations) = &model.correlations {
        pushln(&mut output, "correlations");
        pushln(&mut output, "------------");
        correlation::render_correlation_sections(&mut output, correlations);
        pushln(&mut output, "");
    }

    output.trim_end().to_string() + "\n"
}
