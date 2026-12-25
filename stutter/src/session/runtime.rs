pub struct MonitorRuntime {
    pub probes: crate::session::probes::ProbeRuntime,
    pub outputs: crate::session::outputs::OutputRuntime,
    pub ui: crate::session::ui::TuiRuntime,
    pub targeting: crate::session::targeting::TargetController,
    pub bus: crate::session::event_bus::MonitorEventBus,
    pub event_runtime_config: crate::events::EventRuntimeConfig,
    pub telemetry: crate::session::live_telemetry::LiveTelemetry,
    /// Rows the live frame tail could not turn into frames.
    pub frame_rows_lost: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// DRM cards on this host, counted once.
    pub drm_cards: usize,
}

impl MonitorRuntime {
    pub fn new(
        probes: crate::session::probes::ProbeRuntime,
        outputs: crate::session::outputs::OutputRuntime,
        ui: crate::session::ui::TuiRuntime,
        targeting: crate::session::targeting::TargetController,
        bus: crate::session::event_bus::MonitorEventBus,
        event_runtime_config: crate::events::EventRuntimeConfig,
    ) -> Self {
        Self::from_config_parts(probes, outputs, ui, targeting, bus, event_runtime_config)
    }

    pub fn from_config_parts(
        probes: crate::session::probes::ProbeRuntime,
        outputs: crate::session::outputs::OutputRuntime,
        ui: crate::session::ui::TuiRuntime,
        targeting: crate::session::targeting::TargetController,
        bus: crate::session::event_bus::MonitorEventBus,
        event_runtime_config: crate::events::EventRuntimeConfig,
    ) -> Self {
        Self {
            probes,
            outputs,
            ui,
            targeting,
            bus,
            event_runtime_config,
            telemetry: crate::session::live_telemetry::LiveTelemetry::default(),
            frame_rows_lost: Default::default(),
            drm_cards: crate::hwmon::drm_card_count(std::path::Path::new("/sys/class/drm")),
        }
    }
}
