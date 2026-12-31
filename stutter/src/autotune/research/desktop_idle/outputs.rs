//! One read of the compositor's outputs through `zwlr_output_manager_v1`. Nothing is configured:
//! only the manager's advertised state is read, on the same authenticated compositor connection
//! rules as the idle observer.
use std::{collections::HashMap, net::Shutdown, os::unix::net::UnixStream, time::Duration};

use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum, backend::ObjectId, event_created_child,
    protocol::wl_registry,
};
use wayland_protocols_wlr::output_management::v1::client::{
    zwlr_output_head_v1::{self, ZwlrOutputHeadV1},
    zwlr_output_manager_v1::{self, ZwlrOutputManagerV1},
    zwlr_output_mode_v1::{self, ZwlrOutputModeV1},
};

use super::connect;
use crate::autotune::research::display_state::{DisplaySnapshot, OutputState};

const TIMEOUT: Duration = Duration::from_secs(3);
const MAX_OBJECTS: usize = 4096;

#[derive(Clone, Copy, Default)]
struct Mode {
    width: u32,
    height: u32,
    refresh: u32,
}

#[derive(Default)]
struct Head {
    state: Option<OutputState>,
    current: Option<ObjectId>,
}

#[derive(Default)]
struct State {
    manager: Option<(u32, u32)>,
    heads: HashMap<ObjectId, Head>,
    modes: HashMap<ObjectId, Mode>,
    done: bool,
    overflow: bool,
}

impl State {
    fn output(&mut self, head: ObjectId) -> &mut OutputState {
        self.heads
            .entry(head)
            .or_default()
            .state
            .get_or_insert_with(|| OutputState {
                connector: String::new(),
                make: String::new(),
                model: String::new(),
                enabled: false,
                width: 0,
                height: 0,
                refresh_millihertz: 0,
                adaptive_sync: None,
                x: 0,
                y: 0,
                transform: 0,
                scale_thousandths: 0,
            })
    }

    fn snapshot(self) -> anyhow::Result<DisplaySnapshot> {
        anyhow::ensure!(self.done, "the compositor did not finish listing outputs");
        anyhow::ensure!(!self.overflow, "too many output objects");
        let mut outputs = Vec::new();
        for head in self.heads.into_values() {
            let Some(mut output) = head.state else {
                continue;
            };
            if output.enabled {
                let mode = head
                    .current
                    .and_then(|id| self.modes.get(&id))
                    .ok_or_else(|| anyhow::anyhow!("an enabled output has no current mode"))?;
                (output.width, output.height) = (mode.width, mode.height);
                output.refresh_millihertz = mode.refresh;
            } else {
                // What a disabled output last showed is not part of the display state.
                (
                    output.x,
                    output.y,
                    output.transform,
                    output.scale_thousandths,
                ) = (0, 0, 0, 0);
                output.adaptive_sync = None;
            }
            outputs.push(output);
        }
        DisplaySnapshot::new(outputs)
    }
}

fn text(value: String) -> String {
    value.chars().take(64).collect()
}

fn positive(value: i32) -> u32 {
    u32::try_from(value).unwrap_or(0)
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "zwlr_output_manager_v1"
        {
            state.manager = Some((name, version));
        }
    }
}

impl Dispatch<ZwlrOutputManagerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwlrOutputManagerV1,
        event: zwlr_output_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_output_manager_v1::Event::Head { head } => {
                if state.heads.len() < MAX_OBJECTS {
                    state.output(head.id());
                } else {
                    state.overflow = true;
                }
            }
            zwlr_output_manager_v1::Event::Done { .. } => state.done = true,
            _ => {}
        }
    }

    event_created_child!(State, ZwlrOutputManagerV1, [
        zwlr_output_manager_v1::EVT_HEAD_OPCODE => (ZwlrOutputHeadV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputHeadV1, ()> for State {
    fn event(
        state: &mut Self,
        head: &ZwlrOutputHeadV1,
        event: zwlr_output_head_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwlr_output_head_v1::Event;
        let id = head.id();
        match event {
            Event::Name { name } => state.output(id).connector = text(name),
            Event::Make { make } => state.output(id).make = text(make),
            Event::Model { model } => state.output(id).model = text(model),
            Event::Enabled { enabled } => state.output(id).enabled = enabled != 0,
            Event::Position { x, y } => {
                let output = state.output(id);
                (output.x, output.y) = (x, y);
            }
            Event::Transform {
                transform: WEnum::Value(transform),
            } => state.output(id).transform = transform.into(),
            Event::Scale { scale } => {
                state.output(id).scale_thousandths = (scale * 1000.0).round() as u32;
            }
            Event::AdaptiveSync {
                state: WEnum::Value(sync),
            } => {
                state.output(id).adaptive_sync =
                    Some(sync == zwlr_output_head_v1::AdaptiveSyncState::Enabled);
            }
            Event::CurrentMode { mode } => {
                state.heads.entry(id).or_default().current = Some(mode.id());
            }
            Event::Finished => {
                state.heads.remove(&id);
            }
            _ => {}
        }
    }

    event_created_child!(State, ZwlrOutputHeadV1, [
        zwlr_output_head_v1::EVT_MODE_OPCODE => (ZwlrOutputModeV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputModeV1, ()> for State {
    fn event(
        state: &mut Self,
        mode: &ZwlrOutputModeV1,
        event: zwlr_output_mode_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.modes.len() >= MAX_OBJECTS && !state.modes.contains_key(&mode.id()) {
            state.overflow = true;
            return;
        }
        let entry = state.modes.entry(mode.id()).or_default();
        match event {
            zwlr_output_mode_v1::Event::Size { width, height } => {
                (entry.width, entry.height) = (positive(width), positive(height));
            }
            zwlr_output_mode_v1::Event::Refresh { refresh } => entry.refresh = positive(refresh),
            _ => {}
        }
    }
}

fn read(stream: UnixStream) -> anyhow::Result<DisplaySnapshot> {
    stream.set_nonblocking(false)?;
    let connection = Connection::from_socket(stream)?;
    let mut queue = connection.new_event_queue::<State>();
    let handle = queue.handle();
    let registry = connection.display().get_registry(&handle, ());
    let mut state = State::default();
    queue.roundtrip(&mut state)?;
    let (name, version) = state
        .manager
        .ok_or_else(|| anyhow::anyhow!("the compositor has no output manager"))?;
    // Version 4 is the first that reports adaptive sync.
    anyhow::ensure!(
        version >= 4,
        "the output manager does not report adaptive sync"
    );
    let _manager = registry.bind::<ZwlrOutputManagerV1, _, _>(name, 4, &handle, ());
    queue.roundtrip(&mut state)?;
    state.snapshot()
}

async fn observe(uid: u32) -> anyhow::Result<DisplaySnapshot> {
    let session = crate::autotune::research::host::active_wayland_session(uid)?;
    let compositor = connect::active_compositor(uid, &session).await?;
    let stream = compositor.stream.try_clone()?;
    let cancel = compositor.stream.try_clone()?;
    let mut reader = tokio::task::spawn_blocking(move || read(stream));
    let snapshot = match tokio::time::timeout(TIMEOUT, &mut reader).await {
        Ok(joined) => joined??,
        Err(_) => {
            // Unblocks the reader thread, so it does not outlive the probe.
            cancel.shutdown(Shutdown::Both)?;
            let _ = reader.await;
            anyhow::bail!("the compositor did not list its outputs in time");
        }
    };
    compositor.revalidate(uid, &session).await?;
    Ok(snapshot)
}

/// Reads the outputs of the user's active graphical session. Safe to call from any thread,
/// including one driving an asynchronous runtime: it runs its own on a fresh thread.
pub(crate) fn observe_displays(uid: u32) -> anyhow::Result<DisplaySnapshot> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(observe(uid))
            })
            .join()
            .map_err(|_| anyhow::anyhow!("the display probe panicked"))?
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads the live compositor. Run by hand: `cargo test ... -- --ignored live_outputs`.
    #[test]
    #[ignore = "needs the user's running compositor"]
    fn live_outputs() {
        let snapshot = observe_displays(crate::syscall::geteuid()).unwrap();
        println!("{}", serde_json::to_string_pretty(&snapshot).unwrap());
    }
}
