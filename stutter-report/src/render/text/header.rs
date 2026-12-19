use super::{push_schema_mismatch, pushln};
use crate::model::ReportHeaderSummary;

fn format_display_list<T: std::fmt::Display>(values: &[T]) -> String {
    let values = values
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");

    format!("[{values}]")
}

pub fn render_header(summary: &ReportHeaderSummary) -> String {
    let mut output = String::new();

    pushln(&mut output, format!("file: {}", summary.file_path));
    pushln(&mut output, format!("schema: {}", summary.schema_version));
    pushln(
        &mut output,
        format!("expected_schema: {}", summary.expected_schema_version),
    );
    push_schema_mismatch(
        &mut output,
        summary.schema_version,
        summary.expected_schema_version,
    );
    pushln(&mut output, format!("run: {}", summary.run_name));
    pushln(&mut output, format!("duration_ms: {}", summary.duration_ms));
    pushln(&mut output, format!("stop_reason: {}", summary.stop_reason));
    pushln(
        &mut output,
        format!("manual_pids: {}", format_display_list(&summary.manual_pids)),
    );
    pushln(
        &mut output,
        format!("tree_roots: {}", format_display_list(&summary.tree_roots)),
    );
    pushln(
        &mut output,
        format!("include_comm: {:?}", summary.include_comm),
    );
    pushln(
        &mut output,
        format!("exclude_comm: {:?}", summary.exclude_comm),
    );

    if let Some(warning) = &summary.event_stream_warning {
        pushln(&mut output, warning);
        pushln(&mut output, "");
    }
    pushln(
        &mut output,
        format!("watch_process: {}", summary.watch_process),
    );
    pushln(&mut output, format!("persistent: {}", summary.persistent));
    pushln(&mut output, format!("csv_stream: {}", summary.csv_stream));
    pushln(
        &mut output,
        format!("active_tasks_at_end: {}", summary.active_target_pids_count),
    );
    pushln(&mut output, "");

    output
}

#[cfg(test)]
mod schema_tests {
    use super::*;

    fn summary(found: u32) -> ReportHeaderSummary {
        ReportHeaderSummary {
            file_path: "runs/run/summary.json".to_owned(),
            schema_version: found,
            expected_schema_version: 22,
            run_name: "run".to_owned(),
            duration_ms: 1,
            stop_reason: "completed".to_owned(),
            manual_pids: Vec::new(),
            tree_roots: Vec::new(),
            include_comm: Vec::new(),
            exclude_comm: Vec::new(),
            event_stream_warning: None,
            watch_process: "game".to_owned(),
            persistent: false,
            csv_stream: "none".to_owned(),
            active_target_pids_count: 0,
        }
    }

    #[test]
    fn a_header_of_another_schema_is_flagged_in_the_text_report_and_a_matching_one_is_not() {
        assert!(
            render_header(&summary(21))
                .contains("schema_mismatch: run schema 21 is not the schema 22")
        );
        assert!(!render_header(&summary(22)).contains("schema_mismatch"));
    }
}
