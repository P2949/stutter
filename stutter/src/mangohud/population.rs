//! The frame population of a finished MangoHud log (Audit 37 section 3): every data row after the recognised frame
//! header, parsed by the same live parser the resident frame source uses. A managed capture is authenticated only when
//! its population is complete: at least one frame, and no row that was data but could not be used.
use anyhow::Context;

use super::{
    parser::{LineOutcome, MangoHudLiveParser},
    schema::detect_layout_from_reader,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FramePopulation {
    /// Rows that became frames.
    pub frames: u64,
    /// Data rows that did not parse or failed the plausibility filter.
    pub rejected: u64,
    /// Well-formed rows without the source's own timestamp.
    pub untimed: u64,
}

impl FramePopulation {
    pub fn complete(&self) -> bool {
        self.frames > 0 && self.rejected == 0 && self.untimed == 0
    }
}

/// Counts the frame population of a finished log's bytes.
pub fn frame_population(bytes: &[u8]) -> anyhow::Result<FramePopulation> {
    let mut population = FramePopulation::default();
    rows(bytes, |outcome| match outcome {
        LineOutcome::Frame(_) => population.frames += 1,
        LineOutcome::NotData => {}
        LineOutcome::Rejected => population.rejected += 1,
        LineOutcome::NoTimestamp => population.untimed += 1,
    })?;
    Ok(population)
}

/// The frame time of every frame of a finished log, in the log's order.
pub fn frame_times(bytes: &[u8]) -> anyhow::Result<Vec<f64>> {
    let mut times = Vec::new();
    rows(bytes, |outcome| {
        if let LineOutcome::Frame(frame) = outcome {
            times.push(frame.frametime_ms);
        }
    })?;
    Ok(times)
}

/// Every data line of the log, as the live parser reads it.
fn rows(bytes: &[u8], mut each: impl FnMut(LineOutcome)) -> anyhow::Result<()> {
    let layout = detect_layout_from_reader(std::io::Cursor::new(bytes))?
        .context("the MangoHud log has no recognised frame header")?;
    let start = usize::try_from(layout.data_start_offset)?;
    let text = std::str::from_utf8(bytes.get(start..).unwrap_or_default())?;
    let mut parser = MangoHudLiveParser::new(layout.schema);
    for line in text.lines() {
        each(parser.parse_line_checked(line));
    }
    Ok(())
}
