//! Python venv lifecycle: the install planner, the verification contract,
//! and the check/install drivers (PythonEnvironment.swift).
//!
//! GUI-free by the spec's engine rule: the engine has no catalog, so every
//! user-visible string travels as a stable id the app localizes on receipt
//! ([`EnvStep`], [`InstallError`], [`EnvLog`]; process output stays
//! verbatim), and process work flows through two injectable seams — [`Spawn`] for the streamed install steps and
//! `check`'s verification, [`Probe`] for `--version` discovery — so tests
//! script fakes and never run real uv/pip/build123d.
//!
//! Two divergences from upstream, both forced by the test fixtures:
//! - uv discovery walks the same dirs [`find_executable`][locator] searches
//!   but resolves the winner through the [`Probe`] seam (upstream's
//!   `locate` is a plain file check). A test must be able to force the uv
//!   branch with a fake probe on a machine without uv and to suppress it
//!   on a machine with one; `command_probe` fails fast on nonexistent
//!   files, so real-world discovery behaves the same.
//! - the post-install verification runs the interpreter directly instead
//!   of through [`Spawn`]: upstream's `build123dVersion()` is a buffered
//!   ProcessRunner run with no line handler — unlike the streamed install
//!   steps — and the install tests script the spawn seam with output-less
//!   steps while the freshly written interpreter must really run.
//!   `check`'s verification keeps going through the seam.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::time::{Duration, Instant};

use tokio::sync::{Notify, mpsc};

use crate::agent::locator::{self, shell_env};
use crate::host::{self, HostCommand, PidSpace};
use crate::processes::{self, Line, RunningProcess, spawn_streaming};
use crate::python::uv::OwnUv;

/// The packages every venv install gets, upstream order
/// (PythonEnvironment.swift:16).
///
/// build123d stays below 0.14, the bound [`is_supported_build123d`] checks:
/// 0.14 renames the projection method the cache wraps, and 0.15 has no `OCP`
/// module, which the system prompt and the cache import from.
pub const PACKAGES: [&str; 3] = ["build123d<0.14", "matplotlib", "numpy"];

/// Whether the app works with this build123d. A version that cannot be read
/// passes.
pub fn is_supported_build123d(version: &str) -> bool {
    let mut parts = version.split('.').map(|part| part.parse::<u32>().ok());
    match (parts.next().flatten(), parts.next().flatten()) {
        (Some(major), Some(minor)) => (major, minor) < (0, 14),
        _ => true,
    }
}

/// What the versions line shows until a verification succeeds — upstream's
/// pre-verification display value (AgentSession.swift:206).
pub const VERSIONS_FALLBACK: &str = "build123d, matplotlib, numpy";

/// The verification script (PythonEnvironment.swift:135-139): line 1 is
/// the build123d version, line 2 the full versions line the prompt and the
/// shared cell carry.
pub const VERIFY_SCRIPT: &str = "import sys, build123d, matplotlib, numpy\nprint(build123d.__version__)\nprint(f\"Python {sys.version.split()[0]}, build123d {build123d.__version__}, matplotlib {matplotlib.__version__}, numpy {numpy.__version__}\")";

enum_with_all! {
/// A progress milestone's step label (upstream `advance(to:step:)`'s
/// localized strings, PythonEnvironment.swift:68-97). The engine has no
/// catalog, so it names the step and the app localizes it — the ids are the
/// stable contract; each variant names the catalog key it maps to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvStep {
    /// `ricerca-di-python-3-10-3-13`
    SearchingPython,
    /// `scaricamento-del-programma-di-installazione`: fetching the app's
    /// own uv.
    DownloadingInstaller,
    /// `creazione-dell-ambiente-virtuale-con-uv`
    CreatingVenvWithUv,
    /// `creazione-dell-ambiente-virtuale`
    CreatingVenv,
    /// `aggiornamento-di-pip`
    UpgradingPip,
    /// `installazione-di-build123d-matplotlib-e-numpy`
    InstallingPackages,
    /// `verifica-dell-installazione`
    Verifying,
    /// `componenti-installati`
    Installed,
    /// `installazione-non-riuscita`
    InstallFailed,
}
}

/// Why an install failed (upstream `PythonSetupError`, plus the spawn
/// errors ProcessRunner throws). Named, not worded: the app localizes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallError {
    /// `python-not-found` (pythonNotFound).
    PythonNotFound,
    /// `il-comando-non-riuscito-controlla-il-log-per-i-dettagli`
    /// (commandFailed) — `command` is the program's last path component.
    CommandFailed { command: String },
    /// `build123d-e-matplotlib-non-si-importano-correttamente-…`
    /// (verificationFailed).
    VerificationFailed,
    /// The app's own uv could not be downloaded; `detail` goes to the log.
    DownloadFailed { detail: String },
    /// What arrived does not have the pinned SHA-256; it was deleted.
    DownloadMismatch,
    /// The network went away while something was downloading.
    ConnectionLost,
    /// The download server answered with an error.
    DownloadRefused,
    /// The computer's own uv is set never to download Python, and there is
    /// none it may use.
    PythonDownloadsOff,
    /// The download found no room on the disk.
    DiskFull,
    /// The download could not be written; `error` is the OS error text.
    SaveFailed { error: String },
    /// The step's program could not be spawned; `error` is the OS error
    /// text, shown verbatim like upstream's `localizedDescription`.
    SpawnFailed { command: String, error: String },
}

/// One install-log line. Process output and command echoes are verbatim;
/// the lines upstream writes with `String(localized:)` travel as ids.
#[derive(Debug, Clone, PartialEq)]
pub enum EnvLog {
    /// A `$ argv…` echo or one line of a step's output.
    Text(String),
    /// A milestone's step label (upstream `advance` logs it too).
    Step(EnvStep),
    /// `trovato-in`: the venv fallback's chosen interpreter.
    FoundPython { version: String, path: PathBuf },
    /// The failed install's error line.
    Failure(InstallError),
}

/// Upstream `State` (PythonEnvironment.swift:6-13), app-side: the drivers
/// speak [`EnvEvent`]s and the app reduces them into this.
#[derive(Debug, Clone, PartialEq)]
pub enum EnvState {
    Unknown,
    Checking,
    Missing,
    Installing,
    Ready { build123d_version: String },
    Failed(String),
}

/// A verified environment: the build123d version and the full versions
/// line.
#[derive(Debug, Clone, PartialEq)]
pub struct EnvReady {
    pub build123d_version: String,
    pub versions: String,
}

/// One install step: the milestone to advance to before running it, the
/// step text, and the argv to run (program first).
pub struct InstallStep {
    pub progress: f64,
    pub step: EnvStep,
    pub argv: Vec<String>,
    /// Variables set for this step over the shell environment.
    pub env: Vec<(String, String)>,
}

/// Driver events: `install` streams log lines and progress (a failed
/// install closes with the [`EnvStep::InstallFailed`] label at the bar's
/// last position, then the error line); `check` emits only its terminal
/// event. The install-kickoff signal (`EnvState::Installing`) is app-side.
#[derive(Debug, Clone, PartialEq)]
pub enum EnvEvent {
    Log(EnvLog),
    Progress {
        value: f64,
        step: EnvStep,
    },
    /// How much of a download of known size is here.
    Received {
        bytes: u64,
        total: u64,
    },
    /// Nothing has arrived for [`QUIET`] while downloading (`true`), or
    /// something has again (`false`).
    Silent(bool),
    Finished(Result<EnvReady, EnvFailure>),
}

/// Why a driver finished in failure. `Missing` (no executable interpreter
/// at `dir/bin/python`) gates the setup sheet's presentation apart from
/// actual failures upstream (Swift:36-46) and carries no label; `CheckFailed`
/// is the `l-ambiente-python-esiste-ma-build123d-o-matplotlib-non-si-importano`
/// state (Swift:43), `InstallFailed` any install error.
#[derive(Debug, Clone, PartialEq)]
pub enum EnvFailure {
    Missing,
    CheckFailed,
    /// The environment works, but its build123d is newer than the app can
    /// use ([`is_supported_build123d`]).
    Build123dTooNew {
        version: String,
    },
    InstallFailed(InstallError),
    /// [`EnvHandle::cancel`] was notified: every program is gone and so is
    /// the half-made environment. What was downloaded stays.
    Canceled,
    /// Programs cannot start on the host at all (a Flatpak without the
    /// permission to); the text says how to grant it.
    HostUnavailable(String),
}

/// A driver's event stream; bounded (256) with the same pacing contract as
/// turns — senders await, so a draining reader paces the install.
pub struct EnvHandle {
    pub events: mpsc::Receiver<EnvEvent>,
    /// `notify_one` stops an install; a check ignores it.
    pub cancel: Arc<Notify>,
}

/// The Flatpak's ID up to version 1.4.1. Its environment holds its own
/// paths, so it is used where it lies, never moved or copied.
pub const ID_BEFORE: &str = "net.brownhouse.CadStudio";

/// The app's own venv, `<data_dir>/venv` ([`crate::storage::data_dir`]):
/// `~/.local/share/cad-studio/venv` on Linux (spec §2/§6). Every install,
/// repair and reinstall goes here.
pub fn own_venv_dir() -> PathBuf {
    crate::storage::data_dir().join("venv")
}

/// In a Flatpak, where the environment of the Flatpak with the earlier ID is.
/// `var` reads the process environment.
pub fn earlier_venv_dir(var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    var("FLATPAK_ID")?;
    let home = PathBuf::from(var("HOME")?);
    Some(
        home.join(".var/app")
            .join(ID_BEFORE)
            .join("data/cad-studio/venv"),
    )
}

/// An environment with its interpreter and no install left unfinished.
pub fn is_whole(dir: &Path) -> bool {
    !unfinished(dir).exists() && locator::is_executable_file(&interpreter_path(dir))
}

/// Which environment counts: `own` if it is whole, else `earlier` if that is
/// whole, else `own`, which is then the one to set up.
pub fn pick_venv(own: PathBuf, earlier: Option<PathBuf>, whole: impl Fn(&Path) -> bool) -> PathBuf {
    match earlier {
        Some(earlier) if !whole(&own) && whole(&earlier) => earlier,
        _ => own,
    }
}

static CHOSEN_VENV: RwLock<Option<PathBuf>> = RwLock::new(None);

/// The venv that is checked, built with and named to the agent. The choice is
/// kept until [`choose_venv`] looks again.
pub fn venv_dir() -> PathBuf {
    let chosen = CHOSEN_VENV
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    chosen.unwrap_or_else(choose_venv)
}

/// Looks again which environment counts: before a check, and after an install.
pub fn choose_venv() -> PathBuf {
    // a test never sees the developer's own venv
    let earlier = if crate::agent::guard::active() {
        None
    } else {
        earlier_venv_dir(|name| std::env::var_os(name))
    };
    let chosen = pick_venv(own_venv_dir(), earlier, is_whole);
    *CHOSEN_VENV.write().unwrap_or_else(|e| e.into_inner()) = Some(chosen.clone());
    chosen
}

/// `dir/bin/python` (PythonEnvironment.interpreter).
pub fn interpreter_path(dir: &Path) -> PathBuf {
    dir.join("bin/python")
}

/// The uv plan (PythonEnvironment.createWithUV:80-85): create the venv
/// pinned to CPython 3.12, then install the packages into its
/// interpreter.
pub fn uv_install_plan(uv: &Path, dir: &Path) -> Vec<InstallStep> {
    let uv = uv.to_string_lossy().into_owned();
    vec![
        InstallStep {
            progress: 0.1,
            step: EnvStep::CreatingVenvWithUv,
            env: Vec::new(),
            argv: vec![
                uv.clone(),
                "venv".into(),
                "--python".into(),
                "3.12".into(),
                dir.to_string_lossy().into_owned(),
            ],
        },
        InstallStep {
            progress: 0.25,
            step: EnvStep::InstallingPackages,
            env: Vec::new(),
            argv: install_argv(
                &uv,
                &[
                    "pip",
                    "install",
                    "--python",
                    &interpreter_path(dir).to_string_lossy(),
                ],
            ),
        },
    ]
}

/// The venv-fallback plan (PythonEnvironment.createWithVenv:92-97): bare
/// venv, pip upgrade, then the same package install.
pub fn venv_install_plan(python: &Path, dir: &Path) -> Vec<InstallStep> {
    let python = python.to_string_lossy().into_owned();
    let interpreter = interpreter_path(dir).to_string_lossy().into_owned();
    vec![
        InstallStep {
            progress: 0.1,
            step: EnvStep::CreatingVenv,
            env: Vec::new(),
            argv: vec![
                python.clone(),
                "-m".into(),
                "venv".into(),
                dir.to_string_lossy().into_owned(),
            ],
        },
        InstallStep {
            progress: 0.2,
            step: EnvStep::UpgradingPip,
            env: Vec::new(),
            argv: vec![
                interpreter.clone(),
                "-m".into(),
                "pip".into(),
                "install".into(),
                "--upgrade".into(),
                "pip".into(),
            ],
        },
        InstallStep {
            progress: 0.25,
            step: EnvStep::InstallingPackages,
            env: Vec::new(),
            argv: install_argv(&interpreter, &["-m", "pip", "install"]),
        },
    ]
}

/// `<program> <middle…> PACKAGES` — both install paths end with the same
/// package list.
fn install_argv(program: &str, middle: &[&str]) -> Vec<String> {
    let mut argv = vec![program.to_string()];
    argv.extend(middle.iter().map(|arg| (*arg).to_string()));
    argv.extend(PACKAGES.iter().map(|package| (*package).to_string()));
    argv
}

/// `"Python 3.12.4\n"` → `Some((3, 12))`; versions outside the support
/// window still parse — the window is [`is_supported_python`]'s call.
/// Anything without the `Python ` prefix and two numeric components is
/// `None`.
pub fn parse_python_version(output: &str) -> Option<(u32, u32)> {
    let version = output.trim().strip_prefix("Python ")?;
    let mut parts = version.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((major, minor))
}

/// The 3.10–3.13 window (PythonEnvironment.compatiblePython:108).
pub fn is_supported_python(major: u32, minor: u32) -> bool {
    major == 3 && (10..=13).contains(&minor)
}

/// Candidate interpreter names, best first (compatiblePython:101).
pub fn python_candidates() -> [&'static str; 5] {
    [
        "python3.13",
        "python3.12",
        "python3.11",
        "python3.10",
        "python3",
    ]
}

/// Splits verification stdout (PythonEnvironment.build123dVersion:143-146):
/// the first line is the build123d version, the second (empty when absent)
/// the versions line. Nothing parseable → `None`.
pub fn parse_verification(output: &str) -> Option<(String, String)> {
    let mut lines = output
        .split('\n')
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let build123d_version = lines.next()?.to_string();
    let versions = lines.next().unwrap_or_default().to_string();
    Some((build123d_version, versions))
}

/// The per-output-line nudge (nudgeProgress:154-158): `+0.004` only while
/// `0.25 ≤ progress < 0.9`, so the bar never creeps into the verify band.
pub fn nudge_progress(progress: f64) -> f64 {
    if (0.25..0.9).contains(&progress) {
        progress + 0.004
    } else {
        progress
    }
}

/// Upstream `PythonEnvironment.shared.versions` parity: one venv serves
/// every project window, so the verified versions line is process-global.
static SHARED_VERSIONS: LazyLock<Arc<RwLock<Option<String>>>> =
    LazyLock::new(|| Arc::new(RwLock::new(None)));

/// The shared versions cell itself, for embedders that hold it alongside
/// their own state.
pub fn shared_versions() -> Arc<RwLock<Option<String>>> {
    Arc::clone(&SHARED_VERSIONS)
}

/// Overwrites the shared cell (the drivers do this on verification
/// outcomes).
pub fn set_shared_versions(value: Option<String>) {
    let mut cell = SHARED_VERSIONS.write().unwrap_or_else(|e| e.into_inner());
    *cell = value;
}

/// The display line: the verified versions line, or upstream's fallback
/// while no verification has succeeded. An empty verified line (the
/// single-line-output case) falls back too.
pub fn versions_display() -> String {
    let cell = SHARED_VERSIONS.read().unwrap_or_else(|e| e.into_inner());
    cell.as_ref()
        .filter(|line| !line.is_empty())
        .cloned()
        .unwrap_or_else(|| VERSIONS_FALLBACK.to_string())
}

/// Spawn seam for the streamed install steps and `check`'s verification.
pub type Spawn =
    Arc<dyn Fn(&[String], &Path, &[(String, String)]) -> io::Result<RunningProcess> + Send + Sync>;

/// The production spawn: `processes::spawn_streaming` under the
/// login-shell environment agents run with, plus the step's own variables.
pub fn streaming_spawn() -> Spawn {
    Arc::new(|argv: &[String], cwd: &Path, extra: &[(String, String)]| {
        let mut env = shell_env();
        env.extend(extra.iter().cloned());
        let env: Vec<(String, String)> = env.into_iter().collect();
        spawn_streaming(argv, cwd, &env)
    })
}

/// Probe seam for `--version` discovery: `(exit code, combined
/// stdout+stderr)` — upstream reads both streams and trims.
pub type Probe = Arc<dyn Fn(&Path, &[String]) -> Option<(i32, String)> + Send + Sync>;

/// The production probe: a buffered std Command with null stdin under the
/// shell environment (locator's `validate` is the same shape).
pub fn command_probe() -> Probe {
    Arc::new(|program: &Path, args: &[String]| {
        let output = HostCommand::new(program)
            .args(args)
            .envs(&shell_env())
            .into_std()
            .stdin(Stdio::null())
            .output()
            .ok()?;
        let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
        combined.push_str(&String::from_utf8_lossy(&output.stderr));
        Some((output.status.code().unwrap_or(-1), combined))
    })
}

/// There while an install has not finished, beside `dir`.
fn unfinished(dir: &Path) -> PathBuf {
    dir.with_extension("installing")
}

/// Checks an existing venv (PythonEnvironment.check:34-47): a
/// non-executable interpreter fails with [`EnvFailure::Missing`] without
/// running anything (upstream's `.missing`), otherwise the verification
/// runs through `spawn` — success sets the shared cell, failure clears it
/// and reports [`EnvFailure::CheckFailed`]. The terminal `Finished` is
/// preceded by what the details disclosure shows: the verification run's
/// own output when it failed (python's import error), the installed
/// versions when build123d is too new, or the expected interpreter path when
/// the venv is missing — without them the sheet's
/// "Show Details" opens on an empty log.
pub fn check(dir: &Path, spawn: &Spawn) -> EnvHandle {
    let (events, handle) = channel();
    let cancel = Arc::clone(&handle.cancel);
    let dir = dir.to_path_buf();
    let spawn = Arc::clone(spawn);
    tokio::spawn(async move {
        let activity = Activity::default();
        let outcome = tokio::select! {
            outcome = check_run(&dir, &spawn, &activity) => outcome,
            () = cancel.notified() => {
                activity.stop().await;
                Err((EnvFailure::Canceled, None))
            }
        };
        if let Err((failure, detail)) = &outcome {
            let line = detail.clone().or_else(|| {
                matches!(failure, EnvFailure::Missing)
                    .then(|| interpreter_path(&dir).display().to_string())
            });
            if let Some(text) = line.filter(|text| !text.trim().is_empty()) {
                let _ = events.send(EnvEvent::Log(EnvLog::Text(text))).await;
            }
        }
        let _ = events
            .send(EnvEvent::Finished(outcome.map_err(|(failure, _)| failure)))
            .await;
    });
    handle
}

/// Installs (or repairs) the venv (PythonEnvironment.install:54-78). The
/// `isInstalling` re-entry guard lives with the app's state, which owns
/// [`EnvState`]; each call here drives one install to a terminal event —
/// a failing one closing with the `Installation failed` label and the
/// error line in the log before [`EnvEvent::Finished`]. `own` is the uv the
/// app fetches when the machine has neither uv nor a usable Python.
pub fn install(dir: &Path, spawn: &Spawn, probe: &Probe, own: Option<&OwnUv>) -> EnvHandle {
    install_quiet_after(QUIET, dir, spawn, probe, own)
}

/// [`install`] with its own measure of a silent download.
pub fn install_quiet_after(
    quiet: Duration,
    dir: &Path,
    spawn: &Spawn,
    probe: &Probe,
    own: Option<&OwnUv>,
) -> EnvHandle {
    let (events, handle) = channel();
    let cancel = Arc::clone(&handle.cancel);
    let dir = dir.to_path_buf();
    let spawn = Arc::clone(spawn);
    let probe = Arc::clone(probe);
    let own = own.cloned();
    tokio::spawn(async move {
        let activity = Activity::default();
        let outcome = tokio::select! {
            outcome = install_run(&dir, &spawn, &probe, own.as_ref(), &events, &activity) => outcome,
            () = cancel.notified() => {
                activity.stop().await;
                if let Some(own) = &own {
                    own.clear_partial();
                }
                let dir = dir.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = fs::remove_file(unfinished(&dir));
                    fs::remove_dir_all(dir)
                })
                .await;
                Err(EnvFailure::Canceled)
            }
            () = activity.watch(quiet, &events) => unreachable!("the watch never ends"),
        };
        let _ = events.send(EnvEvent::Finished(outcome)).await;
    });
    handle
}

/// Removes `dir`, ignoring errors, then installs. What was downloaded
/// before is used again: this is the setup sheet's Install and Try Again.
pub fn reinstall(dir: &Path, spawn: &Spawn, probe: &Probe, own: Option<&OwnUv>) -> EnvHandle {
    let _ = fs::remove_dir_all(dir);
    install(dir, spawn, probe, own)
}

/// [`reinstall`] that also discards what the app's own uv downloaded: the
/// Reinstall in Settings, for when something downloaded is broken.
pub fn start_over(dir: &Path, spawn: &Spawn, probe: &Probe, own: Option<&OwnUv>) -> EnvHandle {
    if let Some(own) = own {
        own.clear_downloads();
    }
    reinstall(dir, spawn, probe, own)
}

fn channel() -> (mpsc::Sender<EnvEvent>, EnvHandle) {
    let (sender, events) = mpsc::channel(256);
    let cancel = Arc::default();
    (sender, EnvHandle { events, cancel })
}

/// How long a download may send nothing before the person is told.
pub const QUIET: Duration = Duration::from_secs(30);

/// Fewer bytes than this in [`QUIET`] is silence: a waiting program still
/// writes a little.
const TRICKLE: u64 = 16 * 1024;

/// What an install is doing right now, for stopping it and for noticing a
/// download that has gone silent.
#[derive(Default)]
pub(super) struct Activity {
    /// The step's program.
    child: Mutex<Option<u32>>,
    downloading: AtomicBool,
    /// Bytes this process has received itself.
    pub(super) received: AtomicU64,
}

impl Activity {
    fn child(&self) -> Option<u32> {
        *self.child.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set_child(&self, pid: Option<u32>) {
        *self.child.lock().unwrap_or_else(|e| e.into_inner()) = pid;
    }

    /// Interrupts the step's program and everything it started, and kills
    /// what has not ended shortly after.
    async fn stop(&self) {
        let Some(pid) = self.child() else { return };
        // flatpak-spawn passes an interrupt on to the host's process group
        let pids = processes::tree(pid);
        for pid in &pids {
            let _ = host::signal(*pid, "-INT", PidSpace::Local);
        }
        let _ = tokio::task::spawn_blocking(move || {
            processes::finish_off(&pids, Duration::from_secs(2));
            processes::finish_off(&pids, Duration::from_secs(2));
        })
        .await;
    }

    /// Bytes downloaded or written so far; `None` when that cannot be seen.
    fn bytes(&self) -> Option<u64> {
        let own = self.received.load(Ordering::Relaxed);
        match self.child() {
            None => Some(own),
            // the host's program cannot be looked at from the sandbox
            Some(_) if host::through_portal() => None,
            Some(pid) => Some(own + processes::bytes_written(pid)),
        }
    }

    async fn watch(&self, quiet: Duration, events: &mpsc::Sender<EnvEvent>) {
        let tick = (quiet / 10).min(Duration::from_secs(1));
        let (mut mark, mut since, mut silent) = (0, Instant::now(), false);
        loop {
            tokio::time::sleep(tick).await;
            let bytes = self.bytes();
            let alive = !self.downloading.load(Ordering::Relaxed)
                || bytes.is_none_or(|bytes| bytes.abs_diff(mark) >= TRICKLE);
            if alive {
                mark = bytes.unwrap_or_default();
                since = Instant::now();
            }
            let now = !alive && (silent || since.elapsed() >= quiet);
            if now != silent {
                silent = now;
                let _ = events.send(EnvEvent::Silent(silent)).await;
            }
        }
    }
}

/// The check's outcome plus, on failure, the log line the setup sheet's
/// details show: the verification run's captured output (its stderr names
/// the missing module), the versions line, or `None` when there is nothing to show.
type CheckOutcome = Result<EnvReady, (EnvFailure, Option<String>)>;

async fn check_run(dir: &Path, spawn: &Spawn, activity: &Activity) -> CheckOutcome {
    if let Err(error) = host::ensure_available() {
        let message = error.to_string();
        return Err((EnvFailure::HostUnavailable(message.clone()), Some(message)));
    }
    let interpreter = interpreter_path(dir);
    // an install the app was closed under left only part of an environment
    if !is_whole(dir) {
        // Upstream's .missing: no process runs and the versions cell keeps
        // whatever a previous verification wrote.
        return Err((EnvFailure::Missing, None));
    }
    let argv = vec![
        interpreter.to_string_lossy().into_owned(),
        "-c".to_string(),
        VERIFY_SCRIPT.to_string(),
    ];
    let captured = run_captured_all(spawn, &argv, work_dir(dir), activity).await;
    let verified = captured
        .as_ref()
        .and_then(|(ok, stdout, _)| ok.then_some(stdout.clone()))
        .and_then(|stdout| parse_verification(&stdout));
    match verified {
        Some((version, versions)) if !is_supported_build123d(&version) => {
            set_shared_versions(None);
            Err((EnvFailure::Build123dTooNew { version }, Some(versions)))
        }
        Some((build123d_version, versions)) => {
            set_shared_versions(Some(versions.clone()));
            Ok(EnvReady {
                build123d_version,
                versions,
            })
        }
        None => {
            set_shared_versions(None);
            // the interpreter's own words for why it cannot verify ride the
            // failure as the details log: stderr first (python's import
            // errors), stdout only when stderr stayed quiet
            let detail = captured.map(|(_, stdout, stderr)| {
                if stderr.trim().is_empty() {
                    stdout
                } else {
                    stderr
                }
            });
            Err((EnvFailure::CheckFailed, detail))
        }
    }
}

async fn install_run(
    dir: &Path,
    spawn: &Spawn,
    probe: &Probe,
    own: Option<&OwnUv>,
    events: &mpsc::Sender<EnvEvent>,
    activity: &Activity,
) -> Result<EnvReady, EnvFailure> {
    let env = shell_env();
    if let Some(parent) = dir.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        let _ = fs::create_dir_all(parent);
    }
    let mut fetched = None;
    let steps = match locate_uv(&env, probe) {
        Some(uv) => uv_install_plan(&uv, dir),
        None => {
            // the search milestone precedes the scan, so its failure label
            // carries 0.05, not 0
            advance(events, 0.05, EnvStep::SearchingPython).await;
            match locate_python(&env, probe, events).await {
                Some(python) => venv_install_plan(&python, dir),
                None => {
                    let Some(own) = own else {
                        return Err(fail(events, 0.05, InstallError::PythonNotFound).await);
                    };
                    if !locator::is_executable_file(&own.program()) {
                        advance(events, 0.06, EnvStep::DownloadingInstaller).await;
                        activity.downloading.store(true, Ordering::Relaxed);
                        let fetch = own.fetch(events, (0.06, 0.1), &activity.received);
                        if let Err(error) = fetch.await {
                            let named = match &error {
                                InstallError::DownloadFailed { detail } => {
                                    let _ = events
                                        .send(EnvEvent::Log(EnvLog::Text(detail.clone())))
                                        .await;
                                    cause(detail)
                                }
                                _ => None,
                            };
                            return Err(fail(events, 0.06, named.unwrap_or(error)).await);
                        }
                    }
                    fetched = Some(own);
                    let mut steps = uv_install_plan(&own.program(), dir);
                    for step in &mut steps {
                        step.env = own.env();
                    }
                    steps
                }
            }
        }
    };
    let cwd = work_dir(dir).to_path_buf();
    let _ = fs::write(unfinished(dir), "");
    for step in &steps {
        advance(events, step.progress, step.step).await;
        let downloads = matches!(
            step.step,
            EnvStep::CreatingVenvWithUv | EnvStep::UpgradingPip | EnvStep::InstallingPackages
        );
        activity.downloading.store(downloads, Ordering::Relaxed);
        if let Err(failure) = run_step(step, &cwd, spawn, events, activity).await {
            return Err(fail(events, step.progress, failure).await);
        }
    }
    activity.downloading.store(false, Ordering::Relaxed);
    advance(events, 0.95, EnvStep::Verifying).await;
    let verified = verify_direct(dir, &env)
        .await
        .and_then(|(ok, output)| ok.then_some(output))
        .and_then(|output| parse_verification(&output));
    let Some((build123d_version, versions)) = verified else {
        return Err(fail(events, 0.95, InstallError::VerificationFailed).await);
    };
    let _ = fs::remove_file(unfinished(dir));
    advance(events, 1.0, EnvStep::Installed).await;
    set_shared_versions(Some(versions.clone()));
    if let Some(own) = fetched {
        own.clear_cache();
    }
    Ok(EnvReady {
        build123d_version,
        versions,
    })
}

/// The reason a failed program's (or download's) own words give, when they
/// name one a person can do something about.
fn cause(output: &str) -> Option<InstallError> {
    const DISK: [&str; 4] = [
        "no space left on device",
        "os error 28",
        "disk quota exceeded",
        "os error 122",
    ];
    const REFUSED: [&str; 6] = [
        "http status client error",
        "http status server error",
        "http status: 4",
        "http status: 5",
        "http error 4",
        "http error 5",
    ];
    const NETWORK: [&str; 21] = [
        "peer disconnected",
        "end of file",
        "the download stopped",
        "no data for",
        "error sending request",
        "client error (connect)",
        "dns error",
        "tcp connect error",
        "connection refused",
        "connection reset",
        "connection closed",
        "connection aborted",
        "network is unreachable",
        "no route to host",
        "timed out",
        "error decoding response body",
        "newconnectionerror",
        "name resolution",
        "readtimeouterror",
        "connection broken",
        "max retries exceeded",
    ];
    let output = output.to_lowercase();
    if output.contains("python downloads are set to 'never'")
        || output.contains("python-downloads = \"never\"")
    {
        return Some(InstallError::PythonDownloadsOff);
    }
    let has = |signs: &[&str]| signs.iter().any(|sign| output.contains(sign));
    if has(&DISK) {
        Some(InstallError::DiskFull)
    } else if has(&REFUSED) {
        Some(InstallError::DownloadRefused)
    } else if has(&NETWORK) {
        Some(InstallError::ConnectionLost)
    } else {
        None
    }
}

/// Closes out a failed install (Swift:73-76): the step label flips to the
/// [`EnvStep::InstallFailed`] with the bar holding the milestone the
/// install died at (upstream's per-line nudges may have crept it slightly
/// past), the error line lands in the log, and the failure travels on to
/// the terminal event.
async fn fail(events: &mpsc::Sender<EnvEvent>, progress: f64, error: InstallError) -> EnvFailure {
    let _ = events
        .send(EnvEvent::Progress {
            value: progress,
            step: EnvStep::InstallFailed,
        })
        .await;
    let _ = events
        .send(EnvEvent::Log(EnvLog::Failure(error.clone())))
        .await;
    EnvFailure::InstallFailed(error)
}

/// uv wins over the venv fallback (PythonEnvironment.install:62-66).
/// Resolution goes through the Probe seam over the dirs `find_executable`
/// searches — see the module doc for why discovery must be seam-mediated.
fn locate_uv(env: &HashMap<String, String>, probe: &Probe) -> Option<PathBuf> {
    locator::executable_dirs(env)
        .into_iter()
        .map(|dir| dir.join("uv"))
        .find_map(|candidate| {
            let (code, _) = probe(&candidate, &["--version".to_string()])?;
            (code == 0).then_some(candidate)
        })
}

/// The venv fallback's interpreter hunt
/// (PythonEnvironment.compatiblePython:100-114): candidates in order, each
/// probed with `--version`, accepted only inside the 3.10–3.13 window; the
/// winner is logged (EN catalog `trovato-in`).
async fn locate_python(
    env: &HashMap<String, String>,
    probe: &Probe,
    events: &mpsc::Sender<EnvEvent>,
) -> Option<PathBuf> {
    for name in python_candidates() {
        let Some(candidate) = locator::find_executable(name, env) else {
            continue;
        };
        let Some((code, output)) = probe(&candidate, &["--version".to_string()]) else {
            continue;
        };
        if code != 0 {
            continue;
        }
        let Some((major, minor)) = parse_python_version(&output) else {
            continue;
        };
        if !is_supported_python(major, minor) {
            continue;
        }
        // Debian and Ubuntu ship python3 without what `-m venv` needs
        let venv_works = probe(
            &candidate,
            &["-c".to_string(), "import ensurepip".to_string()],
        )
        .is_some_and(|(code, _)| code == 0);
        if !venv_works {
            continue;
        }
        let _ = events
            .send(EnvEvent::Log(EnvLog::FoundPython {
                version: output.trim().to_string(),
                path: candidate.clone(),
            }))
            .await;
        return Some(candidate);
    }
    None
}

/// One streamed step (PythonEnvironment.runStep:116-132): the command line
/// into the log, then every output line logged with a progress nudge. A
/// nonzero exit is the commandFailed error, named by the program's last
/// path component. The nudge accumulator is step-local — the preceding
/// advance set the milestone, and the next step's advance resets it.
async fn run_step(
    step: &InstallStep,
    cwd: &Path,
    spawn: &Spawn,
    events: &mpsc::Sender<EnvEvent>,
    activity: &Activity,
) -> Result<(), InstallError> {
    let InstallStep {
        progress,
        step,
        ref argv,
        ref env,
    } = *step;
    let _ = events
        .send(EnvEvent::Log(EnvLog::Text(format!("$ {}", argv.join(" ")))))
        .await;
    let name = argv
        .first()
        .and_then(|program| Path::new(program).file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let process = spawn(argv, cwd, env).map_err(|e| InstallError::SpawnFailed {
        command: name.clone(),
        error: e.to_string(),
    })?;
    let RunningProcess {
        pid,
        mut lines,
        exit_status,
        ..
    } = process;
    activity.set_child(Some(pid));
    let mut progress = progress;
    let mut said = String::new();
    while let Some(line) = lines.recv().await {
        let (Line::Stdout(text) | Line::Stderr(text)) = line;
        said.push_str(&text);
        said.push('\n');
        let _ = events.send(EnvEvent::Log(EnvLog::Text(text))).await;
        progress = nudge_progress(progress);
        let _ = events
            .send(EnvEvent::Progress {
                value: progress,
                step,
            })
            .await;
    }
    let status = exit_status.await;
    activity.set_child(None);
    if status.map(|status| status.success()).unwrap_or(false) {
        Ok(())
    } else {
        Err(cause(&said).unwrap_or(InstallError::CommandFailed { command: name }))
    }
}

/// Runs one command through the seam and returns `(exited 0, stdout)`,
/// waiting for the child to be reaped. Stderr lines flow past but are not
/// collected — upstream parses `output` only.
async fn run_captured(spawn: &Spawn, argv: &[String], cwd: &Path) -> Option<(bool, String)> {
    let (ok, stdout, _) = run_captured_all(spawn, argv, cwd, &Activity::default()).await?;
    Some((ok, stdout))
}

/// [`run_captured`] keeping every line: the check's diagnostic collects
/// stdout AND stderr — a python that cannot import build123d says so on
/// stderr, and the setup sheet's Show Details exists to surface exactly
/// that.
async fn run_captured_all(
    spawn: &Spawn,
    argv: &[String],
    cwd: &Path,
    activity: &Activity,
) -> Option<(bool, String, String)> {
    let process = spawn(argv, cwd, &[]).ok()?;
    let RunningProcess {
        pid,
        mut lines,
        exit_status,
        ..
    } = process;
    activity.set_child(Some(pid));
    let mut stdout = String::new();
    let mut stderr = String::new();
    while let Some(line) = lines.recv().await {
        match line {
            Line::Stdout(text) => {
                stdout.push_str(&text);
                stdout.push('\n');
            }
            Line::Stderr(text) => {
                stderr.push_str(&text);
                stderr.push('\n');
            }
        }
    }
    let status = exit_status.await.ok()?;
    activity.set_child(None);
    Some((status.success(), stdout, stderr))
}

/// The post-install verification, run directly rather than through the
/// Spawn seam (module doc): buffered output, no streaming, environment
/// replaced wholesale like every ProcessRunner run.
async fn verify_direct(dir: &Path, env: &HashMap<String, String>) -> Option<(bool, String)> {
    host::ensure_available().ok()?;
    let output = HostCommand::new(interpreter_path(dir))
        .arg("-c")
        .arg(VERIFY_SCRIPT)
        .current_dir(work_dir(dir))
        .env_clear()
        .envs(
            env.iter()
                .map(|(key, value)| (key.as_str(), value.as_str())),
        )
        .into_tokio()
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .ok()?;
    Some((
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    ))
}

/// One upstream `advance(to:step:)`: the progress milestone, then the step
/// text into the log.
async fn advance(events: &mpsc::Sender<EnvEvent>, value: f64, step: EnvStep) {
    let _ = events.send(EnvEvent::Progress { value, step }).await;
    let _ = events.send(EnvEvent::Log(EnvLog::Step(step))).await;
}

/// Where a driver's children run: the venv's parent (created by install) —
/// a stable existing directory even when `dir` itself does not exist yet.
fn work_dir(dir: &Path) -> &Path {
    dir.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(dir)
}
