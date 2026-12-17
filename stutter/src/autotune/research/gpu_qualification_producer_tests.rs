use std::{cell::Cell, path::PathBuf};

use stutter_core::ids::Pid;

use super::*;
use crate::autotune::research::gpu_qualification::{
    capture_identity,
    tests::{device, summary},
};

const BOOT: &str = "255a1b3b-5f48-4bcb-b296-8a1ba23e2583";
const PID: u32 = 4242;
const NOW: u64 = 1_800_000_000;

struct Machine {
    _root: tempfile::TempDir,
    proc_root: PathBuf,
    device: PathBuf,
    evidence: PathBuf,
    /// Milliseconds since the machine's imagined boot; the wall clock follows it.
    boot_ms: Cell<u64>,
    gfx_ns: Cell<u64>,
}

impl Machine {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let device = device(root.path(), "0mV");
        let proc_root = root.path().join("proc");
        let evidence = root.path().join("evidence");
        std::fs::create_dir_all(proc_root.join(PID.to_string()).join("fdinfo")).unwrap();
        std::fs::create_dir_all(&evidence).unwrap();
        let machine = Self {
            _root: root,
            proc_root,
            device,
            evidence,
            boot_ms: Cell::new(1_000_000),
            gfx_ns: Cell::new(0),
        };
        machine.process(900);
        machine.client();
        machine
    }

    fn process(&self, start_ticks: u64) {
        let fields = vec!["0"; 18].join(" ");
        std::fs::write(
            self.proc_root.join(PID.to_string()).join("stat"),
            format!("{PID} (game) S {fields} {start_ticks} 0"),
        )
        .unwrap();
    }

    /// Two descriptors of one DRM client, which is counted once.
    fn client(&self) {
        let text = format!(
            "drm-driver:\tamdgpu\ndrm-client-id:\t5\ndrm-pdev:\t0000:03:00.0\ndrm-engine-gfx:\t{} ns\n",
            self.gfx_ns.get()
        );
        for name in ["3", "4"] {
            std::fs::write(
                self.proc_root
                    .join(PID.to_string())
                    .join("fdinfo")
                    .join(name),
                &text,
            )
            .unwrap();
        }
    }

    fn identity(&self) -> ConfigIdentity {
        capture_identity(&self.device, "6.18.57", BTreeMap::new()).unwrap()
    }

    /// Play for `seconds` at `busy_percent` of the GPU and keep the capture under `name`.
    fn play(&self, name: &str, seconds: u64, busy_percent: u64) -> Capture {
        let request = CaptureRequest {
            run_id: name.to_owned(),
            pid: Pid::from(PID),
            seconds,
            game_app_id: 1_091_500,
            game_build: "27201887".into(),
            tool: "ge".into(),
            boot_id: BOOT.into(),
            proc_root: &self.proc_root,
            device: &self.device,
        };
        let mut clock = || {
            Some((
                NOW - 100_000 + self.boot_ms.get() / 1000,
                self.boot_ms.get(),
            ))
        };
        let taken = capture(&request, &|| Ok(self.identity()), &mut clock, &mut || {
            self.boot_ms.set(self.boot_ms.get() + 1000);
            self.gfx_ns
                .set(self.gfx_ns.get() + busy_percent * 10_000_000);
            self.client();
        })
        .unwrap();
        // The machine idles between runs.
        self.boot_ms.set(self.boot_ms.get() + 60_000);
        std::fs::write(
            self.evidence.join(name),
            serde_json::to_vec(&taken).unwrap(),
        )
        .unwrap();
        taken
    }

    /// Four benchmarked launches and one ten-minute stretch of ordinary play.
    fn programme(&self, busy_percent: u64) -> Vec<RunInput> {
        let mut inputs: Vec<_> = (0..4)
            .map(|n| {
                let name = format!("bench-{n}.capture");
                self.play(&name, 70, busy_percent);
                let summary_file = format!("bench-{n}.json");
                std::fs::write(self.evidence.join(&summary_file), summary(60.0, 58.0)).unwrap();
                RunInput {
                    capture_file: name,
                    summary_file: Some(summary_file),
                }
            })
            .collect();
        self.play("play.capture", 600, busy_percent);
        inputs.push(RunInput {
            capture_file: "play.capture".into(),
            summary_file: None,
        });
        inputs
    }

    fn assemble(&self, inputs: &[RunInput], events: u32) -> (Receipt, Status) {
        assemble(&self.evidence, &self.identity(), inputs, NOW, &mut |_| {
            Ok(events)
        })
        .unwrap()
    }

    fn judge(&self, receipt: &Receipt, long_seconds: u32) -> Status {
        let mut wanted = receipt.envelope.clone();
        wanted.long_session = true;
        wanted.max_attempt_seconds = long_seconds;
        verify(
            Some(&serde_json::to_vec(receipt).unwrap()),
            &Ok(self.identity()),
            NOW,
            &self.evidence,
            Some(&wanted),
            &mut |_| Ok(0),
        )
    }
}

#[test]
fn watched_runs_assemble_into_a_receipt_that_covers_twice_the_loaded_stretch() {
    let machine = Machine::new();
    let inputs = machine.programme(90);
    let (receipt, status) = machine.assemble(&inputs, 0);
    assert_eq!(status, Status::Qualified, "{}", receipt.claimed_outcome);
    assert_eq!(receipt.sustained_seconds, 4 * 60 + 600);
    assert_eq!(machine.judge(&receipt, 1_200), Status::Qualified);
    assert_eq!(machine.judge(&receipt, 1_201), Status::OutsideEnvelope);
}

#[test]
fn idle_play_a_fault_in_the_journal_or_an_edited_capture_does_not_qualify() {
    let machine = Machine::new();
    let inputs = machine.programme(20);
    let (receipt, status) = machine.assemble(&inputs, 0);
    assert!(!status.is_qualified());
    assert!(receipt.claimed_outcome.starts_with("refused"));

    let machine = Machine::new();
    let inputs = machine.programme(90);
    assert!(!machine.assemble(&inputs, 1).1.is_qualified());
    let (receipt, status) = machine.assemble(&inputs, 0);
    assert!(status.is_qualified());
    let path = machine.evidence.join("play.capture");
    let mut edited: Capture = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    edited.samples.truncate(100);
    std::fs::write(&path, serde_json::to_vec(&edited).unwrap()).unwrap();
    assert!(!machine.judge(&receipt, 600).is_qualified());
}

#[test]
fn a_capture_ends_with_its_process_and_a_copied_run_is_not_a_second_run() {
    let machine = Machine::new();
    let request = CaptureRequest {
        run_id: "gone".into(),
        pid: Pid::from(PID),
        seconds: 30,
        game_app_id: 1,
        game_build: "b".into(),
        tool: "t".into(),
        boot_id: BOOT.into(),
        proc_root: &machine.proc_root,
        device: &machine.device,
    };
    let mut clock = || Some((NOW, machine.boot_ms.get()));
    let mut waits = 0;
    let taken = capture(
        &request,
        &|| Ok(machine.identity()),
        &mut clock,
        &mut || {
            machine.boot_ms.set(machine.boot_ms.get() + 1000);
            waits += 1;
            if waits == 3 {
                machine.process(901);
            }
        },
    )
    .unwrap();
    assert_eq!(taken.samples.len(), 3);

    machine.process(900);
    let mut inputs = machine.programme(90);
    inputs[1] = RunInput {
        capture_file: inputs[0].capture_file.clone(),
        summary_file: inputs[0].summary_file.clone(),
    };
    assert!(!machine.assemble(&inputs, 0).1.is_qualified());
}
