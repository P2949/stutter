//! The wait loop every recording, overhead and load action shares ends a running command when the campaign cancels it.
//! The leaf is a plain directory, so this needs neither privilege nor a delegated cgroup.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use super::*;
use crate::tests::{Scratch, authorization};

#[test]
fn a_cancelled_command_is_ended_and_no_later_one_starts() {
    let scratch = Scratch::new("cancel-in-flight");
    let repository = scratch.path().join("repo");
    let leaf = scratch.path().join("leaf");
    std::fs::create_dir_all(&leaf).unwrap();
    std::fs::write(leaf.join("cgroup.procs"), b"").unwrap();
    let mut auth = authorization(&repository.to_string_lossy());
    auth.path_env = std::env::var("PATH").unwrap_or_default();
    let campaign = helpers::campaign_dir(&auth);
    std::fs::create_dir_all(&campaign).unwrap();
    let plan = |label: &str| PlannedCommand {
        program: "sleep".into(),
        args: vec!["60".to_owned()],
        cwd: scratch.path().to_path_buf(),
        attempt_dir: campaign.join(label),
        raw: campaign.join(label),
        path_env: auth.path_env.clone(),
        cargo_home: None,
    };
    let executor = Arc::new(SystemExecutor::new(false, scratch.path().join("run")));
    let run = |label: &str| {
        executor.run_planned(
            &auth,
            &plan(label),
            label,
            Default::default(),
            Duration::from_secs(30),
            Some(&leaf),
        )
    };
    let canceller = {
        let executor = executor.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            executor.request_cancel();
        })
    };
    let started = Instant::now();
    let error = run("in-flight").unwrap_err();
    canceller.join().unwrap();
    assert!(error.1.contains("was cancelled"), "{}", error.1);
    assert!(started.elapsed() < Duration::from_secs(20), "it ran on");
    // Cancellation stays: nothing further is launched for this executor.
    let error = run("afterwards").unwrap_err();
    assert!(error.1.contains("cancelled before launch"), "{}", error.1);
    assert!(!campaign.join("afterwards").exists());
}
