//! What a finished attempt's result must show before it is evidence.

use super::{AttemptEvidenceV1, AttemptHost, Progress, SteamAttemptHost, SteamPort};
use crate::autotune::research::{cyberpunk::CyberpunkBenchmarkCompletion, driver::FailureClass};

impl<P: SteamPort> SteamAttemptHost<P> {
    /// Keeps the game's CPU time while it can still be read.
    pub(super) fn sample_game_cpu(&mut self) {
        let Some(game) = self.port.game_process() else {
            return;
        };
        // The `proc` beside the sensors' `sys`, as `thermal::read` finds it.
        let proc_root = self
            .hwmon_root
            .ends_with("sys/class/hwmon")
            .then(|| self.hwmon_root.ancestors().nth(3))
            .flatten()
            .map_or_else(|| "/proc".into(), |root| root.join("proc"));
        let ticks = crate::autotune::research::thermal::process_cpu_ticks(
            &proc_root,
            game.pid.as_u32(),
            game.start_ticks,
        );
        self.game_cpu_ticks = ticks.or(self.game_cpu_ticks);
    }

    pub(super) fn finish_result(
        &mut self,
        index: u32,
        mut completion: Box<CyberpunkBenchmarkCompletion>,
    ) -> Progress {
        // A display that changed while the game ran measured something else than what was frozen or
        // recorded at launch (PLAN.md: drift of display, HZ, cap or VRR invalidates the pair).
        let display = self.port.display_sha256();
        if display != self.display_at_launch {
            return Progress::Failed {
                class: FailureClass::Interrupted,
                code: "DisplayChanged".into(),
            };
        }
        completion.display_sha256 = display;
        // What the game had mapped is compared with the arm's own installation; a runtime
        // that was never observed stays unknown rather than matching.
        completion.runtime_binding = completion.loaded_runtime.as_ref().map(|runtime| {
            self.tool_dir.as_deref().map_or(
                crate::autotune::research::loaded_runtime::RuntimeBinding::Unknown,
                |dir| runtime.bind_to(dir),
            )
        });
        if completion.runtime_binding
                    == Some(crate::autotune::research::loaded_runtime::RuntimeBinding::Mismatched)
                {
                    Progress::Failed {
                        class: FailureClass::Integrity,
                        code: "RuntimeIdentityMismatch".into(),
                    }
                } else if let Err(code) = crate::autotune::research::managed_capture::settle(
                    self.capture.take(),
                    self.capture_bound,
                    &mut completion,
                ) {
                    Progress::Failed {
                        class: FailureClass::Integrity,
                        code: code.into(),
                    }
                } else if completion.managed_capture.is_none()
                    && completion.loaded_runtime.as_ref().is_some_and(|runtime| {
                        runtime.instrumentation_state()
                            == crate::autotune::research::loaded_runtime::InstrumentationObservation::Observed
                    })
                {
                    // An instrumentation layer the arm never declared ran inside the game (Audit 36 section 8).
                    Progress::Failed {
                        class: FailureClass::Integrity,
                        code: "UndeclaredInstrumentation".into(),
                    }
                } else {
                    self.gpu_load.settle(&completion);
                    Progress::Finished {
                        evidence: Box::new(AttemptEvidenceV1 {
                            identity: None,
                            thermal: self.take_thermal(),
                            long_session: None,
                            schema_version: 1,
                            slot_index: index,
                            average_fps: completion.metrics.average_fps,
                            native_completion: Some(completion),
                        }),
                    }
                }
    }
}
