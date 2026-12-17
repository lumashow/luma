use crate::runtime::command::command;
use crate::usage::{Event, Usage};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Instant;
use tokio::sync::watch;

const PY_MIN_VERSION: (u32, u32) = (3, 12);
const PY_MAX_VERSION_EXCLUSIVE: (u32, u32) = (3, 13);

const REQUIREMENT_FILES: &[(&str, &str)] = &[
    (
        "requirements.txt",
        include_str!("../../python/requirements.txt"),
    ),
    (
        "consonance-ACE/requirements.txt",
        include_str!("../../python/consonance-ACE/requirements.txt"),
    ),
    (
        "mert/requirements.txt",
        include_str!("../../python/mert/requirements.txt"),
    ),
    (
        "n2n/requirements.txt",
        include_str!("../../python/n2n/requirements.txt"),
    ),
    (
        "classifier/requirements.txt",
        include_str!("../../python/classifier/requirements.txt"),
    ),
    (
        "genre/requirements.txt",
        include_str!("../../python/genre/requirements.txt"),
    ),
];

// Rows are ordered highest-first;
// the first row whose requirements are met by the machine wins.
//
// To support a new PyTorch CUDA tier (e.g. cu130), add one row here.
// New GPU architectures (e.g. sm_130) work automatically as long as
// their sm value exceeds the min_sm of an existing tier.

struct CudaTier {
    /// PyTorch index tag, e.g. "cu128".
    index_tag: &'static str,
    torch_version: &'static str,
    /// torchvision version paired with `torch_version`. Must come from the
    /// same wheel index as torch — torchvision links against torch's C++ ABI,
    /// so a mismatched build (e.g. PyPI CPU torchvision against a cu128 torch)
    /// fails at op-registration time with "torchvision::nms does not exist".
    torchvision_version: &'static str,
    /// Minimum CUDA driver version reported by nvidia-smi.
    min_cuda: (u32, u32),
    /// Minimum compute capability (major*10 + minor).
    /// Wheels from this tier ship kernels for this SM and above.
    min_sm: u32,
}

const CUDA_TIERS: &[CudaTier] = &[
    CudaTier {
        index_tag: "cu128",
        torch_version: "2.8.0",
        torchvision_version: "0.23.0",
        min_cuda: (12, 8),
        min_sm: 75,
    },
    CudaTier {
        index_tag: "cu126",
        torch_version: "2.8.0",
        torchvision_version: "0.23.0",
        min_cuda: (12, 6),
        min_sm: 50,
    },
    CudaTier {
        index_tag: "cu124",
        torch_version: "2.6.0",
        torchvision_version: "0.21.0",
        min_cuda: (12, 4),
        min_sm: 50,
    },
    CudaTier {
        index_tag: "cu118",
        torch_version: "2.6.0",
        torchvision_version: "0.21.0",
        min_cuda: (11, 8),
        min_sm: 35,
    },
];

const TORCH_DEFAULT_VERSION: &'static str = "2.6.0";
const TORCHVISION_DEFAULT_VERSION: &'static str = "0.21.0";

struct TorchInstall {
    packages: Vec<String>,
    index_url: Option<String>,
    /// Which build it is: PyTorch's own default, or a CUDA tier.
    build: &'static str,
    /// Stable label for the requirements hash.
    label: String,
}

impl TorchInstall {
    fn default_pypi() -> Self {
        Self {
            packages: vec![
                format!("torch=={TORCH_DEFAULT_VERSION}"),
                format!("torchaudio=={TORCH_DEFAULT_VERSION}"),
                format!("torchvision=={TORCHVISION_DEFAULT_VERSION}"),
            ],
            index_url: None,
            build: "default",
            label: format!("default-{TORCH_DEFAULT_VERSION}-tv{TORCHVISION_DEFAULT_VERSION}"),
        }
    }

    fn cuda(tier: &CudaTier) -> Self {
        let v = tier.torch_version;
        let tv = tier.torchvision_version;
        Self {
            packages: vec![
                format!("torch=={v}"),
                format!("torchaudio=={v}"),
                format!("torchvision=={tv}"),
            ],
            index_url: Some(format!(
                "https://download.pytorch.org/whl/{}",
                tier.index_tag
            )),
            build: tier.index_tag,
            label: format!("{}-{v}-tv{tv}", tier.index_tag),
        }
    }
}

/// Every worker launch calls this, several at once, while other workers'
/// interpreters may be reading the script. A script that is already there is
/// left alone, because Windows refuses to replace a file somebody has open. A
/// new one is written beside its path and then moved onto it, so a reader sees
/// the old script or the new one, never a file another launch has just
/// truncated.
pub fn ensure_worker_script_at(
    cache_dir: &Path,
    script_name: &str,
    source: &str,
) -> Result<PathBuf, String> {
    fs::create_dir_all(cache_dir)
        .map_err(|e| format!("Failed to create cache dir {}: {}", cache_dir.display(), e))?;

    let script_path = cache_dir.join(script_name);
    let failed = |e: &dyn std::fmt::Display| {
        format!(
            "Failed to write python worker {}: {e}",
            script_path.display()
        )
    };
    static DEPLOY: Mutex<()> = Mutex::new(());
    let _deploying = DEPLOY.lock().map_err(|_| "Worker script lock poisoned")?;
    if fs::read(&script_path).is_ok_and(|there| there == source.as_bytes()) {
        return Ok(script_path);
    }
    let mut staged = tempfile::NamedTempFile::new_in(cache_dir).map_err(|e| failed(&e))?;
    io::Write::write_all(&mut staged, source.as_bytes()).map_err(|e| failed(&e))?;
    staged.persist(&script_path).map_err(|e| failed(&e))?;
    Ok(script_path)
}

/// Marker file a copied resource dir carries: the SHA256 of the source dir's
/// contents. We re-copy when the hash drifts so vendored package updates
/// (e.g. `n2n/infer.py`) reach the user's cache automatically instead of
/// silently presenting stale module signatures to workers.
///
/// The marker is written into the copy before the copy is moved into place,
/// so a dir that carries it is complete. Copies made before that carry
/// `.luma_resource_hash` instead, which a partial copy could carry too, so
/// they are copied again.
const RESOURCE_MARKER: &str = ".luma_resource_complete";

/// Where a python resource may be: the installed bundle's copy, then the
/// source tree's.
fn python_resource_candidates(resource_dir: Option<&Path>, relative: &str) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(resource_dir) = resource_dir {
        candidates.push(resource_dir.join("python").join(relative));
    }
    candidates.push(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("python")
            .join(relative),
    );
    candidates
}

/// Whether this build has the python resource at all. An optional worker
/// (the light model) is offered only when it does.
#[must_use]
pub fn has_python_resource(resource_dir: Option<&Path>, relative: &str) -> bool {
    python_resource_candidates(resource_dir, relative)
        .iter()
        .any(|path| path.exists())
}

pub fn ensure_python_resource_dir_at(
    cache_dir: &Path,
    resource_dir: Option<&Path>,
    relative: &str,
) -> Result<PathBuf, String> {
    let dest_root = cache_dir.join(relative);

    let candidates = python_resource_candidates(resource_dir, relative);
    let source_root = candidates.iter().find(|p| p.exists()).ok_or_else(|| {
        format!(
            "Missing bundled python resource '{}'; tried: {}",
            relative,
            candidates
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;

    let source_hash = compute_dir_hash(source_root)
        .map_err(|e| format!("Failed to hash source resource dir: {e}"))?;
    let marker = dest_root.join(RESOURCE_MARKER);

    // Every worker launch deploys its resources, several at once. One deploy
    // at a time in this process, so none of them replaces a copy that another
    // has just put in place.
    static DEPLOY: Mutex<()> = Mutex::new(());
    let _deploying = DEPLOY.lock().map_err(|_| "Resource deploy lock poisoned")?;
    if fs::read_to_string(&marker).ok().as_deref() == Some(source_hash.as_str()) {
        return Ok(dest_root);
    }

    // Copy beside the destination, mark the copy complete, then move it into
    // place: a deploy cut short leaves a stray directory, never a partial copy
    // that a marker vouches for.
    let failed = |what: &str, e: io::Error| {
        format!(
            "Failed to {what} cached resource {}: {e}",
            dest_root.display()
        )
    };
    fs::create_dir_all(cache_dir).map_err(|e| failed("stage", e))?;
    // A deploy killed mid-copy (a quit, a crash) leaves its staged or retired
    // copy behind, about 100 MB for `n2n`. Clear those first: only entries
    // named with this resource's own `.{relative}.` prefix, beside it.
    let leftovers = format!(".{relative}.");
    for entry in fs::read_dir(cache_dir).map_err(|e| failed("stage", e))? {
        let entry = entry.map_err(|e| failed("stage", e))?;
        if entry.file_name().to_string_lossy().starts_with(&leftovers)
            && entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
    let staged = tempfile::Builder::new()
        .prefix(&leftovers)
        .tempdir_in(cache_dir)
        .map_err(|e| failed("stage", e))?;
    copy_dir_recursive(source_root, staged.path()).map_err(|e| failed("copy", e))?;
    fs::write(staged.path().join(RESOURCE_MARKER), source_hash.as_bytes())
        .map_err(|e| failed("mark", e))?;
    // The old copy moves aside and is deleted only once the new one is in
    // place, when `retired` drops; if placing fails, it moves back.
    let retired = if dest_root.exists() {
        let retired = tempfile::Builder::new()
            .prefix(&format!("{leftovers}retired."))
            .tempdir_in(cache_dir)
            .map_err(|e| failed("retire", e))?;
        fs::rename(&dest_root, retired.path().join(relative)).map_err(|e| failed("retire", e))?;
        Some(retired)
    } else {
        None
    };
    if let Err(e) = fs::rename(staged.path(), &dest_root) {
        if let Some(retired) = &retired {
            let _ = fs::rename(retired.path().join(relative), &dest_root);
        }
        return Err(failed("place", e));
    }
    Ok(dest_root)
}

pub(crate) fn deployed_resource_hash(deployed: &Path) -> Option<String> {
    fs::read_to_string(deployed.join(RESOURCE_MARKER)).ok()
}

/// Hash of every file under `root`: each file contributes its relative path
/// + raw bytes (null-separated to keep concatenation unambiguous). Used as
/// a cheap manifest so we can detect when a vendored python package has
/// changed and re-copy into the user's cache.
fn compute_dir_hash(root: &Path) -> io::Result<String> {
    let mut files: Vec<PathBuf> = Vec::new();
    collect_files(root, root, &mut files)?;
    files.sort();
    let mut hasher = Sha256::new();
    for rel in &files {
        let bytes = fs::read(root.join(rel))?;
        hasher.update(rel.to_string_lossy().as_bytes());
        hasher.update([0u8]);
        hasher.update(&bytes);
        hasher.update([0u8]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let ft = entry.file_type()?;
        if ft.is_dir() {
            collect_files(root, &path, out)?;
        } else if ft.is_file() {
            // unwrap: `path` is always under `root` by construction.
            out.push(path.strip_prefix(root).unwrap().to_path_buf());
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PythonSetup {
    Running,
    Ready,
    /// An environment an earlier setup finished
    /// installing ([`installed`]) may still work, as it does on an offline
    /// launch after an update.
    Failed(String),
}

impl PythonSetup {
    /// A failure named by its step, the first line of `error`. The rest is
    /// pip's output, which the setup log already holds.
    pub(crate) fn failed(error: &str) -> Self {
        Self::Failed(error.lines().next().unwrap_or_default().to_string())
    }
}

#[derive(Clone, Debug)]
pub struct BackgroundSetup {
    cache_dir: PathBuf,
    state: watch::Receiver<PythonSetup>,
    preloading: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl BackgroundSetup {
    pub(crate) fn new(cache_dir: PathBuf, state: watch::Receiver<PythonSetup>) -> Self {
        Self {
            cache_dir,
            state,
            preloading: std::sync::Arc::default(),
        }
    }

    #[must_use]
    pub fn state(&self) -> PythonSetup {
        self.state.borrow().clone()
    }

    #[must_use]
    pub fn preloading(&self) -> bool {
        self.preloading.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[must_use]
    pub fn running(&self) -> bool {
        *self.state.borrow() == PythonSetup::Running
    }

    pub async fn settled(&self) -> Result<(), String> {
        let mut state = self.state.clone();
        let settled = match state.wait_for(|state| *state != PythonSetup::Running).await {
            Ok(state) => match &*state {
                PythonSetup::Failed(error) => Err(error.clone()),
                PythonSetup::Ready | PythonSetup::Running => Ok(()),
            },
            Err(_) => Err("Python setup ended before reporting readiness".into()),
        };
        settled
    }

    pub async fn ready(&self) -> Result<(), String> {
        match self.settled().await {
            Err(step) if !installed(&self.cache_dir) => Err(format!("Python setup failed: {step}")),
            _ => Ok(()),
        }
    }
}

/// After the env is ready, also pre-fetches model weights to the HF cache
/// so the classifier preprocessor doesn't pay a ~400 MB download on first
/// track import. The preload is silent (folded under the dependency-setup
/// umbrella) and non-fatal — the classifier worker can still download on
/// demand if it failed here.
///
/// The setup reads `Running` from the moment this returns, so nothing waiting
/// on it takes the previous launch's environment as ready while this one
/// reinstalls it. It reads `Ready` once the packages are in, before the
/// preload: workers need not wait for an optimisation.
pub fn setup_python_env_background(
    cache_dir: PathBuf,
    resource_dir: Option<PathBuf>,
    usage: Usage,
) -> BackgroundSetup {
    crate::runtime::ffmpeg::init_headless();
    let (state, receiver) = watch::channel(PythonSetup::Running);
    let setup = BackgroundSetup::new(cache_dir.clone(), receiver);
    let preloading = setup.preloading.clone();
    std::thread::spawn(move || {
        let python = match ensure_python_env(&cache_dir, resource_dir.as_deref(), &usage) {
            Ok(python) => python,
            Err(SetupFailure { step, error }) => {
                log::error!("Python setup failed: {error}");
                usage.record(Event::python_setup_failed(step, &error));
                state.send_replace(PythonSetup::failed(&error));
                return;
            }
        };
        // The agent's cells import this package; analysis workers do not, so
        // its failure is not the environment's.
        if let Err(error) =
            ensure_python_resource_dir_at(&cache_dir, resource_dir.as_deref(), "luma_exec")
        {
            log::error!("Deploying luma_exec failed: {error}");
            usage.record(Event::python_setup_failed("luma_exec", &error));
        }
        preloading.store(true, std::sync::atomic::Ordering::Relaxed);
        state.send_replace(PythonSetup::Ready);
        if let Err(error) = crate::agent_execution::headless_env::warm_kernel_cache(&cache_dir) {
            log::warn!("warming the agent kernel cache failed: {error}");
            usage.record(Event::python_setup_failed("kernel_cache", &error));
        }
        if let Err(error) = preload_model_weights(&cache_dir, &python) {
            log::warn!("model-weights preload failed: {error}");
            usage.record(Event::python_setup_failed("model_weights", &error));
        }
        preloading.store(false, std::sync::atomic::Ordering::Relaxed);
    });
    setup
}

const MERT_PRELOAD_SOURCE: &str = include_str!("../../python/mert_preload.py");
const MERT_PRELOAD_SCRIPT_NAME: &str = "mert_preload.py";

/// Pre-fetch model weights into the HuggingFace cache so the classifier
/// worker doesn't pay the download on first track import. Logs to stderr for
/// dev visibility; subsequent launches hit the HF cache and return in seconds.
fn preload_model_weights(cache_dir: &Path, python_path: &Path) -> Result<(), String> {
    let script_path =
        ensure_worker_script_at(cache_dir, MERT_PRELOAD_SCRIPT_NAME, MERT_PRELOAD_SOURCE)?;
    let output = command(python_path)
        .env("PYTHONUNBUFFERED", "1")
        .arg(&script_path)
        .output()
        .map_err(|e| format!("Failed to launch model-weights preload: {}", e))?;

    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.trim().is_empty() {
        log::info!("[python-env] {}", stderr.trim());
    }
    if !output.status.success() {
        return Err(format!(
            "Model-weights preload exited with status {}: {}",
            output.status, stderr
        ));
    }
    Ok(())
}

/// The step of the setup that failed, and all it said.
struct SetupFailure {
    step: &'static str,
    error: String,
}

fn at(step: &'static str) -> impl Fn(String) -> SetupFailure {
    move |error| SetupFailure { step, error }
}

fn ensure_python_env(
    cache_dir: &Path,
    resource_dir: Option<&Path>,
    usage: &Usage,
) -> Result<PathBuf, SetupFailure> {
    // Serialize setup, but never cache a path from a different host's directory.
    static SETUP: Mutex<()> = Mutex::new(());
    let _guard = SETUP
        .lock()
        .map_err(|_| at("lock")("Python setup lock poisoned".into()))?;
    let env_dir = venv_dir(cache_dir);

    let mut python_path = find_venv_python(&env_dir);

    if let Some(path) = &python_path {
        if !interpreter_supported(path).unwrap_or(false) {
            if let Err(err) = fs::remove_dir_all(&env_dir) {
                log::info!(
                    "[python-worker] failed to remove incompatible env {}: {}",
                    env_dir.display(),
                    err
                );
            }
            python_path = None;
        }
    }

    if python_path.is_none() {
        create_virtual_env(resource_dir, &env_dir).map_err(at("venv"))?;
        python_path = find_venv_python(&env_dir);
    }

    let python_path = python_path.ok_or_else(|| {
        at("venv")(format!(
            "Virtual environment at {} missing python binary",
            env_dir.display()
        ))
    })?;

    install_requirements(&python_path, &env_dir, usage)?;
    Ok(python_path)
}

fn install_requirements(
    python_path: &Path,
    env_dir: &Path,
    usage: &Usage,
) -> Result<(), SetupFailure> {
    let torch_plan = resolve_torch_install();
    let hash = requirements_hash(&torch_plan);
    let marker = env_dir.join(REQUIREMENTS_MARKER);
    if let Ok(existing) = fs::read_to_string(&marker) {
        if existing.trim() == hash {
            if python_path.exists() {
                return Ok(());
            }
        }
    }
    usage.record(Event::python_setup_started(torch_plan.build));
    let started = Instant::now();

    if let Some(parent) = marker.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to prepare env dir {}: {}", parent.display(), e))
            .map_err(at("files"))?;
    }

    // Write requirements files to the env directory, stripping any
    // torch/torchaudio pins so pip won't overwrite the GPU-specific
    // wheels we install in step 1.  (We can't edit the upstream
    // consonance-ACE requirements.txt, so we filter at write time.)
    let mut requirement_paths = Vec::new();
    for (relative_path, contents) in REQUIREMENT_FILES {
        let path = env_dir.join(relative_path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to prepare env dir {}: {}", parent.display(), e))
                .map_err(at("files"))?;
        }
        let filtered = filter_requirements(relative_path, contents);
        fs::write(&path, filtered).map_err(|e| {
            at("files")(format!(
                "Failed to write requirements file {}: {}",
                path.display(),
                e
            ))
        })?;
        requirement_paths.push((*relative_path, path));
    }

    run_command(
        pip_install(python_path).args(["--upgrade", "pip"]),
        "upgrade pip",
    )
    .map_err(at("pip"))?;

    // Step 1: Install torch + torchaudio from the resolved wheel index.
    // These are deliberately absent from the requirements files so pip never
    // overwrites a GPU build with a CPU-only wheel from PyPI.
    {
        let pkg_args: Vec<&str> = torch_plan.packages.iter().map(|s| s.as_str()).collect();

        if let Some(index_url) = &torch_plan.index_url {
            log::info!("[python-env] Installing PyTorch ({})…", torch_plan.label);

            let result = run_command(
                pip_install(python_path)
                    .args(&pkg_args)
                    .args(["--index-url", index_url]),
                "install PyTorch with CUDA support",
            );

            if let Err(err) = result {
                log::warn!("[python-env] CUDA install failed, falling back to CPU: {err}");
                usage.record(Event::torch_fell_back(torch_plan.build, &err));
                run_command(
                    pip_install(python_path).args(&pkg_args),
                    "install PyTorch (CPU fallback)",
                )
                .map_err(at("torch"))?;
            }
        } else {
            run_command(pip_install(python_path).args(&pkg_args), "install PyTorch")
                .map_err(at("torch"))?;
        }
        remove_stray_torch_libraries(env_dir)
            .map_err(|e| format!("Failed to clean up the PyTorch install: {e}"))
            .map_err(at("torch"))?;
    }

    for (requirements, requirements_path) in &requirement_paths {
        run_command(
            pip_install(python_path).arg("-r").arg(requirements_path),
            &format!(
                "install python requirements from {}",
                requirements_path.display()
            ),
        )
        .map_err(at(requirements))?;
    }

    fs::write(&marker, hash)
        .map_err(|e| format!("Failed to write requirements marker: {}", e))
        .map_err(at("files"))?;
    usage.record(Event::python_setup_finished(
        torch_plan.build,
        started.elapsed(),
    ));
    Ok(())
}

/// Delete the files in `torch/lib` that the installed PyTorch does not own. An
/// install that failed part way leaves files in no package's `RECORD`, which
/// pip neither removes nor overwrites, and on Windows `import torch` loads
/// every DLL there: one left from a CUDA build stops a CPU build from
/// importing.
fn remove_stray_torch_libraries(env_dir: &Path) -> io::Result<()> {
    for site_packages in site_packages(env_dir)? {
        let Some(record) = torch_record(&site_packages)? else {
            continue;
        };
        let owned: HashSet<&str> = record
            .lines()
            .filter_map(|line| line.split(',').next())
            .collect();
        for entry in fs::read_dir(site_packages.join("torch").join("lib"))? {
            let entry = entry?;
            let name = entry.file_name();
            if entry.file_type()?.is_file()
                && !owned.contains(format!("torch/lib/{}", name.to_string_lossy()).as_str())
            {
                fs::remove_file(entry.path())?;
            }
        }
    }
    Ok(())
}

/// Pip's list of the files the installed PyTorch owns.
fn torch_record(site_packages: &Path) -> io::Result<Option<String>> {
    for entry in fs::read_dir(site_packages)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("torch-") && name.ends_with(".dist-info") {
            return fs::read_to_string(entry.path().join("RECORD")).map(Some);
        }
    }
    Ok(None)
}

/// `Lib/site-packages` on Windows, `lib/python3.*/site-packages` elsewhere.
fn site_packages(env_dir: &Path) -> io::Result<Vec<PathBuf>> {
    let lib = env_dir.join(if cfg!(windows) { "Lib" } else { "lib" });
    let mut candidates = vec![lib.join("site-packages")];
    for entry in fs::read_dir(&lib)? {
        candidates.push(entry?.path().join("site-packages"));
    }
    candidates.retain(|path| path.is_dir());
    Ok(candidates)
}

/// Drops the pins a requirements file must not carry into the install: torch
/// (see [`install_requirements`]) everywhere, and upstream consonance-ACE's
/// `lightning==2.5.1`, which is vulnerable (GHSA-qqmf-gpg7-g8gw) and would
/// downgrade the fixed release pinned in `requirements.txt`.
fn filter_requirements(relative_path: &str, contents: &str) -> String {
    contents
        .lines()
        .filter(|line| {
            let t = line.trim().to_lowercase();
            !t.starts_with("torch==")
                && !t.starts_with("torchaudio==")
                && !t.starts_with("torchvision==")
                && !(relative_path.starts_with("consonance-ACE/") && t.starts_with("lightning=="))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `pip install` from wheels only. The bundled CPython's sysconfig names the
/// compiler it was built with (clang), which a user's machine may not have, so
/// a source build there fails. A requirement that ships no wheel opts out with
/// `--no-binary` beside its pin, and must be pure Python.
///
/// Wheels-only covers what pip finds on an index. A direct reference
/// (`name @ git+https://…`) is built from source whatever this says, so no
/// requirement may be one: see `every_requirement_names_a_release`.
fn pip_install(python_path: &Path) -> Command {
    let mut pip = command(python_path);
    pip.args(["-m", "pip", "install", "--only-binary", ":all:"]);
    pip
}

fn requirements_hash(torch: &TorchInstall) -> String {
    let mut hasher = Sha256::new();
    hasher.update(torch.label.as_bytes());
    for (_, contents) in REQUIREMENT_FILES {
        hasher.update(contents.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

/// New GPU architectures work automatically as long as their sm value
/// exceeds the `min_sm` of an existing tier.  Adding a new PyTorch CUDA
/// tier is a one-line addition to [`CUDA_TIERS`].
fn resolve_torch_install() -> TorchInstall {
    if cfg!(target_os = "macos") {
        return TorchInstall::default_pypi();
    }

    let (driver_cuda, gpu_sm) = match query_nvidia_gpu_info() {
        Some(info) => info,
        None => return TorchInstall::default_pypi(),
    };

    for tier in CUDA_TIERS {
        if driver_cuda >= tier.min_cuda && gpu_sm >= tier.min_sm {
            log::info!(
                "[python-env] GPU sm_{} + CUDA driver {}.{} → {} (torch {})",
                gpu_sm,
                driver_cuda.0,
                driver_cuda.1,
                tier.index_tag,
                tier.torch_version
            );
            return TorchInstall::cuda(tier);
        }
    }

    log::info!(
        "[python-env] GPU sm_{} + CUDA {}.{} did not match any tier → CPU",
        gpu_sm,
        driver_cuda.0,
        driver_cuda.1
    );
    TorchInstall::default_pypi()
}

fn query_nvidia_gpu_info() -> Option<((u32, u32), u32)> {
    let query = command("nvidia-smi")
        .args(["--query-gpu=compute_cap", "--format=csv,noheader"])
        .output()
        .ok()?;
    if !query.status.success() {
        return None;
    }
    // One line per GPU: the oldest decides, so the wheels run on every one.
    let sm = String::from_utf8_lossy(&query.stdout)
        .lines()
        .filter_map(|line| parse_compute_capability(line.trim()))
        .min()?;
    let driver_cuda = driver_cuda_version().or_else(nvidia_smi_cuda_version)?;
    Some((driver_cuda, sm))
}

/// The newest CUDA the installed driver supports, from the driver itself:
/// `cuDriverGetVersion`, which needs no `cuInit` and is what a CUDA wheel is
/// checked against. `None` when there is no driver library to ask.
#[cfg(target_os = "linux")]
fn driver_cuda_version() -> Option<(u32, u32)> {
    // SAFETY: `cuDriverGetVersion` has had this signature since CUDA 2.2; it
    // writes one int through the pointer and touches nothing else. The
    // library is closed only after the call returns.
    unsafe {
        let library = libc::dlopen(c"libcuda.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if library.is_null() {
            return None;
        }
        let symbol = libc::dlsym(library, c"cuDriverGetVersion".as_ptr());
        let version = if symbol.is_null() {
            None
        } else {
            let get: unsafe extern "C" fn(*mut libc::c_int) -> libc::c_int =
                std::mem::transmute(symbol);
            let mut version: libc::c_int = 0;
            (get(&mut version) == 0)
                .then(|| cuda_version_from_int(version))
                .flatten()
        };
        libc::dlclose(library);
        version
    }
}

#[cfg(not(target_os = "linux"))]
fn driver_cuda_version() -> Option<(u32, u32)> {
    None
}

/// `cuDriverGetVersion`'s encoding: 1000 × major + 10 × minor.
fn cuda_version_from_int(version: i32) -> Option<(u32, u32)> {
    let version = u32::try_from(version).ok().filter(|v| *v > 0)?;
    Some((version / 1000, version % 1000 / 10))
}

/// The driver's CUDA version from `nvidia-smi -q -x`, for where the driver
/// library cannot be loaded. Its human-readable header is no interface: the
/// 620 drivers print "CUDA UMD Version" where earlier ones printed "CUDA
/// Version", which once sent every such machine to CPU-only wheels.
fn nvidia_smi_cuda_version() -> Option<(u32, u32)> {
    let output = command("nvidia-smi").args(["-q", "-x"]).output().ok()?;
    if !output.status.success() {
        return None;
    }
    parse_nvidia_smi_xml_cuda_version(&String::from_utf8_lossy(&output.stdout))
}

/// `cuda_umd_version` where the driver has it, else the older (and, from
/// the 620 drivers, deprecated) `cuda_version`.
fn parse_nvidia_smi_xml_cuda_version(xml: &str) -> Option<(u32, u32)> {
    ["cuda_umd_version", "cuda_version"].iter().find_map(|tag| {
        let open = format!("<{tag}>");
        let start = xml.find(&open)? + open.len();
        let text = &xml[start..start + xml[start..].find('<')?];
        let mut parts = text.trim().split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        Some((major, minor))
    })
}

fn parse_compute_capability(text: &str) -> Option<u32> {
    let mut parts = text.split('.');
    let major: u32 = parts.next()?.parse().ok()?;
    let minor: u32 = parts.next()?.parse().ok()?;
    Some(major * 10 + minor)
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    if !dst.exists() {
        fs::create_dir_all(dst)?;
    }

    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let path = entry.path();
        let dest_path = dst.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            copy_dir_recursive(&path, &dest_path)?;
        } else if file_type.is_file() {
            if let Some(parent) = dest_path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&path, &dest_path)?;
        }
    }
    Ok(())
}

#[must_use]
pub fn venv_dir(cache_dir: &Path) -> PathBuf {
    cache_dir.join("python-env")
}

pub(crate) const REQUIREMENTS_MARKER: &str = ".requirements.hash";

/// Whether some setup, perhaps an earlier build's, finished installing the
/// environment under `cache_dir`. A bare venv, which setup creates before
/// installing anything, does not count.
#[must_use]
pub fn installed(cache_dir: &Path) -> bool {
    venv_dir(cache_dir).join(REQUIREMENTS_MARKER).exists()
}

#[must_use]
pub fn installed_at(cache_dir: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(venv_dir(cache_dir).join(REQUIREMENTS_MARKER))
        .and_then(|marker| marker.modified())
        .ok()
}

pub fn find_existing_venv_python(cache_dir: &Path) -> Option<PathBuf> {
    find_venv_python(&venv_dir(cache_dir))
}

fn find_venv_python(env_dir: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    let candidates = [
        env_dir.join("Scripts").join("python.exe"),
        env_dir.join("Scripts").join("python"),
    ];
    #[cfg(not(windows))]
    let candidates = [
        env_dir.join("bin").join("python3"),
        env_dir.join("bin").join("python"),
    ];

    candidates.into_iter().find(|path| path.exists())
}

fn create_virtual_env(resource_dir: Option<&Path>, env_dir: &Path) -> Result<(), String> {
    if let Some(parent) = env_dir.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            format!(
                "Failed to create python env parent {}: {}",
                parent.display(),
                e
            )
        })?;
    }

    let system_python = resolve_bundled_python(resource_dir)
        .ok_or_else(|| "Unable to locate supported python interpreter".to_string())?;

    let output = command(&system_python)
        .args(["-m", "venv"])
        .arg(env_dir)
        .output()
        .map_err(|e| format!("Failed to create virtualenv: {}", e))?;

    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "python -m venv failed:\nstdout: {}\nstderr: {}",
            stdout, stderr
        ));
    }

    Ok(())
}

fn run_command(cmd: &mut Command, action: &str) -> Result<(), String> {
    let output = cmd
        .output()
        .map_err(|e| format!("Failed to {}: {}", action, e))?;
    if output.status.success() {
        return Ok(());
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(format!(
        "Command to {} failed.\nstdout: {}\nstderr: {}",
        action, stdout, stderr
    ))
}

fn resolve_bundled_python(resource_dir: Option<&Path>) -> Option<PathBuf> {
    let mut search_dirs = Vec::new();

    if let Some(resource_dir) = resource_dir {
        search_dirs.push(resource_dir.join("python-runtime"));
    }

    search_dirs.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("python-runtime"));
    if let Ok(exe) = std::env::current_exe() {
        search_dirs.extend(exe.ancestors().map(|dir| dir.join("python-runtime")));
    }

    for python_runtime_dir in search_dirs {
        log::info!(
            "[python-env] Looking for bundled Python in: {}",
            python_runtime_dir.display()
        );

        let python_dir = python_runtime_dir.join("python");

        let candidates = if cfg!(windows) {
            vec![
                python_dir.join("python.exe"),
                python_dir.join("Scripts").join("python.exe"),
            ]
        } else {
            vec![
                python_dir.join("bin").join("python3"),
                python_dir.join("bin").join("python"),
            ]
        };

        for candidate in &candidates {
            if candidate.exists() {
                if let Ok(version) = interpreter_version_path(candidate) {
                    if version_in_supported_range(version) {
                        log::info!(
                            "[python-env] Found bundled Python {}.{} at: {}",
                            version.0,
                            version.1,
                            candidate.display()
                        );
                        return Some(candidate.clone());
                    }
                }
            }
        }
    }

    log::error!("[python-env] ERROR: Bundled Python not found!");
    None
}

fn interpreter_supported(path: &Path) -> Result<bool, String> {
    match interpreter_version_path(path) {
        Ok(version) => Ok(version_in_supported_range(version)),
        Err(err) => Err(err),
    }
}

fn interpreter_version_path(path: &Path) -> Result<(u32, u32), String> {
    let output = command(path).arg("--version").output().map_err(|e| {
        format!(
            "Failed to query python version at {}: {}",
            path.display(),
            e
        )
    })?;
    parse_python_version(output).ok_or_else(|| {
        format!(
            "Could not parse python version output for {}",
            path.display()
        )
    })
}

fn parse_python_version(output: std::process::Output) -> Option<(u32, u32)> {
    let text = if output.stdout.is_empty() {
        String::from_utf8(output.stderr).ok()?
    } else {
        String::from_utf8(output.stdout).ok()?
    };
    let trimmed = text.trim();
    let version_str = trimmed.strip_prefix("Python ")?;
    let mut parts = version_str.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    Some((major, minor))
}

fn version_in_supported_range(version: (u32, u32)) -> bool {
    version >= PY_MIN_VERSION && version < PY_MAX_VERSION_EXCLUSIVE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn driver_version_ints_decode() {
        assert_eq!(cuda_version_from_int(13050), Some((13, 5)));
        assert_eq!(cuda_version_from_int(12080), Some((12, 8)));
        assert_eq!(cuda_version_from_int(11080), Some((11, 8)));
        assert_eq!(cuda_version_from_int(0), None);
        assert_eq!(cuda_version_from_int(-1), None);
    }

    #[test]
    fn nvidia_smi_xml_versions_parse() {
        // Driver 620: both tags, the old one deprecated.
        let new = "<driver_version>620.73.04</driver_version>\n\t<cuda_version>13.5</cuda_version>\n\t<!-- cuda_version is deprecated -->\n\t<cuda_umd_version>13.5</cuda_umd_version>";
        assert_eq!(parse_nvidia_smi_xml_cuda_version(new), Some((13, 5)));
        // Older drivers: only `cuda_version`.
        let old = "<driver_version>570.86.10</driver_version>\n\t<cuda_version>12.8</cuda_version>";
        assert_eq!(parse_nvidia_smi_xml_cuda_version(old), Some((12, 8)));
        // A later driver that drops `cuda_version`.
        let later = "<cuda_umd_version>14.0</cuda_umd_version>";
        assert_eq!(parse_nvidia_smi_xml_cuda_version(later), Some((14, 0)));
        assert_eq!(parse_nvidia_smi_xml_cuda_version("<nvidia_smi_log/>"), None);
    }

    /// A vendored package in the resource dir `root`: some code, and a
    /// checkpoint big enough that copying it takes a while.
    fn package(root: &Path) -> PathBuf {
        let source = root.join("python").join("n2n");
        fs::create_dir_all(source.join("model")).unwrap();
        fs::write(source.join("infer.py"), "def infer(): ...\n").unwrap();
        fs::write(source.join("model").join("net.py"), "class Net: ...\n").unwrap();
        let weights: Vec<u8> = (0..4_000_000u32).map(|i| (i % 251) as u8).collect();
        fs::write(source.join("weights.pt"), weights).unwrap();
        source
    }

    fn same_files(source: &Path, copy: &Path) -> bool {
        let mut files = Vec::new();
        collect_files(source, source, &mut files).unwrap();
        files.iter().all(|file| {
            fs::read(copy.join(file)).ok() == Some(fs::read(source.join(file)).unwrap())
        })
    }

    /// The state a deploy before this marker could leave: part of the
    /// package, under a marker that vouches for all of it.
    #[test]
    fn a_partial_copy_from_an_earlier_deploy_is_copied_again() {
        let root = tempfile::tempdir().unwrap();
        let source = package(root.path());
        let resources = root.path();
        let cache = root.path().join("cache");
        let partial = cache.join("n2n");
        fs::create_dir_all(&partial).unwrap();
        fs::copy(source.join("infer.py"), partial.join("infer.py")).unwrap();
        fs::write(
            partial.join(".luma_resource_hash"),
            compute_dir_hash(&source).unwrap(),
        )
        .unwrap();

        let deployed = ensure_python_resource_dir_at(&cache, Some(resources), "n2n").unwrap();

        assert!(same_files(&source, &deployed), "the partial copy was kept");
    }

    /// Every worker that starts deploys its resources, several at once. They
    /// all get the package, whole, and leave nothing else in the cache. A
    /// race shows only sometimes, so this deploys into a fresh cache many
    /// times over.
    #[test]
    fn deploys_at_once_leave_one_whole_copy() {
        let root = tempfile::tempdir().unwrap();
        let source = package(root.path());
        for round in 0..20 {
            let cache = root.path().join(format!("cache-{round}"));
            std::thread::scope(|scope| {
                let deploys: Vec<_> = (0..8)
                    .map(|_| {
                        scope.spawn(|| {
                            ensure_python_resource_dir_at(&cache, Some(root.path()), "n2n")
                        })
                    })
                    .collect();
                for deploy in deploys {
                    let deployed = deploy.join().unwrap().expect("a deploy failed");
                    assert!(
                        same_files(&source, &deployed),
                        "a deploy saw a partial copy"
                    );
                }
            });

            let entries: Vec<_> = fs::read_dir(&cache)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            assert_eq!(entries, ["n2n"], "a deploy left a stray copy behind");
        }
    }

    #[test]
    fn a_deploy_clears_what_an_interrupted_one_left() {
        let root = tempfile::tempdir().unwrap();
        let source = package(root.path());
        let cache = root.path().join("cache");
        let left = cache.join(".n2n.a1B2c3");
        fs::create_dir_all(left.join("model")).unwrap();
        fs::copy(source.join("weights.pt"), left.join("weights.pt")).unwrap();
        let kept = [
            cache.join(".consonance-ACE.x9Y8z7"),
            cache.join("n2n.notes"),
            cache.join(".n2n-old"),
        ];
        for dir in &kept {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(cache.join(".n2n.lock"), "").unwrap();

        ensure_python_resource_dir_at(&cache, Some(root.path()), "n2n").unwrap();

        assert!(!left.exists(), "the interrupted copy was left behind");
        for dir in &kept {
            assert!(dir.exists(), "{} was removed", dir.display());
        }
        assert!(cache.join(".n2n.lock").exists(), "a file was removed");
    }

    /// Windows refuses to replace a file that is open, as a script is while an
    /// interpreter reads it.
    #[test]
    fn a_script_in_use_can_be_deployed_again() {
        let cache = tempfile::tempdir().unwrap();
        let path = ensure_worker_script_at(cache.path(), "worker.py", "# worker\n").unwrap();
        let _reading = fs::File::open(&path).unwrap();
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    ensure_worker_script_at(cache.path(), "worker.py", "# worker\n").unwrap()
                });
            }
        });
        assert_eq!(fs::read_to_string(&path).unwrap(), "# worker\n");
    }

    #[test]
    fn libraries_an_unfinished_torch_left_behind_are_removed() {
        let env = tempfile::tempdir().unwrap();
        let packages = env.path().join(if cfg!(windows) {
            "Lib/site-packages"
        } else {
            "lib/python3.12/site-packages"
        });
        let libraries = packages.join("torch").join("lib");
        fs::create_dir_all(&libraries).unwrap();
        for library in ["torch_cpu.dll", "caffe2_nvrtc.dll"] {
            fs::write(libraries.join(library), "").unwrap();
        }
        let info = packages.join("torch-2.8.0.dist-info");
        fs::create_dir_all(&info).unwrap();
        fs::write(
            info.join("RECORD"),
            "torch/__init__.py,sha256=a,1\r\ntorch/lib/torch_cpu.dll,sha256=b,2\r\n",
        )
        .unwrap();

        remove_stray_torch_libraries(env.path()).unwrap();

        assert!(libraries.join("torch_cpu.dll").exists());
        assert!(!libraries.join("caffe2_nvrtc.dll").exists());
    }

    #[test]
    fn a_worker_script_is_never_read_half_written() {
        let cache = tempfile::tempdir().unwrap();
        let script = "# worker\n".repeat(50_000);
        ensure_worker_script_at(cache.path(), "worker.py", &script).unwrap();
        let path = cache.path().join("worker.py");
        let writing = std::sync::atomic::AtomicBool::new(true);

        std::thread::scope(|scope| {
            let readers: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        let mut torn = 0;
                        while writing.load(std::sync::atomic::Ordering::Relaxed) {
                            if fs::read_to_string(&path).unwrap() != script {
                                torn += 1;
                            }
                        }
                        torn
                    })
                })
                .collect();
            let writers: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        for _ in 0..200 {
                            ensure_worker_script_at(cache.path(), "worker.py", &script).unwrap();
                        }
                    })
                })
                .collect();
            // Stop the readers before a failed writer's panic, or they spin
            // forever and the test hangs instead of failing.
            let wrote: Vec<_> = writers.into_iter().map(|writer| writer.join()).collect();
            writing.store(false, std::sync::atomic::Ordering::Relaxed);
            for result in wrote {
                result.unwrap();
            }
            let torn: usize = readers.into_iter().map(|r| r.join().unwrap()).sum();
            assert_eq!(torn, 0, "a reader saw a half-written script");
        });
    }

    /// pip builds a direct reference (`name @ git+https://…`, a URL, a path)
    /// from source even under [`pip_install`]'s wheels-only flag. So each line
    /// is a comment, a `--no-binary` opt-out, or a release on an index.
    #[test]
    fn every_requirement_names_a_release() {
        for (file, contents) in REQUIREMENT_FILES {
            for line in contents.lines() {
                let requirement = line.split('#').next().unwrap_or_default().trim();
                if requirement.is_empty() || requirement.starts_with("--no-binary ") {
                    continue;
                }
                assert!(
                    !requirement.starts_with('-') && !requirement.contains(['@', '/']),
                    "{file}: `{requirement}` is not a release from an index"
                );
            }
        }
    }

    #[test]
    fn consonance_lightning_pin_is_dropped_but_ours_is_kept() {
        let upstream = "tqdm==4.67.1\ntorch==2.6.0\nlightning==2.5.1\n";
        assert_eq!(
            filter_requirements("consonance-ACE/requirements.txt", upstream),
            "tqdm==4.67.1"
        );
        assert_eq!(
            filter_requirements("requirements.txt", "lightning==2.6.6\n"),
            "lightning==2.6.6"
        );
    }
}
