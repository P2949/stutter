//! The disposable owned workload that live suites observe and mutate.
use super::*;

pub fn workload(
    seconds: u64,
    ready: &Path,
    descendants: bool,
    interactive_root: bool,
    wine_helper: bool,
    exit_on_stdin_eof: bool,
) -> anyhow::Result<()> {
    ensure!(
        (3..=600).contains(&seconds),
        "workload duration outside bound"
    );
    // The generator below burns a CPU for its whole duration whatever the caller is, so its own entry asks (A47-01).
    let admission = crate::pressure_gate::admit("the owned CPU workload")?;
    let deadline = Instant::now() + Duration::from_secs(seconds);
    ensure!(
        !(wine_helper && exit_on_stdin_eof),
        "a helper must not recursively launch helpers"
    );
    if exit_on_stdin_eof {
        std::thread::spawn(|| {
            use std::io::Read;
            let mut bytes = [0_u8; 1];
            loop {
                match std::io::stdin().read(&mut bytes) {
                    Ok(0) | Err(_) => std::process::exit(0),
                    Ok(_) => (),
                }
            }
        });
    }
    let _helper = if wine_helper {
        let child_ready = ready.with_extension("wine-helper");
        let mut child = OwnedChild(
            Command::new(std::env::current_exe()?.with_file_name("wineserver"))
                .args([
                    "live-workload",
                    "--exit-on-stdin-eof",
                    "--seconds",
                    &seconds.to_string(),
                    "--ready",
                ])
                .arg(&child_ready)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?,
        );
        let timeout = Instant::now() + Duration::from_secs(10);
        while !child_ready.exists() {
            ensure!(
                child.0.try_wait()?.is_none() && Instant::now() < timeout,
                "owned Wine-like helper failed readiness"
            );
            crate::live_acceptance::watch::pause(Duration::from_millis(10))?;
        }
        Some(child)
    } else {
        None
    };
    let mut children = Vec::new();
    if descendants {
        for index in 0..2 {
            let child_ready = ready.with_extension(format!("child-{index}"));
            let mut child = OwnedChild(
                Command::new("sh")
                    .args([
                        "-c",
                        "printf ready > \"$1\"; read -r stop",
                        "acceptance-child",
                    ])
                    .arg(&child_ready)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()?,
            );
            let ready_deadline = Instant::now() + Duration::from_secs(5);
            while !child_ready.exists() {
                ensure!(
                    child.0.try_wait()?.is_none(),
                    "descendant exited before readiness"
                );
                ensure!(
                    Instant::now() < ready_deadline,
                    "descendant readiness timed out"
                );
                crate::live_acceptance::watch::pause(Duration::from_millis(10))?;
            }
            // The parent's owned stdin writer remains open. Parent death closes
            // it in the kernel, so the child's read receives EOF and exits.
            children.push(child);
        }
    }
    let completed = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let published = completed.clone();
    let progress_path = ready.with_extension("progress");
    // Progress with its time, so that a harness can measure exactly its own window.
    let progress = std::thread::Builder::new()
        .name("accept-progress".into())
        .spawn(move || -> std::io::Result<()> {
            let started = Instant::now();
            let temporary = progress_path.with_extension("progress-tmp");
            while Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
                let iterations = published.load(std::sync::atomic::Ordering::Relaxed);
                let line = format!("{} {iterations}", started.elapsed().as_millis());
                fs::write(&temporary, line)?;
                fs::rename(&temporary, &progress_path)?;
            }
            Ok(())
        })?;
    let busy_stop = admission.flag();
    let busy = std::thread::Builder::new()
        .name("accept-busy".into())
        .spawn(move || {
            let mut value = 1_u64;
            let mut iterations = 0_u64;
            while Instant::now() < deadline && !busy_stop.load(std::sync::atomic::Ordering::Relaxed)
            {
                value = std::hint::black_box(value.wrapping_mul(1664525).wrapping_add(1013904223));
                iterations += 1;
                if iterations & 0xffff == 0 {
                    completed.store(iterations, std::sync::atomic::Ordering::Relaxed);
                }
            }
            iterations
        })?;
    let wake_stop = admission.flag();
    let wake = std::thread::Builder::new()
        .name("accept-wake".into())
        .spawn(move || {
            let mut wakes = 0_u64;
            while Instant::now() < deadline && !wake_stop.load(std::sync::atomic::Ordering::Relaxed)
            {
                std::thread::sleep(Duration::from_millis(1));
                std::hint::black_box(Instant::now());
                wakes += 1;
            }
            wakes
        })?;
    let temporary = ready.with_extension("tmp");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    serde_json::to_writer(
        &mut file,
        &json!({"pid":std::process::id(), "starttime_ticks":start_ticks(std::process::id())?}),
    )?;
    file.sync_all()?;
    fs::rename(temporary, ready)?;
    // A real event-loop-style root, used by service discovery. Its own wakeups are visible to
    // the production process scanner; no confidence or class is injected into the controller.
    if interactive_root {
        while Instant::now() < deadline && !admission.stopped() {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    let busy_iterations = busy
        .join()
        .map_err(|_| anyhow::anyhow!("busy workload panicked"))?;
    progress
        .join()
        .map_err(|_| anyhow::anyhow!("progress writer panicked"))??;
    let wake_count = wake
        .join()
        .map_err(|_| anyhow::anyhow!("wakeup workload panicked"))?;
    ensure!(
        !admission.stopped(),
        "the CPU load was withdrawn while it ran: the platform-health decision changed"
    );
    // Workload-side throughput for overhead acceptance; written once the run ended.
    fs::write(
        ready.with_extension("counts"),
        serde_json::to_vec(
            &json!({"busy_iterations":busy_iterations,"wake_count":wake_count,"seconds":seconds}),
        )?,
    )?;
    Ok(())
}
