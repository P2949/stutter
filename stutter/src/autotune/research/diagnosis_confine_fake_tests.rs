//! A scripted user manager over a fake process tree, for the D2 confinement tests. Nothing real is read or written.

use std::{
    fs::File,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use super::{ConfineHost, Confinement, RECORD_FILE, Settled, UnitCpuPort, UnitCpus, settle};
use crate::autotune::research::action_child::ChildTarget;

pub(crate) const SCOPE: &str = "app-steam-app1091500-77.scope";

pub(crate) struct Fake {
    pub name: String,
    pub unit: Option<UnitCpus>,
    pub writes: Vec<(String, Vec<u32>)>,
    pub set_fails: bool,
    pub clear_fails: bool,
    pub read_fails: bool,
    /// The property is taken but no thread follows.
    pub moves_nothing: bool,
    /// The request returns but the property is not there.
    pub records_nothing: bool,
    /// The property clears but threads stay where they were.
    pub keeps_masks: bool,
    status: std::path::PathBuf,
    original: String,
}

fn write_mask(status: &Path, cpus: &str) {
    std::fs::write(status, format!("Cpus_allowed_list:\t{cpus}\n")).unwrap();
}

struct Port(Arc<Mutex<Fake>>);

impl UnitCpuPort for Port {
    fn unit_of(&mut self, _pid: u32) -> anyhow::Result<String> {
        Ok(self.0.lock().unwrap().name.clone())
    }

    fn read(&mut self, _unit: &str) -> anyhow::Result<Option<UnitCpus>> {
        let fake = self.0.lock().unwrap();
        anyhow::ensure!(!fake.read_fails, "no reply");
        Ok(fake.unit.clone())
    }

    fn write(&mut self, unit: &str, cpus: &[u32]) -> anyhow::Result<()> {
        let mut fake = self.0.lock().unwrap();
        fake.writes.push((unit.to_owned(), cpus.to_vec()));
        anyhow::ensure!(!(fake.set_fails && !cpus.is_empty()), "refused");
        anyhow::ensure!(!(fake.clear_fails && cpus.is_empty()), "refused");
        if fake.records_nothing {
            return Ok(());
        }
        let moves = !fake.moves_nothing && !(cpus.is_empty() && fake.keeps_masks);
        if let Some(found) = fake.unit.as_mut() {
            found.allowed = cpus.to_vec();
        }
        if moves {
            let list: Vec<String> = cpus.iter().map(u32::to_string).collect();
            let list = if cpus.is_empty() {
                fake.original.clone()
            } else {
                list.join(",")
            };
            write_mask(&fake.status, &list);
        }
        Ok(())
    }
}

/// A game of one process and one thread (id 100) on CPUs 0-3, in its own Steam scope.
pub(crate) struct Rig {
    pub fake: Arc<Mutex<Fake>>,
    pub host: ConfineHost,
    root: tempfile::TempDir,
}

impl Rig {
    pub(crate) fn new() -> Self {
        Self::with_mask("0-3")
    }

    /// The same, with the game on `mask`.
    pub(crate) fn with_mask(mask: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let process = root.path().join("proc/100");
        let task = process.join("task/100");
        std::fs::create_dir_all(&task).unwrap();
        std::fs::create_dir(root.path().join("campaign")).unwrap();
        let stat = format!("100 (game) S 1 {}500 0\n", "0 ".repeat(17));
        std::fs::write(process.join("stat"), &stat).unwrap();
        std::fs::write(task.join("stat"), &stat).unwrap();
        let status = task.join("status");
        write_mask(&status, mask);
        let fake = Arc::new(Mutex::new(Fake {
            name: SCOPE.to_owned(),
            unit: Some(UnitCpus {
                invocation: "feed".to_owned(),
                allowed: Vec::new(),
                cpuset: true,
            }),
            writes: Vec::new(),
            set_fails: false,
            clear_fails: false,
            read_fails: false,
            moves_nothing: false,
            records_nothing: false,
            keeps_masks: false,
            status,
            original: mask.to_owned(),
        }));
        let mut host = ConfineHost::new(
            Box::new(Port(fake.clone())),
            &root.path().join("proc"),
            "this boot".to_owned(),
            crate::syscall::geteuid(),
            1_091_500,
        );
        host.pause = Duration::ZERO;
        Self { fake, host, root }
    }

    pub(crate) fn dir(&self) -> File {
        File::open(self.root.path().join("campaign")).unwrap()
    }

    pub(crate) fn game(&self) -> ChildTarget {
        ChildTarget {
            pid: stutter_core::ids::Pid::new(100),
            start_ticks: 500,
            uid: self.host.uid,
        }
    }

    pub(crate) fn apply(&self) -> Result<Confinement, &'static str> {
        Confinement::apply(&self.host, &self.dir(), "study", 1, &self.game(), &[1, 0])
    }

    pub(crate) fn settle(&self) -> Result<Settled, &'static str> {
        settle(&self.host, &self.dir())
    }

    pub(crate) fn unit(&self, change: impl FnOnce(&mut UnitCpus)) {
        change(self.fake.lock().unwrap().unit.as_mut().unwrap());
    }

    pub(crate) fn writes(&self) -> Vec<(String, Vec<u32>)> {
        self.fake.lock().unwrap().writes.clone()
    }

    pub(crate) fn mask(&self, tid: u32) -> String {
        let status = self.root.path().join(format!("proc/100/task/{tid}/status"));
        std::fs::read_to_string(status)
            .unwrap()
            .trim()
            .split_once(':')
            .unwrap()
            .1
            .trim()
            .to_owned()
    }

    pub(crate) fn add_thread(&self, tid: u32, cpus: &str) {
        let task = self.root.path().join(format!("proc/100/task/{tid}"));
        std::fs::create_dir(&task).unwrap();
        let stat = format!("{tid} (game) S 1 {}900 0\n", "0 ".repeat(17));
        std::fs::write(task.join("stat"), stat).unwrap();
        write_mask(&task.join("status"), cpus);
    }

    pub(crate) fn make_mask_unreadable(&self, tid: u32) {
        let status = self.root.path().join(format!("proc/100/task/{tid}/status"));
        std::fs::remove_file(&status).unwrap();
        std::fs::create_dir(status).unwrap();
    }

    pub(crate) fn make_stat_unreadable(&self, tid: u32) {
        let stat = self.root.path().join(format!("proc/100/task/{tid}/stat"));
        std::fs::remove_file(&stat).unwrap();
        std::fs::create_dir(stat).unwrap();
    }

    fn record(&self) -> std::path::PathBuf {
        self.root.path().join("campaign").join(RECORD_FILE)
    }

    pub(crate) fn record_exists(&self) -> bool {
        self.record().exists()
    }

    pub(crate) fn damage_record(&self, bytes: &[u8]) {
        std::fs::write(self.record(), bytes).unwrap();
    }
}
