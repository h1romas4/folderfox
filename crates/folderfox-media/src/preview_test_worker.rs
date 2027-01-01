//! The preview worker for tests, of this crate and of the ones above it
//! (feature `test-util`): the prebuilt one, or built here once.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::trusted_worker_path;

pub(super) fn worker_path() -> PathBuf {
    // The outcome, failure too, is kept: a failed build is not run again
    // by every following test (on a fresh CI machine that took hours).
    static PATH: std::sync::OnceLock<Result<PathBuf, String>> = std::sync::OnceLock::new();
    PATH.get_or_init(|| std::panic::catch_unwind(build_worker).map_err(|e| {
        e.downcast_ref::<&str>().map(|s| s.to_string())
            .or_else(|| e.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "building folderfox-preview-worker failed".into())
    }))
    .clone()
    .unwrap_or_else(|e| panic!("{e}"))
}

fn build_worker() -> PathBuf {
    {
        // When CI already built the worker in a dedicated step, reuse it directly
        // without spawning a nested `cargo build` that contends on the target lock.
        if let Some(val) = std::env::var_os("FOLDERFOX_PREBUILT_WORKER") {
            let explicit = PathBuf::from(&val);
            if explicit.is_file() {
                return explicit;
            }
            if let Some(exe) = trusted_worker_path().filter(|p| p.is_file()) {
                return exe;
            }
        }
        // Local dev runs: build so the binary next to the test exe cannot predate test hooks.
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../folderfox-preview-worker/Cargo.toml");
        let target_dir = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"));
        let out = Command::new(cargo)
            .arg("build")
            .arg("--manifest-path")
            .arg(&manifest)
            .arg("--target-dir")
            .arg(&target_dir)
            .args(["--locked", "--message-format=json"])
            .stderr(Stdio::inherit())
            .output()
            .expect("run cargo build");
        assert!(out.status.success(), "building folderfox-preview-worker failed");
        let text = String::from_utf8_lossy(&out.stdout);
        text.lines()
            .filter(|l| l.contains("\"name\":\"folderfox-preview-worker\""))
            .filter_map(|l| {
                let rest = l.split("\"executable\":\"").nth(1)?;
                Some(PathBuf::from(rest.split('"').next()?))
            })
            .next_back()
            .or_else(trusted_worker_path)
            .expect("worker executable path")
    }
}
