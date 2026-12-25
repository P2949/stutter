//! Whether the game is the focused window of the isolated session, asked of that session's own compositor or X server.
//! A route's keys go to whatever has focus in the session they are sent to, so a route that starts (or enters a phase) while
//! something else is focused would play into the wrong window. The tree is read with the isolated session's socket and
//! nothing else of the environment, parsed by the foreground module's own Sway parser, and must show a focused window
//! whose process id is the attested game's; anything less is a refusal, never an assumption.

use std::{
    ffi::OsStr,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

use crate::foreground::{
    model::{CONFIDENCE_HIGH, ForegroundProviderStatus, ForegroundWindowSnapshot},
    parse::x11::{parse_x11_active_window_id, parse_x11_window_properties},
    providers::{hyprland::hyprland_snapshot_from_activewindow_json, sway::SwayForegroundProvider},
};

/// The longest the compositor may take to answer, and the largest tree read.
const QUERY_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_TREE_BYTES: u64 = 4 * 1024 * 1024;

// The process id each compositor states was read from its source. Sway 1.12 (wlroots 0.20) and Hyprland 0.57 take a
// Wayland client's id from the socket's credentials and an Xwayland window's from the X server (XRes
// `LOCAL_CLIENT_PID`), never from the client's `_NET_WM_PID`; an id neither could learn is 0 or -1 and is refused.
// An older compositor was not read and is not believed.
const SWAY_VERIFIED: (u64, u64) = (1, 12);
const HYPRLAND_VERIFIED: (u64, u64) = (0, 57);

/// Whether a `swaymsg -t get_version` answer names a version whose process ids are verified.
fn sway_version_verified(json: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(json).is_ok_and(|version| {
        version["major"]
            .as_u64()
            .zip(version["minor"].as_u64())
            .is_some_and(|version| version >= SWAY_VERIFIED)
    })
}

/// Whether a `hyprctl -j version` answer (its `tag`, `v0.57.2`) names a version whose process ids are verified.
fn hyprland_version_verified(json: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(json).is_ok_and(|version| {
        version["tag"]
            .as_str()
            .and_then(|tag| tag.strip_prefix('v'))
            .and_then(|tag| {
                let mut parts = tag.split(['.', '-']);
                Some((
                    parts.next()?.parse::<u64>().ok()?,
                    parts.next()?.parse::<u64>().ok()?,
                ))
            })
            .is_some_and(|version| version >= HYPRLAND_VERIFIED)
    })
}

/// Whether `tree_json` (a `swaymsg -t get_tree` answer) shows the focused window to be process `game_pid`.
pub fn game_is_focused(tree_json: &str, game_pid: u32) -> Result<(), &'static str> {
    pins_to(
        &SwayForegroundProvider::new().sample_from_tree_json(0, tree_json),
        game_pid,
    )
}

/// Whether a foreground snapshot shows the focused window to be process `game_pid`, with a process id the compositor itself gave.
fn pins_to(snapshot: &ForegroundWindowSnapshot, game_pid: u32) -> Result<(), &'static str> {
    if snapshot.status != ForegroundProviderStatus::Available {
        return Err("IsolatedFocusUnreadable");
    }
    let target = snapshot
        .decision
        .target
        .as_ref()
        .ok_or("IsolatedFocusUnreadable")?;
    if snapshot.decision.confidence < CONFIDENCE_HIGH || target.pid.is_none() {
        return Err("IsolatedFocusUnattributed");
    }
    if target.pid == Some(game_pid) {
        Ok(())
    } else {
        Err("GameNotFocusedInTheIsolatedSession")
    }
}

/// How the isolated session's compositor is asked which window has focus.
#[derive(Clone, Debug)]
pub enum Probe {
    /// `swaymsg -t get_tree` against the session's own socket.
    Sway { swaymsg: PathBuf, socket: PathBuf },
    /// `hyprctl -j activewindow` against the session's own Hyprland instance.
    Hyprland {
        hyprctl: PathBuf,
        instance_signature: String,
        runtime_dir: PathBuf,
    },
    /// `xprop` against the session's own X display, for an X11 session of any desktop. The process id is the one the
    /// window's client states (`_NET_WM_PID`).
    X11 {
        xprop: PathBuf,
        display: String,
        xauthority: Option<PathBuf>,
    },
}

impl Probe {
    /// This probe as the check a helper inside the session makes before every press: anything but proof that the game
    /// is focused refuses the key.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "staged: for the helper inside the isolated session; nothing in this build runs one"
        )
    )]
    pub fn guard(
        self,
        game_pid: u32,
    ) -> crate::autotune::research::scripted_input::seat_helper::FocusGuard {
        Box::new(move || self.game_is_focused(game_pid).is_ok())
    }

    /// Whether the compositor of the isolated session shows process `game_pid` as the focused window.
    pub fn game_is_focused(&self, game_pid: u32) -> Result<(), &'static str> {
        match self {
            Self::Sway { swaymsg, socket } => {
                let version = run(
                    swaymsg,
                    &["-t", "get_version"],
                    &[("SWAYSOCK", socket.as_os_str())],
                )?;
                if !sway_version_verified(&version) {
                    return Err("IsolatedCompositorPidUnverified");
                }
                game_is_focused(&query_tree(swaymsg, socket)?, game_pid)
            }
            Self::Hyprland {
                hyprctl,
                instance_signature,
                runtime_dir,
            } => {
                let env = [
                    (
                        "HYPRLAND_INSTANCE_SIGNATURE",
                        OsStr::new(instance_signature),
                    ),
                    ("XDG_RUNTIME_DIR", runtime_dir.as_os_str()),
                ];
                if !hyprland_version_verified(&run(hyprctl, &["-j", "version"], &env)?) {
                    return Err("IsolatedCompositorPidUnverified");
                }
                let json = run(hyprctl, &["-j", "activewindow"], &env)?;
                pins_to(
                    &hyprland_snapshot_from_activewindow_json(0, &json),
                    game_pid,
                )
            }
            Self::X11 {
                xprop,
                display,
                xauthority,
            } => x11_game_is_focused(game_pid, display, xauthority.as_deref(), |args, env| {
                run(xprop, args, env)
            }),
        }
    }
}

fn x11_game_is_focused(
    game_pid: u32,
    display: &str,
    xauthority: Option<&Path>,
    mut query: impl FnMut(&[&str], &[(&str, &OsStr)]) -> Result<String, &'static str>,
) -> Result<(), &'static str> {
    let mut env = vec![("DISPLAY", OsStr::new(display))];
    if let Some(file) = xauthority {
        env.push(("XAUTHORITY", file.as_os_str()));
    }
    let active = query(&["-root", "_NET_ACTIVE_WINDOW"], &env)?;
    let window = parse_x11_active_window_id(&active)
        .filter(|id| {
            id.strip_prefix("0x")
                .is_some_and(|hex| !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        })
        .ok_or("IsolatedFocusUnreadable")?;
    let properties = query(&["-id", &window, "_NET_WM_PID"], &env)?;
    match parse_x11_window_properties(&properties).pid {
        // `_NET_WM_PID` is whatever the client wrote. Naming another process disqualifies; naming
        // the game proves nothing until the server itself says who owns the window.
        Some(pid) if pid == game_pid => Err("IsolatedFocusClientAsserted"),
        Some(_) => Err("GameNotFocusedInTheIsolatedSession"),
        None => Err("IsolatedFocusUnattributed"),
    }
}

/// Ask the isolated session's compositor for its tree: `swaymsg -t get_tree` with only `SWAYSOCK` set to that session's
/// socket, bounded in time and size. `swaymsg` and the socket are absolute paths the operator named.
pub fn query_tree(swaymsg: &Path, socket: &Path) -> Result<String, &'static str> {
    run(
        swaymsg,
        &["-t", "get_tree"],
        &[("SWAYSOCK", socket.as_os_str())],
    )
}

/// Run one compositor query: the absolute program with exactly these arguments and environment, bounded in time and size.
fn run(program: &Path, args: &[&str], env: &[(&str, &OsStr)]) -> Result<String, &'static str> {
    if !program.is_absolute() || !program.is_file() || env.iter().any(|(_, value)| value.is_empty())
    {
        return Err("IsolatedFocusProbeUnusable");
    }
    let mut command = std::process::Command::new(program);
    command.args(args).env_clear();
    for (name, value) in env {
        command.env(name, value);
    }
    let mut child = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|_| "IsolatedFocusProbeUnusable")?;
    let mut stdout = child.stdout.take().ok_or("IsolatedFocusProbeUnusable")?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = (&mut stdout)
            .take(MAX_TREE_BYTES + 1)
            .read_to_end(&mut bytes);
        bytes
    });
    let deadline = std::time::Instant::now() + QUERY_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) | Err(_) => return Err("IsolatedFocusUnreadable"),
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("IsolatedFocusUnreadable");
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    let bytes = reader.join().map_err(|_| "IsolatedFocusUnreadable")?;
    if bytes.len() as u64 > MAX_TREE_BYTES {
        return Err("IsolatedFocusUnreadable");
    }
    String::from_utf8(bytes).map_err(|_| "IsolatedFocusUnreadable")
}

#[cfg(test)]
#[path = "isolated_focus_tests.rs"]
mod tests;
