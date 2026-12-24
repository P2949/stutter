//! Agent runtime state contracts.

use super::*;

pub struct AgentState {
    // Shared by Axum handlers through `Arc<AgentState>`. Each mutex protects a short-lived
    // request coordination slot; long-running work is owned by the stored task handle.
    pub active_run: Mutex<Option<RunHandle>>,
    /// Set while a stop is joining a recording whose handle has left `active_run`: a new start is refused until the old
    /// recording has finished writing, exactly as an autotune generation keeps its slot until it has settled.
    pub recording_settling: std::sync::atomic::AtomicBool,
    pub active_autotune: Mutex<Option<AutotuneControllerHandle>>,
    pub daemon_state: Mutex<DaemonState>,
    pub runs_dir: PathBuf,
    /// The runs root as first opened for reading.
    pub runs_pin: RunsPin,
    pub auth: AgentAuth,
    pub bind: SocketAddr,
    pub unix_socket: Option<PathBuf>,
    pub limits: AgentLimits,
    pub autotune_limits: AgentAutotuneLimits,
    pub health_thresholds: SystemHealthThresholds,
}

pub struct AutotuneControllerHandle {
    pub mode: String,
    pub watch_process: Option<String>,
    pub tree_pid: Option<u32>,
    pub started_unix_nanos: u128,
    // Stop uses a one-shot cancellation signal; completion and cleanup are observed through join.
    pub stop_tx: oneshot::Sender<()>,
    /// `None` once a supervisor has taken the join to settle this generation: the slot stays occupied until then, so a
    /// new start is refused while the old controller may still be rolling back.
    pub join: Option<JoinHandle<anyhow::Result<crate::autotune::runtime::AutotuneControllerExit>>>,
    /// Which start this is; a settling task clears the slot only if it still holds its own generation.
    pub generation: u64,
}

pub struct RunHandle {
    pub id: String,
    // Recording tasks follow the same cancel-then-join ownership model as autotune controllers.
    pub stop_tx: oneshot::Sender<()>,
    pub join: JoinHandle<anyhow::Result<String>>,
}
