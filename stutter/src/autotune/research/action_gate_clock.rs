use super::ActionGate;

impl ActionGate {
    /// Keep a sample on each side of the controller's scheduled exposure boundaries. Missing crossings stay unknown.
    pub(super) fn capture_measurement_boundaries(
        &mut self,
        sample: Option<crate::metrics::source_clock::ClockBracket>,
    ) {
        let Some(sample) = sample else {
            self.last_observation_clock = None;
            return;
        };
        if let (Some((from, until)), Some(previous)) = (self.measured, self.last_observation_clock)
        {
            let crossed = |boundary: u64| {
                let boundary = u128::from(boundary).saturating_mul(1_000_000_000);
                u128::from(previous.realtime_ns) <= boundary
                    && boundary <= u128::from(sample.realtime_ns)
                    && previous.monotonic_after_ns <= sample.monotonic_before_ns
            };
            if self.measure_from_clock.is_none() && crossed(from) {
                self.measure_from_clock = Some([previous, sample]);
            }
            if self.measure_until_clock.is_none() && crossed(until) {
                self.measure_until_clock = Some([previous, sample]);
            }
        }
        self.last_observation_clock = Some(sample);
    }
}
