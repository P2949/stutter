use std::path::PathBuf;

use clap::{Args, ValueEnum};
use stutter_report::render::ReportRenderFormat;

use crate::commands::{input::AppCommand, report_model::ReportModelCommandInput};

pub(super) fn parse(args: ReportModelArgs) -> AppCommand {
    AppCommand::ReportModel(ReportModelCommandInput {
        path: args.path,
        baseline: args.baseline,
        analysis_json: args.analysis_json,
        format: match args.format {
            Some(ReportModelFormat::Html) => ReportRenderFormat::Html,
            Some(ReportModelFormat::Text) | None => ReportRenderFormat::Text,
        },
    })
}

#[derive(Args, Debug, Clone)]
pub(super) struct ReportModelArgs {
    #[arg(help = "A saved report model (JSON)")]
    pub(super) path: PathBuf,

    #[arg(
        long,
        value_name = "PATH",
        help = "Say which fields changed against this earlier report model",
        conflicts_with_all = ["analysis_json", "format"]
    )]
    pub(super) baseline: Option<PathBuf>,

    #[arg(
        long = "analysis-json",
        help = "Output the model's analysis summary as JSON",
        conflicts_with = "format"
    )]
    pub(super) analysis_json: bool,

    #[arg(
        long,
        value_enum,
        value_name = "FORMAT",
        help = "How to render the model [default: text]"
    )]
    pub(super) format: Option<ReportModelFormat>,
}

#[derive(ValueEnum, Debug, Clone, Copy)]
pub(super) enum ReportModelFormat {
    Text,
    Html,
}
