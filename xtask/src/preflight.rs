use std::{env, process::Command as ProcessCommand};

use anyhow::{Context, bail};

use crate::process::{check_prebuilt_bpf_object, check_program_on_path};

pub fn run_preflight() -> anyhow::Result<()> {
    check_program_on_path(
        "cargo",
        "install Rust with rustup, then run this command from the repository root",
    )?;
    if env::var_os("STUTTER_USE_PREBUILT_BPF").as_deref() == Some(std::ffi::OsStr::new("1")) {
        check_prebuilt_bpf_object()?;
    } else {
        check_program_on_path(
            "bpf-linker",
            "install it with `cargo install bpf-linker`, or build stutter with STUTTER_USE_PREBUILT_BPF=1 and STUTTER_BPF_OBJECT=/path/to/stutter",
        )?;
    }

    let toolchain = crate::process::rustup_toolchain();
    let output = if let Some(path) = crate::process::executable_on_path("rustup") {
        println!("rustup OK: {}", path.display());
        let output = ProcessCommand::new("rustup")
            .args(["run", toolchain.as_str(), "rustc", "--version"])
            .output()
            .with_context(|| format!("failed to query rustup toolchain `{toolchain}`"))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!(
                "rustup toolchain `{}` is not usable: {}. Install it with `rustup toolchain install {}` and include rust-src/rustfmt/clippy components.",
                toolchain,
                stderr.trim(),
                toolchain
            );
        }
        output
    } else {
        check_program_on_path(
            "rustc",
            "install Rust or include rustc on PATH so the configured toolchain can be checked",
        )?;
        let output = ProcessCommand::new("rustc")
            .arg("--version")
            .env("RUSTUP_TOOLCHAIN", toolchain.as_str())
            .output()
            .context("failed to query rustc version")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("rustc on PATH is not usable: {}", stderr.trim());
        }
        output
    };

    check_components(&toolchain)?;

    let version = String::from_utf8_lossy(&output.stdout);
    println!("toolchain `{toolchain}` OK: {}", version.trim());
    println!(
        "preflight OK: build as your normal user, then run the built binary with sudo/doas when eBPF loading needs privileges"
    );
    Ok(())
}

/// Runs one component of the toolchain; one that is missing or exits non-zero is not ready.
fn run_component(toolchain: &str, program: &str, args: &[&str]) -> anyhow::Result<String> {
    let output = ProcessCommand::new(program)
        .args(args)
        .env("RUSTUP_TOOLCHAIN", toolchain)
        .output()
        .with_context(|| format!("failed to run `{program}` for toolchain `{toolchain}`"))?;
    if !output.status.success() {
        bail!(
            "`{program}` is not usable for toolchain `{toolchain}`: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The eBPF build compiles `core` from source, and the gates format with `rustfmt`.
fn check_components(toolchain: &str) -> anyhow::Result<()> {
    let run = |program: &str, args: &[&str]| run_component(toolchain, program, args);
    run("rustfmt", &["--version"])?;
    if env::var_os("STUTTER_USE_PREBUILT_BPF").as_deref() != Some(std::ffi::OsStr::new("1")) {
        let sysroot = run("rustc", &["--print", "sysroot"])?;
        require_rust_src(std::path::Path::new(&sysroot))?;
    }
    Ok(())
}

fn require_rust_src(sysroot: &std::path::Path) -> anyhow::Result<()> {
    let core = sysroot.join("lib/rustlib/src/rust/library/core");
    if !core.is_dir() {
        bail!("rust-src is not installed: {} is missing", core.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_component_that_is_missing_or_fails_is_not_ready_and_one_that_runs_is() {
        let missing = super::run_component("t", "stutter-no-such-component", &[]).unwrap_err();
        assert!(format!("{missing:#}").contains("failed to run"));
        let failing = super::run_component("t", "false", &[]).unwrap_err();
        assert!(format!("{failing:#}").contains("is not usable for toolchain"));
        assert!(super::run_component("t", "true", &[]).is_ok());
    }

    #[test]
    fn a_sysroot_without_rust_src_is_not_ready() {
        assert!(super::require_rust_src(std::path::Path::new("/nonexistent")).is_err());
    }
}
