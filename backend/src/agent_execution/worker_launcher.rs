//! Run Python with the user's filesystem and process permissions. Keep the
//! worker in its own process group for cancellation. Pass only the environment
//! it needs, so app credentials are not copied into the worker by default.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};

use crate::agent_execution::artifacts::SCRATCH_DIR;
use crate::runtime::command::{command, new_process_group};
use crate::runtime::user_path;

pub fn numba_cache_dir(workspace_dir: &Path) -> PathBuf {
    workspace_dir.join(SCRATCH_DIR).join(".numba")
}

pub(super) fn launch(
    python_bin: &Path,
    worker_script: &Path,
    workspace_dir: &Path,
) -> io::Result<Child> {
    let scratch = workspace_dir.join(SCRATCH_DIR);
    std::fs::create_dir_all(&scratch)?;
    let mut cmd = command(python_bin);
    cmd.arg(worker_script)
        .arg("--workspace")
        .arg(workspace_dir)
        .current_dir(&scratch)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    cmd.env_clear()
        .env("PYTHONUNBUFFERED", "1")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("MPLBACKEND", "Agg")
        .env("PYTHONNOUSERSITE", "1")
        .env("PATH", user_path::search_path())
        .env("TMPDIR", &scratch)
        .env("MPLCONFIGDIR", scratch.join(".matplotlib"))
        .env("NUMBA_CACHE_DIR", numba_cache_dir(workspace_dir))
        .env("LC_ALL", "en_US.UTF-8")
        // One BLAS thread. NumPy and SciPy each bundle an OpenBLAS that starts
        // a thread per core and spins it while idle: two pools of 32 busy
        // threads per worker, which a cell's small arrays never need and the
        // stage renderer beside it pays for.
        .env("OPENBLAS_NUM_THREADS", "1")
        .env("OMP_NUM_THREADS", "1")
        .env("MKL_NUM_THREADS", "1");
    // Cap glibc per-thread malloc arenas so concurrent workers return freed
    // audio/MERT scratch buffers to the OS instead of retaining 100+ MB each.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    cmd.env("MALLOC_ARENA_MAX", "2");

    if let Some(home) = dirs::home_dir() {
        cmd.env("HOME", &home);
        #[cfg(windows)]
        cmd.env("USERPROFILE", &home);
    }
    #[cfg(windows)]
    {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        cmd.env("SystemRoot", &root)
            .env("WINDIR", &root)
            .env("TEMP", &scratch)
            .env("TMP", &scratch);
        for key in ["APPDATA", "LOCALAPPDATA", "PATHEXT"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
    }
    new_process_group(&mut cmd).spawn()
}
