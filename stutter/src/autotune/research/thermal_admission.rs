//! Thermal admission before a launch and a bounded wait for the host to settle into the band the study froze.
//!
//! Pure decisions over injected readings and elapsed time: nothing here reads a sensor, sleeps or controls anything, so a
//! fixture drives every case. An unreadable sensor is never read as cool; a host that does not settle inside the wait the
//! study allowed is deferred, never launched on hope; and there is no wait that could stretch past that budget.

use std::time::Duration;

use super::thermal::{
    CPU_CEILING_MC, GPU_CEILING_MC, LIMIT_MARGIN_MC, ThermalBand, ThermalReading,
};

/// What a study may spend settling before an attempt: a quarter of an hour, three agreeing readings within 1.5 C. A
/// calibration for one treatment is a commissioning decision; this bound only keeps a launch from waiting without end.
pub const SETTLE_BUDGET: StabilizationBudget = StabilizationBudget {
    max_wait: Duration::from_secs(900),
    steady_samples: 3,
    steady_spread_mc: 1_500,
    steady_spacing: Duration::from_secs(5),
};

/// How long the host may take to settle, and how steady it must be once it has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StabilizationBudget {
    /// The longest the launch may be held back in all; reaching it defers the attempt.
    pub max_wait: Duration,
    /// The readings that must agree before the host counts as settled.
    pub steady_samples: usize,
    /// How far the newest steady readings may differ from each other (millidegrees C).
    pub steady_spread_mc: i32,
    /// The least time between two readings that count toward steadiness, so three polls milliseconds apart are not read as
    /// a host that has held still; zero counts every reading.
    pub steady_spacing: Duration,
}

impl StabilizationBudget {
    #[cfg(test)]
    /// A budget with the shortest wait and steadiness the caller asked for, never an unbounded or empty one.
    pub fn new(max_wait: Duration, steady_samples: usize, steady_spread_mc: i32) -> Option<Self> {
        (!max_wait.is_zero() && steady_samples >= 2 && steady_spread_mc >= 0).then_some(Self {
            max_wait,
            steady_samples,
            steady_spread_mc,
            steady_spacing: Duration::ZERO,
        })
    }
}

/// Why a launch is not admitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Deferral {
    /// A sensor the band names could not be read, or is not the sensor the band was frozen on.
    SensorUnavailable,
    /// A temperature is within its own critical margin: waiting does not make that a comparable measurement.
    NearCriticalLimit,
    /// The host stayed outside the band or unsteady for the whole wait.
    DidNotSettle,
    /// Colder than the band allows: only the study's own authorized warm-up can move that, not a wait.
    BelowBand,
}

impl Deferral {
    /// The typed reason recorded when a study cannot start.
    pub fn code(self) -> &'static str {
        match self {
            Self::SensorUnavailable => "ThermalSensorUnavailable",
            Self::NearCriticalLimit => "ThermalNearCriticalLimit",
            Self::DidNotSettle => "ThermalDidNotSettle",
            Self::BelowBand => "ThermalBelowBand",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    /// Inside the band and steady: launch now.
    Admit,
    /// Hotter than the band or still moving, with wait left: look again later.
    Wait,
    Defer(Deferral),
}

/// The readings taken while the launch was held back.
#[derive(Clone, Debug)]
pub struct ThermalGate {
    budget: StabilizationBudget,
    band: Option<ThermalBand>,
    samples: Vec<ThermalReading>,
    /// When (as time held back) each counted reading was taken.
    stamps: Vec<Duration>,
}

impl ThermalGate {
    pub fn new(band: Option<ThermalBand>, budget: StabilizationBudget) -> Self {
        Self {
            band,
            budget,
            samples: Vec::new(),
            stamps: Vec::new(),
        }
    }

    /// Forget the readings, so the next attempt settles on its own.
    pub fn reset(&mut self) {
        self.samples.clear();
        self.stamps.clear();
    }

    /// One look at the host: its readings now, the sensors' own limits, and how long the launch has been held.
    pub fn observe(
        &mut self,
        reading: ThermalReading,
        limits: ThermalReading,
        held: Duration,
    ) -> Admission {
        let (Some(cpu), Some(gpu)) = (reading.cpu_mc, reading.gpu_mc) else {
            self.reset();
            return Admission::Defer(Deferral::SensorUnavailable);
        };
        if near_limit(cpu, limits.cpu_mc, CPU_CEILING_MC)
            || near_limit(gpu, limits.gpu_mc, GPU_CEILING_MC)
        {
            self.reset();
            return Admission::Defer(Deferral::NearCriticalLimit);
        }
        // The limits the band was frozen under are part of what it compares (A47-03): other limits are another machine state.
        if self.band.is_some_and(|band| limits_changed(&band, limits)) {
            self.reset();
            return Admission::Defer(Deferral::SensorUnavailable);
        }
        // A band that names its sensors is only satisfied by readings from those sensors.
        if self.band.is_some_and(|band| {
            band.cpu_sensor
                .is_some_and(|id| reading.cpu_sensor != Some(id))
                || band
                    .gpu_sensor
                    .is_some_and(|id| reading.gpu_sensor != Some(id))
        }) {
            self.reset();
            return Admission::Defer(Deferral::SensorUnavailable);
        }
        // A reading from another sensor than the last one is not the same series: start steadiness over.
        if self.samples.last().is_some_and(|last| {
            last.cpu_sensor != reading.cpu_sensor || last.gpu_sensor != reading.gpu_sensor
        }) {
            self.samples.clear();
            self.stamps.clear();
        }
        // Only readings that are actually spaced apart in time count toward steadiness.
        let spaced = self
            .stamps
            .last()
            .is_none_or(|last| held.saturating_sub(*last) >= self.budget.steady_spacing);
        if spaced {
            self.samples.push(reading);
            self.stamps.push(held);
            let keep = self.budget.steady_samples;
            if self.samples.len() > keep {
                self.samples.drain(..self.samples.len() - keep);
                self.stamps.drain(..self.stamps.len() - keep);
            }
        }
        let hot = self.band.is_some_and(|band| {
            cpu > band.cpu_low_mc.saturating_add(band.tolerance_mc)
                || gpu > band.gpu_low_mc.saturating_add(band.tolerance_mc)
        });
        let cold = self.band.is_some_and(|band| {
            cpu < band.cpu_high_mc.saturating_sub(band.tolerance_mc)
                || gpu < band.gpu_high_mc.saturating_sub(band.tolerance_mc)
        });
        if cold {
            return Admission::Defer(Deferral::BelowBand);
        }
        if !hot && self.steady() {
            return Admission::Admit;
        }
        if held >= self.budget.max_wait {
            Admission::Defer(Deferral::DidNotSettle)
        } else {
            Admission::Wait
        }
    }

    /// The safety half of admission, for the moment of dispatch: one reading, no steadiness. A sensor that cannot be
    /// read, a different sensor than the band names, a reading near its limit or outside the band refuses the launch.
    pub fn recheck(&self, reading: ThermalReading, limits: ThermalReading) -> Option<Deferral> {
        let (Some(cpu), Some(gpu)) = (reading.cpu_mc, reading.gpu_mc) else {
            return Some(Deferral::SensorUnavailable);
        };
        if near_limit(cpu, limits.cpu_mc, CPU_CEILING_MC)
            || near_limit(gpu, limits.gpu_mc, GPU_CEILING_MC)
        {
            return Some(Deferral::NearCriticalLimit);
        }
        let band = self.band?;
        if band
            .cpu_sensor
            .is_some_and(|id| reading.cpu_sensor != Some(id))
            || band
                .gpu_sensor
                .is_some_and(|id| reading.gpu_sensor != Some(id))
        {
            return Some(Deferral::SensorUnavailable);
        }
        if limits_changed(&band, limits) {
            return Some(Deferral::SensorUnavailable);
        }
        let margin = band.tolerance_mc;
        if cpu > band.cpu_low_mc.saturating_add(margin)
            || gpu > band.gpu_low_mc.saturating_add(margin)
        {
            return Some(Deferral::DidNotSettle);
        }
        // The same lower bound the admission uses: a machine that cooled after it was admitted is not the compared state.
        if cpu < band.cpu_high_mc.saturating_sub(margin)
            || gpu < band.gpu_high_mc.saturating_sub(margin)
        {
            return Some(Deferral::BelowBand);
        }
        None
    }

    /// The whole wait a launch may be held back for before a persistent refusal is a finished answer.
    pub fn max_wait(&self) -> Duration {
        self.budget.max_wait
    }

    fn steady(&self) -> bool {
        let spread = |value: fn(&ThermalReading) -> Option<i32>| {
            let values: Vec<i32> = self.samples.iter().filter_map(value).collect();
            Some(values.iter().max()? - values.iter().min()?)
        };
        self.samples.len() >= self.budget.steady_samples
            && spread(|r| r.cpu_mc).is_some_and(|s| s <= self.budget.steady_spread_mc)
            && spread(|r| r.gpu_mc).is_some_and(|s| s <= self.budget.steady_spread_mc)
    }
}

/// Whether the band names critical limits that are not the ones read now (a band frozen without them compares none).
fn limits_changed(band: &ThermalBand, limits: ThermalReading) -> bool {
    band.cpu_limit_mc
        .is_some_and(|frozen| limits.cpu_mc != Some(frozen))
        || band
            .gpu_limit_mc
            .is_some_and(|frozen| limits.gpu_mc != Some(frozen))
}

fn near_limit(value: i32, limit: Option<i32>, fallback: i32) -> bool {
    match limit {
        Some(limit) => value >= limit.saturating_sub(LIMIT_MARGIN_MC),
        None => value >= fallback,
    }
}

#[cfg(test)]
#[path = "thermal_admission_tests.rs"]
mod tests;
