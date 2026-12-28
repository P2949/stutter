use std::{fs, path::Path, time::Duration};

use anyhow::Context;

mod alignment;
mod guarded;
mod parser;
mod plausibility;
mod population;
mod schema;
mod tail;
mod tail_session;

pub use alignment::poll_alignment;
pub(crate) use guarded::open_regular;
pub use parser::read_frame_events;
pub(crate) use parser::read_frame_events_counted;
#[cfg(test)]
use parser::{MangoHudLiveParser, parse_frame_events};
pub use population::{frame_population, frame_times};
#[cfg(test)]
use schema::{
    ElapsedUnit, detect_layout, detect_layout_from_reader, schema_from_headers, split_csv_line,
};
pub use tail::tail_frames;
pub use tail_session::{
    MangoHudTailSession, TailConfig, TailCounters, TailFailure, TailState, TailedFrame,
    drive_tail_session,
};
#[cfg(test)]
mod tests;
