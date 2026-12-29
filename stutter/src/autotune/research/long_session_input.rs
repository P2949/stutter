//! The production composition of the CP-LONG route driver. The operator's session file names the route, the key script,
//! the save the session starts from, the helper's socket inside the isolated session and the live session's own
//! identifiers; this module turns it into a `RouteDriver` and nothing else. Nothing is sent to the game until the host has
//! attested the game process and the input has proved where it sends:
//!
//! * the session file must be a regular file owned by the controller's user, writable by no one else, and small;
//! * the save the session starts from is part of the definition a work unit must carry, hashed anew at every start;
//! * when the game process is attested, its own environment (read from the kernel, for that very pid and start time)
//!   must show a display, session and logind seat of its own (`isolated_seat::attest_confirmed`, which also asks logind's own session record), and only then is the helper's
//!   private socket connected, naming that display, through `IsolatedSink`, which refuses a sink bound anywhere else.
//!
//! Any refusal fails the session with a typed reason before the first key. Without the session file the build keeps
//! `UnavailableInput`. Nothing here creates an input device: the helper that does lives inside the isolated session.

use std::{
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

use serde::Deserialize;

use super::{RouteDriver, RouteInput, RouteStep};
use crate::autotune::research::{
    long_receipt::SessionProcess,
    scripted_input::{
        Key, KeyStep, PhaseScript, ScriptedInput,
        isolated_seat::{
            IsolatedSeat, IsolatedSink, LiveSession, attest_confirmed, isolated_focus::Probe,
        },
        script_sha256_of,
        seat_socket_sink::SeatSocketSink,
    },
};

/// The environment variable naming the session file.
pub const ENV: &str = "STUTTER_RESEARCH_LONG_SESSION";
const MAX_FILE_BYTES: u64 = 1 << 20;
const MAX_ENVIRON_BYTES: u64 = 256 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StepFile {
    phase: String,
    seconds: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyFile {
    at_ms: u64,
    key: String,
    down: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PhaseFile {
    phase: String,
    steps: Vec<KeyFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LiveFile {
    wayland_display: String,
    x_display: String,
    session_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionFile {
    route: Vec<StepFile>,
    script: Vec<PhaseFile>,
    save_dir: PathBuf,
    helper_socket: PathBuf,
    /// The executable the process behind the socket must be running.
    helper_executable: PathBuf,
    live: LiveFile,
    /// How to ask the isolated session's Sway-protocol compositor which window has focus; absent means focus is not checked.
    #[serde(default)]
    focus_probe: Option<FocusProbeFile>,
    /// The processes of the isolated session the campaign itself runs, in start order; absent means they already run.
    #[serde(default)]
    owned_processes: Vec<super::session_provider::OwnedProcess>,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct FocusProbeFile {
    swaymsg: Option<PathBuf>,
    sway_socket: Option<PathBuf>,
    hyprctl: Option<PathBuf>,
    hyprland_instance: Option<String>,
    runtime_dir: Option<PathBuf>,
    xprop: Option<PathBuf>,
    x_display: Option<String>,
    xauthority: Option<PathBuf>,
}

impl FocusProbeFile {
    /// Exactly one session's complete set of names: a Sway socket, a Hyprland instance, or an X display (not the live
    /// desktop's, `live_x`); anything else is invalid.
    fn probe(self, live_x: &str) -> Option<Probe> {
        let x11_named =
            self.xprop.is_some() || self.x_display.is_some() || self.xauthority.is_some();
        if x11_named {
            let others = self.swaymsg.is_some()
                || self.sway_socket.is_some()
                || self.hyprctl.is_some()
                || self.hyprland_instance.is_some()
                || self.runtime_dir.is_some();
            // Spellings of one server (`:1`, `:1.0`, `unix:1`) are one display.
            use crate::autotune::research::scripted_input::isolated_seat::x_server;
            return match (self.xprop, self.x_display) {
                (Some(xprop), Some(display))
                    if !others && x_server(&display) != x_server(live_x) =>
                {
                    Some(Probe::X11 {
                        xprop,
                        display,
                        xauthority: self.xauthority,
                    })
                }
                _ => None,
            };
        }
        match self {
            Self {
                swaymsg: Some(swaymsg),
                sway_socket: Some(socket),
                hyprctl: None,
                hyprland_instance: None,
                runtime_dir: None,
                ..
            } => Some(Probe::Sway { swaymsg, socket }),
            Self {
                swaymsg: None,
                sway_socket: None,
                hyprctl: Some(hyprctl),
                hyprland_instance: Some(instance_signature),
                runtime_dir: Some(runtime_dir),
                ..
            } => Some(Probe::Hyprland {
                hyprctl,
                instance_signature,
                runtime_dir,
            }),
            _ => None,
        }
    }
}

fn key_named(name: &str) -> Option<Key> {
    Some(match name.to_ascii_lowercase().as_str() {
        "w" => Key::W,
        "a" => Key::A,
        "s" => Key::S,
        "d" => Key::D,
        "e" => Key::E,
        "f" => Key::F,
        "tab" => Key::Tab,
        "space" => Key::Space,
        "enter" => Key::Enter,
        "escape" => Key::Escape,
        "leftshift" => Key::LeftShift,
        _ => return None,
    })
}

/// What a valid session file gives: the input, the route and the save directory.
pub struct Loaded {
    pub input: SessionInput,
    pub route: Vec<RouteStep>,
    pub save_dir: PathBuf,
}

/// Read and validate the session file. It must be the controller user's own private regular file; every refusal is typed.
pub fn load(path: &Path, uid: u32) -> Result<Loaded, &'static str> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|_| "LongSessionConfigUnreadable")?;
    let meta = file.metadata().map_err(|_| "LongSessionConfigUnreadable")?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return Err("LongSessionConfigUnreadable");
    }
    if meta.uid() != uid || meta.mode() & 0o022 != 0 {
        return Err("LongSessionConfigNotPrivate");
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_FILE_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|_| "LongSessionConfigUnreadable")?;
    let parsed: SessionFile =
        serde_json::from_slice(&bytes).map_err(|_| "LongSessionConfigInvalid")?;
    let route: Vec<RouteStep> = parsed
        .route
        .into_iter()
        .map(|step| RouteStep {
            phase: step.phase,
            seconds: step.seconds,
        })
        .collect();
    let mut script = Vec::new();
    for phase in parsed.script {
        let mut steps = Vec::new();
        for step in phase.steps {
            steps.push(KeyStep {
                at_ms: step.at_ms,
                key: key_named(&step.key).ok_or("LongSessionConfigInvalid")?,
                down: step.down,
            });
        }
        script.push(PhaseScript {
            phase: phase.phase,
            steps,
        });
    }
    // The route must be non-empty, every step positive and named, and every phase of it must have a script.
    if route.is_empty()
        || route
            .iter()
            .any(|step| step.phase.is_empty() || step.seconds == 0)
        || route
            .iter()
            .any(|step| !script.iter().any(|s| s.phase == step.phase))
        || script
            .iter()
            .map(|phase| phase.phase.as_str())
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            != script.len()
        // A step at or past its phase's end would never be sent.
        || route.iter().any(|step| {
            script.iter().filter(|s| s.phase == step.phase).any(|s| {
                s.steps
                    .iter()
                    .any(|key| key.at_ms >= u64::from(step.seconds) * 1000)
                    || s.steps
                        .windows(2)
                        .any(|steps| steps[0].at_ms > steps[1].at_ms)
            })
        })
        || !parsed.save_dir.is_absolute()
        || !parsed.helper_socket.is_absolute()
        || !parsed.helper_executable.is_absolute()
    {
        return Err("LongSessionConfigInvalid");
    }
    let session_setup_sha256 = serde_json::to_vec(&(&parsed.owned_processes, &parsed.focus_probe))
        .map(|bytes| stutter_core::hash::sha256_hex(&bytes))
        .map_err(|_| "LongSessionConfigInvalid")?;
    let focus_probe = match parsed.focus_probe {
        None => None,
        Some(file) => Some(
            file.probe(&parsed.live.x_display)
                .ok_or("LongSessionConfigInvalid")?,
        ),
    };
    let session = if parsed.owned_processes.is_empty() {
        None
    } else {
        Some(Box::new(
            super::session_provider::CommandSession::new(parsed.owned_processes, uid)?
                .defer_record(path.with_extension("cleanup.json")),
        )
            as Box<dyn super::session_provider::SessionProvider>)
    };
    let live = LiveSession {
        wayland_display: parsed.live.wayland_display,
        x_display: parsed.live.x_display,
        session_id: parsed.live.session_id,
    };
    Ok(Loaded {
        input: SessionInput {
            helper_digest:
                crate::autotune::research::scripted_input::seat_socket_sink::helper_path_sha256(
                    &parsed.helper_executable,
                ),
            script_sha256: script_sha256_of(&script),
            script,
            helper_socket: parsed.helper_socket,
            helper_executable: parsed.helper_executable,
            session_setup_sha256,
            live,
            logind_dir: PathBuf::from(
                crate::autotune::research::scripted_input::isolated_seat::LOGIND_SESSIONS,
            ),
            uid,
            session,
            focus_probe,
            helper_environment: proc_environment,
            kernel_session: proc_session,
            attested: None,
            inner: None,
        },
        route,
        save_dir: parsed.save_dir,
    })
}

/// Unix seconds that advance with the monotonic clock from one wall-clock reading: a wall-clock step during a session
/// can neither stretch a phase nor hide a polling gap.
fn monotonic_unix_clock() -> Box<dyn FnMut() -> u64 + Send> {
    let base = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let origin = std::time::Instant::now();
    Box::new(move || base.saturating_add(origin.elapsed().as_secs()))
}

/// The route driver the session file describes, on a monotonic clock stated in unix seconds.
pub fn driver_from(path: &Path, uid: u32) -> Result<RouteDriver<SessionInput>, &'static str> {
    let loaded = load(path, uid)?;
    Ok(
        RouteDriver::new(loaded.input, loaded.route, monotonic_unix_clock())
            .with_save_dir(loaded.save_dir),
    )
}

/// What the operator needs to authorize a long work unit for this session file: the definition the unit must carry (route,
/// script and the save as it is now) and the duration, with the phases it covers. Read-only: it hashes the files and sends
/// nothing to anything.
pub fn authorization(path: &Path, uid: u32) -> Result<serde_json::Value, &'static str> {
    let focus = load(path, uid)?.input.focus_kind();
    let driver = driver_from(path, uid)?;
    let definition = driver.definition().map_err(|_| "BlockedSaveUnreadable")?;
    Ok(serde_json::json!({
        "definition_sha256": definition,
        "route_sha256": driver.schedule_sha256(),
        "script_sha256": driver.script_sha256(),
        "helper_sha256": driver.helper_sha256().ok().flatten(),
        "destination_sha256": driver.destination_sha256(),
        "duration_seconds": driver.total_seconds(),
        // How focus in the isolated session is proven: 'none' means it cannot be, and the session will send nothing.
        "focus_check": focus,
        "phases": driver
            .phases()
            .iter()
            .map(|step| serde_json::json!({ "phase": step.phase, "seconds": step.seconds }))
            .collect::<Vec<_>>(),
    }))
}

/// The route's input: bound to the attested game when the session starts, and refusing everything before then.
pub struct SessionInput {
    script: Vec<PhaseScript>,
    /// The helper program's digest as it was when the session file was read: part of the definition a unit carries.
    helper_digest: Result<String, &'static str>,
    script_sha256: String,
    helper_socket: PathBuf,
    helper_executable: PathBuf,
    /// The focus and owned-process declarations as read from the private session file.
    session_setup_sha256: String,
    live: LiveSession,
    /// Where logind's session records are read from: the system's directory, unless a test supplies its own.
    logind_dir: PathBuf,
    uid: u32,
    /// How to ask the isolated session's compositor which window has focus, when the operator named one.
    focus_probe: Option<Probe>,
    /// Runs the session's processes, when the campaign owns them.
    session: Option<Box<dyn super::session_provider::SessionProvider>>,
    /// Reads the helper's environment: the kernel's, unless a test supplies its own.
    helper_environment: fn(u32) -> Option<Vec<u8>>,
    /// The kernel's audit session of a process, which no copied variable can claim.
    kernel_session: fn(u32) -> Option<u32>,
    /// The attested game process and the seat it was attested on, once bound.
    attested: Option<(SessionProcess, IsolatedSeat)>,
    inner: Option<ScriptedInput<IsolatedSink<SeatSocketSink>>>,
}

fn proc_environment(pid: u32) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(format!("/proc/{pid}/environ"))
        .and_then(|file| file.take(MAX_ENVIRON_BYTES).read_to_end(&mut bytes))
        .ok()?;
    Some(bytes)
}

fn proc_session(pid: u32) -> Option<u32> {
    std::fs::read_to_string(format!("/proc/{pid}/sessionid"))
        .ok()?
        .trim()
        .parse()
        .ok()
        // The kernel's value for a process that belongs to no session.
        .filter(|session| *session != u32::MAX)
}

/// Whether the helper runs in the very session, seat and compositor the game was attested in. The
/// display a sink is bound to is the one it was told, so only the helper's own environment says
/// where the process behind the socket is.
fn in_game_session(helper: &[u8], game: &[u8]) -> bool {
    ["XDG_SESSION_ID", "XDG_SEAT", "WAYLAND_DISPLAY"]
        .iter()
        .all(|key| {
            let of = |environ: &[u8]| {
                environ.split(|&byte| byte == 0).find_map(|entry| {
                    entry
                        .strip_prefix(key.as_bytes())?
                        .strip_prefix(b"=")
                        .map(<[u8]>::to_vec)
                })
            };
            of(helper).is_some_and(|value| of(game) == Some(value))
        })
}

/// The game's own environment, read from the kernel for exactly this process: the pid must still be the process that was
/// attested (same start time), or the environment is some other process's.
fn game_environment(process: SessionProcess) -> Result<Vec<u8>, &'static str> {
    let pid = process.pid.as_u32();
    if crate::process_tree::process_starttime_at(Path::new("/proc"), pid)
        != Some(process.start_ticks)
    {
        return Err("GameProcessChanged");
    }
    let mut bytes = Vec::new();
    std::fs::File::open(format!("/proc/{pid}/environ"))
        .and_then(|file| file.take(MAX_ENVIRON_BYTES).read_to_end(&mut bytes))
        .map_err(|_| "GameEnvironmentUnreadable")?;
    // And it is still that process after the read.
    if crate::process_tree::process_starttime_at(Path::new("/proc"), pid)
        != Some(process.start_ticks)
    {
        return Err("GameProcessChanged");
    }
    Ok(bytes)
}

impl SessionInput {
    /// Replace who runs the session's processes.
    #[cfg(test)]
    pub(crate) fn with_session(
        mut self,
        session: Box<dyn super::session_provider::SessionProvider>,
    ) -> Self {
        self.session = Some(session);
        self
    }

    /// Which compositor the focus check asks ('none' when the session file names no probe).
    fn focus_kind(&self) -> &'static str {
        match self.focus_probe {
            None => "none",
            Some(Probe::Sway { .. }) => "sway",
            Some(Probe::Hyprland { .. }) => "hyprland",
            Some(Probe::X11 { .. }) => "x11",
        }
    }

    /// Before every delivery: the game is still the attested process on the attested seat, as logind records it now,
    /// and it, and only it, has focus. Without a probe that can show focus there is no proof, and no proof means no
    /// input.
    fn check_focus(&self) -> Result<(), &'static str> {
        let (Some(probe), Some((process, seat))) = (&self.focus_probe, &self.attested) else {
            return Err("LongInputNoFocusProof");
        };
        let environ = game_environment(*process)?;
        if attest_confirmed(&environ, &self.live, &self.logind_dir, self.uid)? != *seat {
            return Err("GameSeatChanged");
        }
        probe.game_is_focused(process.pid.as_u32())
    }
}

#[cfg(test)]
impl SessionInput {
    /// A directory of session records standing in for logind's.
    pub(crate) fn with_logind_dir(mut self, dir: PathBuf) -> Self {
        self.logind_dir = dir;
        self
    }
}

impl RouteInput for SessionInput {
    fn bind_attempt(
        &mut self,
        mut binding: super::session_provider::AttemptBinding,
    ) -> Result<(), &'static str> {
        binding.session_id = self.live.session_id.clone();
        self.session
            .as_mut()
            .map_or(Ok(()), |session| session.bind_attempt(binding))
    }

    fn available(&self) -> bool {
        self.ready().is_ok()
    }

    /// Before Steam is asked for the game: there must be a way to prove focus and a trusted helper executable.
    fn ready(&self) -> Result<(), &'static str> {
        if self.focus_probe.is_none() {
            return Err("LongInputNoFocusProof");
        }
        crate::autotune::research::scripted_input::seat_socket_sink::trusted_helper(
            &self.helper_executable,
            self.uid,
        )
        .map(|_| ())
    }

    fn bind(&mut self, process: SessionProcess) -> Result<(), &'static str> {
        if self.focus_probe.is_none() {
            return Err("LongInputNoFocusProof");
        }
        let environ = game_environment(process)?;
        // The seat is the game session's own and never the live one; nothing else is attested.
        let seat = attest_confirmed(&environ, &self.live, &self.logind_dir, self.uid)?;
        let mut sink = SeatSocketSink::connect(&self.helper_socket, self.uid, seat.display())?;
        sink.require_helper(&self.helper_executable, self.uid)?;
        // The program playing the route is the one the unit's definition carries, not another that happens to sit there now.
        if self.helper_digest.as_deref().ok() != sink.helper_digest() {
            return Err("LongSessionHelperNotTheDefinedOne");
        }
        // A campaign-run session's input goes only to a helper the campaign itself started.
        if let Some(session) = self.session.as_mut()
            && !sink.helper_pid().is_some_and(|pid| session.owns(pid))
        {
            return Err("LongSessionHelperNotOwned");
        }
        let helper = sink.helper_pid();
        let same_kernel_session = helper
            .and_then(self.kernel_session)
            .is_some_and(|session| (self.kernel_session)(process.pid.as_u32()) == Some(session));
        if !same_kernel_session
            || !helper
                .and_then(self.helper_environment)
                .is_some_and(|helper| in_game_session(&helper, &environ))
        {
            return Err("SinkHelperNotInTheGameSession");
        }
        let sink = IsolatedSink::new(sink, &seat)?;
        self.attested = Some((process, seat));
        self.inner = Some(ScriptedInput::new(sink, self.script.clone()));
        Ok(())
    }

    fn script_sha256(&self) -> String {
        self.script_sha256.clone()
    }

    fn helper_sha256(&self) -> Result<Option<String>, &'static str> {
        self.helper_digest.clone().map(Some)
    }

    fn destination_sha256(&self) -> Option<String> {
        // The socket the helper listens on, the program it is, and the live session its seat must not be.
        Some(stutter_core::hash::sha256_hex(
            format!(
                "socket:{}\nhelper:{}\nlive:{}|{}|{}\n",
                self.helper_socket.display(),
                self.helper_executable.display(),
                self.live.wayland_display,
                self.live.x_display,
                self.live.session_id,
            )
            .as_bytes(),
        ))
    }

    fn session_setup_sha256(&self) -> Result<Option<String>, &'static str> {
        Ok(Some(self.session_setup_sha256.clone()))
    }

    fn prepare(&mut self) -> Result<(), &'static str> {
        self.session
            .as_mut()
            .map_or(Ok(()), |session| session.start())
    }

    fn retire(&mut self) -> Result<(), &'static str> {
        self.stop();
        self.inner = None;
        self.session
            .as_mut()
            .map_or(Ok(()), |session| session.retire())
    }

    fn begin_phase(&mut self, phase: &str) -> Result<(), &'static str> {
        // No key of a phase is sent while anything but the game has focus in the isolated session.
        self.check_focus()?;
        self.inner
            .as_mut()
            .ok_or("LongInputNotBound")?
            .begin_phase(phase)
    }

    fn phase_delivered(&self) -> bool {
        self.inner.as_ref().is_some_and(RouteInput::phase_delivered)
    }

    fn tick(&mut self, elapsed_ms: u64) -> Result<(), &'static str> {
        // Focus can move inside a phase, so it is checked again before anything is delivered; losing it releases every
        // held key and fails the session. The helper asks again at the press itself.
        if let Err(code) = self.check_focus() {
            self.stop();
            return Err(code);
        }
        self.inner
            .as_mut()
            .ok_or("LongInputNotBound")?
            .tick(elapsed_ms)
    }

    fn stop(&mut self) {
        if let Some(inner) = self.inner.as_mut() {
            inner.stop();
        }
    }

    fn released(&self) -> bool {
        self.inner.as_ref().is_none_or(RouteInput::released)
    }

    fn receipt(
        &self,
    ) -> Result<Option<crate::autotune::research::long_receipt::InputReceipt>, &'static str> {
        let Some(inner) = &self.inner else {
            return Ok(None);
        };
        let mut receipt = inner.receipt()?;
        if let Some(receipt) = &mut receipt {
            receipt.destination_sha256 = self.destination_sha256();
        }
        Ok(receipt)
    }
}

#[cfg(test)]
#[path = "long_session_input_tests.rs"]
mod tests;
