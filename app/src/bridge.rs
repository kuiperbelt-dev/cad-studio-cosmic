//! The engine bridge: turn driving, the send queue, the build pipeline, and
//! the drain loop that carries [`EngineEvent`]s to the app layer — the port
//! of upstream's Project.swift turn plumbing (sendDraft/send at 177-200, the
//! queue at 72-73 and 279-304) and build plumbing (setParameter/build/
//! buildDidFinish at 343-416) wrapped around the engine's
//! [`Session::send`] lifecycle dance and [`run_model`] runner.
//!
//! The bridge is split in two halves the message stream joins:
//! - a [`Bridge`] is the app layer's command handle (`enqueue`/`cancel`/
//!   `resume_queue`, plus the build pipeline's `set_parameter`/`start_build`)
//!   with the synchronous guards upstream checks on the main actor — busy,
//!   python readiness, model.py presence — and the observed state the
//!   parameter panel and status line read (parameters, versions,
//!   `build_error`, `missing_outputs`, `activity`);
//! - a driver task owns the [`Session`], the FIFO queue, the pause flag, and
//!   the build drain, and turns engine events into [`Message`]s the app
//!   applies to its [`crate::chat::ChatState`] — the same events also fold
//!   into a driver-side transcript that `save_chat` persists at every turn
//!   end (upstream `agentDidFinish`'s `chat.save()`, Project.swift:262-278),
//!   so chat.json survives with no window open.
//!
//! The halves share one [`Pipeline`] cell behind a mutex: the handle's
//! guards must read the same busy flag the driver moves (upstream's
//! `isBusy` is `activity.isWorking`, one main-actor field both sides touch;
//! here the activity in the cell plays that role — a send or build marks it
//! `Working` synchronously before the command leaves, so no window exists
//! where a `set_parameter` can slip past a turn that is already starting).
//!
//! The drain law: commands are absorbed between EVERY
//! pair of event translations and selected against while waiting for the next
//! event, and the forward channel is unbounded — a slow consumer (or the
//! engine's 256-deep backpressure) can never wedge a cancel.
//!
//! Queue semantics: a send while a turn or build runs is queued FIFO, and
//! the queue always goes out whole, as ONE turn ([`QueuedSend::merged`];
//! upstream sends its items one at a time). After a success it auto-runs
//! after 1.0 s. ANY other end — failure, a stopped turn or build, or the
//! event channel closing without a [`EngineEvent::TurnFinished`] — pauses
//! it until `resume_queue` (upstream `sendQueuedNow`) or the next send. A
//! send arriving while nothing runs starts immediately and takes every
//! queued item with it, ahead of its own text. A build eats a pending delay
//! (the queue re-arms at the build's end).

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use cosmic::iced::futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use engine::agent::attachments;
use engine::agent::claude::TurnRequest;
use engine::agent::locator::AgentKind;
use engine::agent::session::{
    EngineEvent, PermissionAnswerer, Session, TEST_CLAUDE_ENV, TurnHandle, TurnOutcome,
};
use engine::project::folder;
use engine::project::manifest::Manifest;
use engine::project::outputs::missing_files;
use engine::project::parameters::{
    ModelParameter, ParameterError, ordered_parameters, set_parameter as rewrite_parameter,
};
use engine::project::store::{self, Action, ChatMessage, ProjectMetadata, Role};
use engine::project::turn_backup::{self, PutBack, Recovery};
use engine::project::versions::Replace;
use engine::project::versions::{self, ProjectVersion};
use engine::python::env::{EnvState, interpreter_path, venv_dir};
use engine::python::model::{BuildEvent, BuildHandle, BuildOutcome, run_model};
use engine::python::warm::WarmBuilder;
use engine::settings::{Settings, settings_path};
use time::OffsetDateTime;
use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::mpsc::{self, UnboundedReceiver as CmdReceiver, UnboundedSender as CmdSender};
use uuid::Uuid;

use crate::activity::{self, Activity, Signal};
use crate::chat::ChatState;
use crate::fl;
use crate::settings_store::SettingsStore;

/// Why a pipeline command refused (upstream's guard branches in
/// `setParameter`/`build`/`send`, Project.swift:343-362 and 373-391).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildRefusal {
    /// A turn or build is running (upstream `isBusy`).
    Busy,
    /// The Python environment is not verified — the setup sheet follows
    /// (upstream `PythonEnvironment.shared.isSetupSheetPresented = true`).
    PythonNotReady,
    /// No model.py in the project root (upstream `hasModelScript`).
    NoModelScript,
}

/// The state the handle and the driver share (upstream keeps all of this on
/// the one main-actor `Project` both sides touch). The activity doubles as
/// the busy flag; `draft` holds a refused send's text (upstream
/// `chat.draft = text`) until the next send takes it.
struct Pipeline {
    python_state: EnvState,
    activity: Activity,
    versions: Vec<ProjectVersion>,
    parameters: Vec<ModelParameter>,
    build_error: Option<String>,
    /// The last script that failed to build, and what it printed.
    failure: Option<(Vec<u8>, String)>,
    missing_outputs: Vec<String>,
    /// model.py differs from the current version's: the part and the files
    /// in output/ are not what the script says.
    unbuilt: bool,
    sheet_requested: bool,
    /// A build asked for while the setup was still being checked, with its
    /// version prompt.
    waiting_build: Option<Option<String>>,
    /// The app is going: whatever ends now was stopped.
    quitting: bool,
    /// The turn running in this process, from before its agent starts until
    /// it, and the build after it, are over.
    turn: Option<TurnHold>,
    /// Held while the copy is made, put back or settled, which takes too long
    /// to keep the pipeline locked. `quit` waits on it.
    settling: Arc<Mutex<()>>,
    draft: Option<String>,
    /// The warm builder (a fork-per-build python server with build123d
    /// pre-imported — see [`engine::python::warm`]), started once python
    /// verifies and dropped when it stops being Ready (a reinstall swaps
    /// the interpreter underneath it). `None` while a start is in flight
    /// or after a failure: every build then takes the cold spawn.
    warm: Option<WarmBuilder>,
    warm_starting: bool,
    /// The compare picker's selection (`None` = "Nessuna"); the overlay's
    /// previous values below parse from that version's stored model.py.
    compare_version: Option<i64>,
    comparison_parameters: BTreeMap<String, f64>,
}

/// What the running turn can be undone with.
struct TurnHold {
    /// A copy was made for this turn; without it nothing is put back.
    held: bool,
    /// model.py as the turn found it.
    script_before: Option<Vec<u8>>,
}

/// The version the project is at, when the history holds it.
fn current_version(root: &Path, versions: &[ProjectVersion]) -> Option<i64> {
    let current = store::load_metadata_or_new(root).current_version;
    current.filter(|number| versions.iter().any(|v| v.number == *number))
}

/// Whether model.py has moved on from the last version that built.
fn unbuilt(root: &Path, versions: &[ProjectVersion]) -> bool {
    let current = current_version(root, versions);
    current.is_some() && versions::has_changes(root, versions, current)
}

/// Put the current version's build files back in output/; what was there
/// is kept. `false` when there is no such version or it could not be done.
fn last_good_outputs(root: &Path, versions: &[ProjectVersion]) -> bool {
    let Some(number) = current_version(root, versions) else {
        return false;
    };
    let outputs = folder::output_dir(&folder::version_dir(root, number));
    outputs.is_dir() && versions::restore_outputs(root, &outputs, Replace::BuildFiles).is_ok()
}

/// Settle a turn that never ended (the app closed or died under it) and say
/// in the chat what happened. The text is what the status line shows.
fn settle_cut_off_turn(root: &Path) -> Option<String> {
    let (text, detail) = match turn_backup::recover(root) {
        Recovery::Nothing => return None,
        Recovery::PutBack => (fl!("stopped-unchanged"), None),
        Recovery::ScriptOnly => (fl!("stopped-script-only"), None),
        Recovery::Left(copy) => (fl!("cut-off-left"), Some(copy.display().to_string())),
        Recovery::Failed => (fl!("stopped-not-put-back"), None),
    };
    note(root, text.clone(), detail);
    Some(text)
}

/// How a turn, or the build that follows it, came to its end.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Ending {
    /// It ran to its end: what it wrote stays.
    Done,
    /// It failed, or the agent died without a word: what it wrote stays, and
    /// the script from before is kept.
    Broke,
    /// Stopped, or the app is going: the part goes back.
    Stopped,
}

/// What [`end_turn`] did.
enum Ended {
    /// No turn was running here, or it had been ended already.
    NoTurn,
    /// Nothing was put back.
    AsItIs,
    PutBack,
    /// A stop could not put the part back; what to say.
    NotPutBack(String),
}

/// The project's settling lock. Taken before the pipeline's, never under it.
fn settling(pipeline: &Mutex<Pipeline>) -> Arc<Mutex<()>> {
    let pipeline = pipeline.lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(&pipeline.settling)
}

/// The one place that decides what becomes of the running turn's copy. It
/// takes the turn, so each is ended once, and a copy no running turn made is
/// never touched.
fn end_turn(root: &Path, pipeline: &Mutex<Pipeline>, ending: Ending) -> Ended {
    let settling = settling(pipeline);
    let _settling = settling.lock().unwrap_or_else(|e| e.into_inner());
    // the window draws from the pipeline, so it is not held over the files
    let (turn, ending) = {
        let mut pipeline = pipeline.lock().unwrap_or_else(|e| e.into_inner());
        let Some(turn) = pipeline.turn.take() else {
            return Ended::NoTurn;
        };
        let quitting = pipeline.quitting;
        (turn, if quitting { Ending::Stopped } else { ending })
    };
    match ending {
        Ending::Done if turn.held => drop(turn_backup::discard(root)),
        Ending::Broke if turn.held => drop(turn_backup::set_aside_held(root)),
        Ending::Stopped if turn.held => match turn_backup::put_back(root) {
            Ok(PutBack::All) => return Ended::PutBack,
            Ok(PutBack::ScriptOnly) => {
                return Ended::NotPutBack(fl!("stopped-script-only"));
            }
            Ok(PutBack::NoCopy) => {}
            Err(_) => return Ended::NotPutBack(fl!("stopped-not-put-back")),
        },
        Ending::Stopped => {
            if std::fs::read(folder::model_script(root)).ok() != turn.script_before {
                return Ended::NotPutBack(fl!("stopped-changed"));
            }
        }
        Ending::Done | Ending::Broke => {}
    }
    Ended::AsItIs
}

/// A line of the app's own at the end of the stored chat.
fn note(root: &Path, text: String, detail: Option<String>) {
    let Some(mut chat) = chat_to_write(root) else {
        return;
    };
    chat.push(ChatMessage {
        id: Uuid::new_v4(),
        role: Role::System,
        text,
        date: OffsetDateTime::now_utc(),
        tool: None,
        detail,
        action: None,
        attachments: Vec::new(),
    });
    let _ = store::save_chat(root, &chat);
}

/// The stored chat, to be added to and saved again. A damaged file is moved
/// aside first; `None` when it cannot be read just now, so nothing may be
/// written over it.
fn chat_to_write(root: &Path) -> Option<Vec<ChatMessage>> {
    store::keep_unreadable_files(root);
    match store::load_chat(root) {
        Ok(chat) => Some(chat),
        Err(err) if err.is_not_found() => Some(Vec::new()),
        Err(_) => None,
    }
}

/// Start model.py: warm when a live builder answers, cold otherwise. A warm
/// failure is only ever a fallback signal, never a build failure.
fn spawn_model(
    warm: Option<WarmBuilder>,
    interpreter: &Path,
    root: &Path,
) -> std::io::Result<BuildHandle> {
    match warm.filter(|warm| warm.alive()) {
        Some(warm) => warm.run(root).or_else(|_| run_model(interpreter, root)),
        None => run_model(interpreter, root),
    }
}

impl Pipeline {
    /// The observed state a fresh project opens with: the version history
    /// and the manifest's parameter list (no missing outputs: only a
    /// finished turn or a successful build checks them). The
    /// activity opens Idle by construction: nothing persists in-flight turn
    /// state (a mid-turn crash leaves only the chat's trailing user row and
    /// the stored session id), and a previous process's agent subprocess
    /// cannot exist by the time this loads — the app reaps orphans at
    /// startup — so a cold start never believes a turn is in flight.
    /// [`crate::bridge::tests::cold_start_over_crashed_store_starts_turns`]
    /// pins the whole law end to end.
    fn load(root: &Path) -> Self {
        let versions = versions::load_versions(root);
        let unbuilt = unbuilt(root, &versions);
        Self {
            python_state: EnvState::Unknown,
            activity: if unbuilt {
                Activity::Failed(fl!("not-built"))
            } else {
                Activity::Idle
            },
            versions,
            unbuilt,
            parameters: refresh_parameters(root),
            build_error: None,
            failure: None,
            // empty until a turn or a successful build checks the outputs
            // (Project.swift:86, :266, :398)
            missing_outputs: Vec::new(),
            sheet_requested: false,
            waiting_build: None,
            quitting: false,
            turn: None,
            settling: Arc::default(),
            draft: None,
            warm: None,
            warm_starting: false,
            compare_version: None,
            comparison_parameters: BTreeMap::new(),
        }
    }

    fn busy(&self) -> bool {
        self.activity.is_working()
    }

    fn python_ready(&self) -> bool {
        matches!(self.python_state, EnvState::Ready { .. })
    }

    /// Upstream `send()`'s pre-task state (Project.swift:201-203): the stale
    /// build error clears and the working activity opens, naming the engine
    /// the turn runs under. EVERY turn start runs this — a handle-issued
    /// send, the 1 s auto-run, and a resume all go through the same
    /// `send()` upstream, and the busy flag must not care who started the
    /// turn.
    fn begin_turn(&mut self, engine: AgentKind) {
        self.build_error = None;
        self.activity = activity::next(Signal::TurnStarted, false, engine);
    }
}

/// The manifest's parameters in model.py order — the panel list the bridge
/// refreshes after every build and turn end (upstream `output.reload()` +
/// `orderedParameters`). Pure: a missing manifest or model.py reads as no
/// parameters.
pub fn refresh_parameters(root: &Path) -> Vec<ModelParameter> {
    match Manifest::load(&folder::output_dir(root).join(folder::MANIFEST)) {
        Ok(manifest) => {
            let script = std::fs::read_to_string(folder::model_script(root)).unwrap_or_default();
            ordered_parameters(&manifest.parameters, &script)
        }
        Err(_) => Vec::new(),
    }
}

/// The CAD contract every agent turn runs under — upstream loads
/// `CADSystemPrompt.md` from its app bundle and passes an empty string when
/// the resource is missing; an empty template here would mean turns without
/// the contract, so [`Bridge`] is built with this verbatim copy of the
/// upstream fixture.
pub const SYSTEM_TEMPLATE: &str = include_str!("../resources/CADSystemPrompt.md");

/// The gap between a successful turn and the next queued send
/// (Project.swift:296-300's `Task.sleep(for: .seconds(1))`).
const QUEUE_DELAY: Duration = Duration::from_secs(1);

/// How long quitting waits for a signalled child before killing it.
const QUIT_GRACE: Duration = Duration::from_millis(500);

/// How long a failed turn that changed model.py waits for the app to be told
/// to go.
const LOGOUT_GRACE: Duration = Duration::from_millis(500);

/// How long a dropped bridge waits for its stopped agent to fall silent.
const STOP_GRACE: Duration = Duration::from_secs(5);

/// What the driver reports to the app layer. One variant per engine event,
/// plus the lifecycle edges the events cannot carry: a turn starting (the
/// user row to append — upstream appends it in `send`, before the agent
/// runs), the event channel closing without a terminal (fail open and leave
/// the running state), and queue/pause changes (upstream exposes
/// `queue`/`isQueuePaused` as observed state the queue list renders).
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    /// A send actually started (never a queued one): append the user row.
    /// `attachments` carries the `references/<stamp>-<n>-<name>` COPY names
    /// the bridge just made (upstream's row stores the copies,
    /// Project.swift:201) — render them root-relative. `engine` is the
    /// engine the turn runs, as the engine decided it
    /// (`TurnHandle::engine`), so the window names the turn's rows with it.
    TurnStarted {
        prompt: String,
        attachments: Vec<String>,
        engine: AgentKind,
    },
    /// One engine event, in arrival order — apply to the chat state.
    Event(EngineEvent),
    /// The event channel closed without a [`EngineEvent::TurnFinished`]:
    /// the running tools have been failed open and saved; leave the
    /// running state.
    Closed,
    /// The queue's contents and pause state after a change.
    QueueChanged {
        queue: Vec<QueuedItem>,
        paused: bool,
    },
    /// A slider commit rewrote model.py (before any build it may trigger).
    ParameterCommitted { name: String, value: f64 },
    /// One build event, in arrival order — the build's forward of each
    /// streamed output line and its finish, parallel to [`Message::Event`].
    BuildEventBridge(engine::python::model::BuildEvent),
    /// A build ended and its disk writes (failure row, version snapshot,
    /// metadata) have landed — the outcome is the runner's classification.
    BuildFinished {
        outcome: BuildOutcome,
        version_prompt: Option<String>,
    },
    /// A successful turn's tail (refresh, version recording, metadata save)
    /// has landed on disk (upstream `agentDidFinish`, Project.swift:262-278).
    TurnSuccessBookkeeping,
    /// A command refused on python readiness: present the setup sheet
    /// (the bridge never touches windows; the app maps this to the python setup sheet).
    PythonSheetRequested,
}

/// One command from the app layer to the driver.
enum Command {
    Enqueue {
        prompt: String,
        attachments: Vec<String>,
    },
    Cancel,
    /// The user's answer to the running turn's permission question.
    AnswerPermission {
        request_id: String,
        option_id: Option<String>,
    },
    ResumeQueue,
    /// Drop one queued send by id (upstream `removeQueued`,
    /// Project.swift:278-283): the queue un-pauses when this empties it.
    RemoveQueued(Uuid),
    /// A build whose guards already passed: the handle the bridge spawned
    /// (upstream `task = Task { … }`), for the driver to drain.
    StartBuild {
        handle: BuildHandle,
        version_prompt: Option<String>,
    },
}

/// A queued send (upstream `QueuedMessage`): the FIFO entry the queue holds
/// while a turn runs, carrying the ORIGINAL request paths — the copies are
/// made when the turn starts, never at enqueue (Project.swift:177-190). The
/// id is the identity the queue list renders and [`Bridge::remove_queued`]
/// addresses (upstream's items are full `ChatMessage`s with UUIDs).
#[derive(Debug, Clone, PartialEq)]
struct QueuedSend {
    id: Uuid,
    prompt: String,
    attachments: Vec<String>,
}

impl QueuedSend {
    fn new(prompt: String, attachments: Vec<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            prompt,
            attachments,
        }
    }

    /// Several sends as one, in order: the texts as separate paragraphs
    /// (an attachments-only send has none) and all the attachments. `None`
    /// when there is nothing to send.
    fn merged(sends: impl IntoIterator<Item = QueuedSend>) -> Option<Self> {
        sends.into_iter().reduce(|mut whole, next| {
            if !whole.prompt.is_empty() && !next.prompt.is_empty() {
                whole.prompt.push_str("\n\n");
            }
            whole.prompt.push_str(&next.prompt);
            whole.attachments.extend(next.attachments);
            whole
        })
    }
}

/// A queued send as the app layer sees the queue (upstream exposes the full
/// `ChatMessage` items; the shell needs identity, preview text and the image
/// count).
#[derive(Debug, Clone, PartialEq)]
pub struct QueuedItem {
    pub id: Uuid,
    pub text: String,
    pub images: usize,
}

impl From<&QueuedSend> for QueuedItem {
    fn from(send: &QueuedSend) -> Self {
        Self {
            id: send.id,
            text: send.prompt.clone(),
            // upstream counts every attachment (ChatInputView.swift:218-219)
            images: send.attachments.len(),
        }
    }
}

/// The app layer's handle onto the driver: clone-free by design, so dropping
/// it is the shutdown signal (the driver cancels any running turn or build
/// and reaps the engine's process registry — upstream's quit path reaps
/// orphans).
pub struct Bridge {
    commands: CmdSender<Command>,
    out: UnboundedSender<Message>,
    pipeline: Arc<Mutex<Pipeline>>,
    root: PathBuf,
    interpreter: Interpreter,
    /// The driver's session configuration, consulted only for the working
    /// label a send shows before the driver starts it (the driver's
    /// [`Message::TurnStarted`] then names the engine the turn runs).
    session: Session,
    /// How often [`Bridge::cancel`] was asked for.
    #[cfg(test)]
    cancels: std::sync::atomic::AtomicUsize,
}

/// [`Bridge::with_interpreter`]'s pending launch — a named construction seam
/// so tests (and any embedder with its own interpreter) read as a sentence.
pub struct BridgeBuilder {
    interpreter: PathBuf,
}

impl BridgeBuilder {
    /// [`Bridge::launch`] with the builder's interpreter.
    pub fn launch(
        self,
        settings: Settings,
        root: impl Into<PathBuf>,
    ) -> (Bridge, UnboundedReceiver<Message>) {
        Bridge::launch_with(
            Interpreter(Some(self.interpreter)),
            settings,
            settings_path(),
            root,
        )
    }
}

impl Bridge {
    /// The bridge plus the message stream to return from the app's `init` or
    /// `update`, its turns reading their settings fresh from `settings`.
    /// Must be called inside the tokio runtime cosmic runs on.
    pub fn new(
        settings: &SettingsStore,
        root: impl Into<PathBuf>,
    ) -> (Self, cosmic::Task<Message>) {
        let (bridge, messages) = Self::launch_with(
            Interpreter::default(),
            settings.load(),
            settings.path().to_path_buf(),
            root,
        );
        (bridge, cosmic::task::stream(messages))
    }

    /// [`Bridge::new`] without the `cosmic::Task` wrapper: spawns the driver
    /// and returns its message stream raw. A `cosmic::Task`'s stream is
    /// private to the iced runtime, so headless drivers (tests, the
    /// wrap slice) tap here — the same seam pattern as the engine's
    /// `CAD_TEST_CLAUDE` override.
    pub fn launch(
        settings: Settings,
        root: impl Into<PathBuf>,
    ) -> (Self, UnboundedReceiver<Message>) {
        Self::launch_with(Interpreter::default(), settings, settings_path(), root)
    }

    /// `settings_file` is the file each turn re-reads its settings from;
    /// a scripted agent under test (the engine's override seam) ignores it,
    /// so the developer's own settings cannot decide a test turn.
    fn launch_with(
        interpreter: Interpreter,
        settings: Settings,
        settings_file: PathBuf,
        root: impl Into<PathBuf>,
    ) -> (Self, UnboundedReceiver<Message>) {
        let root = root.into();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (msg_tx, msg_rx) = unbounded();
        let (chat, metadata) = store::keep_unreadable_files(&root);
        for (text, kept) in [
            (fl!("chat-unreadable"), chat),
            (fl!("project-file-unreadable"), metadata),
        ] {
            if let Some(kept) = kept {
                note(&root, text, Some(kept.display().to_string()));
            }
        }
        let cut_off = settle_cut_off_turn(&root);
        let mut loaded = Pipeline::load(&root);
        if let Some(text) = cut_off {
            loaded.activity = Activity::Failed(text);
        }
        let pipeline = Arc::new(Mutex::new(loaded));
        let mut session = Session::new(settings).with_system_template(SYSTEM_TEMPLATE);
        // the per-turn settings re-read (the engine picker flips the runner
        // mid-conversation)
        if std::env::var_os(TEST_CLAUDE_ENV).is_none() {
            session = session.with_settings_file(settings_file);
        }
        let mut drive = Drive::new(root.clone(), cmd_rx, msg_tx.clone(), Arc::clone(&pipeline));
        drive.interpreter = interpreter.clone();
        tokio::spawn(drive.run(session.clone()));
        // a session left large and idle while the project was closed is
        // compacted in the background now; the first send preempts it
        session.arm_idle_compaction(&root);
        (
            Self {
                commands: cmd_tx,
                out: msg_tx,
                pipeline,
                root,
                interpreter,
                session,
                #[cfg(test)]
                cancels: Default::default(),
            },
            msg_rx,
        )
    }

    /// Override the interpreter builds run (default: the shared venv's
    /// `bin/python`). Tests point this at the fake-python wrapper — the
    /// same seam pattern as the engine's `CAD_TEST_CLAUDE` override.
    pub fn with_interpreter(interpreter: impl Into<PathBuf>) -> BridgeBuilder {
        BridgeBuilder {
            interpreter: interpreter.into(),
        }
    }

    fn pipeline(&self) -> MutexGuard<'_, Pipeline> {
        self.pipeline.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Send a message: runs immediately when no turn is running, with
    /// anything still queued ahead of it, and joins the queue otherwise
    /// (upstream `sendDraft`). Refused while python is
    /// not ready — the draft is kept, the setup sheet requested, and the
    /// refusal named in the activity (upstream `send`, Project.swift:192-196,
    /// plus the status line every other refusal here already gets). The
    /// prompt is the user's text verbatim — the engine builds the full turn
    /// prompt around it.
    pub fn enqueue(&self, prompt: String, attachments: Vec<String>) -> Result<(), BuildRefusal> {
        {
            let mut pipeline = self.pipeline();
            if pipeline.busy() && pipeline.waiting_build.is_none() {
                // upstream sendDraft's busy branch: onto the queue
            } else if !pipeline.python_ready() {
                pipeline.draft = Some(prompt);
                pipeline.sheet_requested = true;
                pipeline.activity = Activity::Failed(python_refusal_text());
                let _ = self.out.unbounded_send(Message::PythonSheetRequested);
                return Err(BuildRefusal::PythonNotReady);
            } else {
                // the handle-side half of send()'s pre-task state: marking
                // busy HERE keeps the flag ahead of the driver's turn start
                // (the driver-side half lives in start_turn, which every
                // turn-start path reaches and which names the engine the
                // turn actually runs)
                pipeline.begin_turn(self.session.turn_settings().agent_kind());
                pipeline.draft = None;
            }
        }
        let _ = self.commands.send(Command::Enqueue {
            prompt,
            attachments,
        });
        Ok(())
    }

    /// Drop one queued send (upstream `removeQueued`, Project.swift:278-283):
    /// the running turn is untouched; the queue un-pauses when this empties
    /// it.
    pub fn remove_queued(&self, id: Uuid) {
        let _ = self.commands.send(Command::RemoveQueued(id));
    }

    /// Commit one parameter: rewrites model.py, then rebuilds (upstream
    /// `setParameter`, Project.swift:343-362 — busy is the ONLY refusal; the
    /// rewrite happens whatever python's state, and the build it triggers is
    /// the one that refuses on readiness, sheet included).
    pub fn set_parameter(&mut self, name: &str, value: f64) -> Result<(), BuildRefusal> {
        if self.pipeline().busy() {
            return Err(BuildRefusal::Busy);
        }
        // upstream's guard reads the script with `try?` (Project.swift:344):
        // ANY read failure — missing, unreadable, any kind — returns
        // silently before anything happens. The pre-read is what splits
        // read from write failures downstream; the second read inside the
        // engine helper is the price of not widening its error type.
        if std::fs::read_to_string(folder::model_script(&self.root)).is_err() {
            return Ok(());
        }
        match rewrite_parameter(&self.root, name, value) {
            Ok(rewrite) => {
                {
                    let mut pipeline = self.pipeline();
                    if let Some(row) = pipeline.parameters.iter_mut().find(|p| p.name == name) {
                        row.value = value;
                    }
                }
                // until a build says otherwise, the part is the old script's
                self.check_not_built();
                let _ = self.out.unbounded_send(Message::ParameterCommitted {
                    name: name.to_owned(),
                    value,
                });
                // the build's own guards refuse (and request the sheet)
                // with the rewrite already on disk — upstream parity
                let _ = self.start_build(Some(format!("{name} = {}", rewrite.literal)));
                Ok(())
            }
            Err(ParameterError::NotFound { .. }) => {
                self.pipeline().activity =
                    Activity::Failed(fl!("parametro-non-trovato-in-model-py", name = name));
                Ok(())
            }
            // the read above succeeded, so an io error now is the WRITE
            // failing — upstream's catch sets the failed activity
            Err(ParameterError::Io(err)) => {
                self.pipeline().activity = Activity::Failed(err.to_string());
                Ok(())
            }
        }
    }

    /// Build model.py with the project interpreter (upstream `build`,
    /// Project.swift:373-391): busy, python readiness, and model.py
    /// presence guard, then the working activity and a clear `build_error`
    /// before the runner spawns.
    pub fn start_build(&mut self, version_prompt: Option<String>) -> Result<(), BuildRefusal> {
        {
            let mut pipeline = self.pipeline();
            if pipeline.busy() {
                return Err(BuildRefusal::Busy);
            }
            // moments after the start the answer is still coming
            if pipeline.python_state == EnvState::Checking {
                pipeline.waiting_build = Some(version_prompt);
                pipeline.activity = Activity::Working(fl!("checking-python"));
                return Ok(());
            }
            if !pipeline.python_ready() {
                pipeline.sheet_requested = true;
                // same surface as enqueue's refusal: without it a refused
                // build/parameter commit leaves no status-line trace (the
                // window folds this activity at both call sites)
                pipeline.activity = Activity::Failed(python_refusal_text());
                let _ = self.out.unbounded_send(Message::PythonSheetRequested);
                return Err(BuildRefusal::PythonNotReady);
            }
        }
        if !folder::model_script(&self.root).exists() {
            self.pipeline().activity = Activity::Failed(fl!("nessun-model-py-da-compilare"));
            return Err(BuildRefusal::NoModelScript);
        }
        let warm = self.pipeline().warm.clone();
        match spawn_model(warm, &self.interpreter.path(), &self.root) {
            Ok(handle) => {
                {
                    let mut pipeline = self.pipeline();
                    pipeline.activity = Activity::Working(fl!("compilazione-di-model-py"));
                    pipeline.build_error = None;
                }
                let _ = self.commands.send(Command::StartBuild {
                    handle,
                    version_prompt,
                });
                Ok(())
            }
            // upstream build()'s catch: a spawn failure sets the build
            // error without a process ever running
            Err(err) => {
                let mut pipeline = self.pipeline();
                crate::settings_store::log(&format!("the build could not start: {err}"));
                pipeline.build_error = Some(err.to_string());
                pipeline.activity =
                    Activity::Failed(fl!("la-compilazione-di-model-py-non-riuscita"));
                Ok(())
            }
        }
    }

    /// The build-failure row's action (upstream `askClaudeToFix`,
    /// Project.swift:258-260): the traceback goes back as an ordinary turn.
    pub fn ask_agent_to_fix(&self, traceback: &str) -> Result<(), BuildRefusal> {
        self.enqueue(
            fl!(
                "l-esecuzione-di-model-py-non-riesce-con-questo-errore-correggi-lo-script",
                error = traceback
            ),
            Vec::new(),
        )
    }

    /// Swap a recorded version's script and outputs back in (upstream
    /// `restore`, Project.swift:308-321): refuses while busy; on success the
    /// metadata points at the restored version and the observed state reloads
    /// — parameters re-read from the restored manifest, `build_error` and
    /// `missing_outputs` cleared, the activity announcing the restore. The
    /// conversation and the agent's session stay. An engine failure surfaces
    /// as the failed activity plus `build_error`.
    ///
    /// Parity note: upstream does NOT reset `compareVersion` on restore —
    /// the picker's selection survives the swap, so the port keeps it too.
    pub fn restore(&mut self, number: i64) -> Result<(), BuildRefusal> {
        if self.pipeline().busy() {
            return Err(BuildRefusal::Busy);
        }
        // the menu only offers recorded numbers; a miss (a history that
        // changed under the app) takes the failure branch, not a panic
        let outcome = self
            .pipeline()
            .versions
            .iter()
            .find(|version| version.number == number)
            .map(|version| versions::restore(&self.root, version).map_err(|err| err.to_string()))
            .unwrap_or_else(|| Err(fl!("version-not-in-history", version = number)));
        match outcome {
            Ok(()) => {
                // the conversation goes on: only the part goes back
                let _ = store::update_metadata(&self.root, |metadata| {
                    metadata.current_version = Some(number);
                });
                let mut pipeline = self.pipeline();
                pipeline.parameters = refresh_parameters(&self.root);
                pipeline.missing_outputs = Vec::new();
                pipeline.build_error = None;
                pipeline.unbuilt = false;
                pipeline.activity =
                    Activity::Succeeded(fl!("versione-lld-ripristinata", version = number));
                Ok(())
            }
            Err(err) => {
                let mut pipeline = self.pipeline();
                pipeline.build_error = Some(err);
                pipeline.activity = Activity::Failed(fl!(
                    "impossibile-ripristinare-la-versione-lld",
                    version = number
                ));
                Ok(())
            }
        }
    }

    /// The compare picker's selection (upstream `compareVersion`): store
    /// the choice and parse the previous parameter values from that
    /// version's stored model.py copy — a slider rewrite never regenerates
    /// the manifest, so the model source is the only value that stays
    /// truthful. `None` ("Nessuna") empties them. The ghost MESH the
    /// orange values annotate is staged by `compare_pane`, not here.
    pub fn compare_with(&mut self, number: Option<i64>) {
        let mut pipeline = self.pipeline();
        pipeline.comparison_parameters = versions::comparison_parameters(&self.root, number);
        pipeline.compare_version = number;
    }

    /// Interrupt the running turn or build (SIGINT now, SIGTERM after 3 s) —
    /// upstream `stop()`'s one `task` owns both. The running one only: the
    /// queue keeps its items and pauses when the stopped one ends.
    pub fn cancel(&self) {
        #[cfg(test)]
        self.cancels
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let _ = self.commands.send(Command::Cancel);
        let mut pipeline = self.pipeline();
        if pipeline.waiting_build.take().is_some() {
            pipeline.activity = Activity::Idle;
        }
    }

    /// The app is going: stop every agent and build, then settle what their
    /// turns hold, before the process ends under them.
    pub fn quit<'a>(bridges: impl IntoIterator<Item = &'a Bridge>) {
        let bridges: Vec<_> = bridges.into_iter().collect();
        for bridge in &bridges {
            bridge.pipeline().quitting = true;
            bridge.cancel();
        }
        let signalled = engine::processes::terminate_all();
        engine::processes::finish_off(&signalled, QUIT_GRACE);
        for bridge in bridges {
            // nothing can be shown any more: a failed put-back keeps the
            // copy, and the next open says so
            match end_turn(&bridge.root, &bridge.pipeline, Ending::Stopped) {
                Ended::PutBack => note(&bridge.root, fl!("stopped-unchanged"), None),
                Ended::NotPutBack(text) => note(&bridge.root, text, None),
                Ended::AsItIs => {}
                // a copy left over from earlier: only if nothing was done since
                Ended::NoTurn => {
                    let settling = settling(&bridge.pipeline);
                    let _settling = settling.lock().unwrap_or_else(|e| e.into_inner());
                    settle_cut_off_turn(&bridge.root);
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn cancels_for_test(&self) -> usize {
        self.cancels.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Answer the running turn's permission question; `None` declines to
    /// choose. An answer with no question open is dropped.
    pub fn answer_permission(&self, request_id: String, option_id: Option<String>) {
        let _ = self.commands.send(Command::AnswerPermission {
            request_id,
            option_id,
        });
    }

    /// Un-pause the queue and send all of it now (upstream
    /// `sendQueuedNow`).
    pub fn resume_queue(&self) {
        let _ = self.commands.send(Command::ResumeQueue);
    }

    /// Whether the python environment is verified (upstream
    /// `PythonEnvironment.shared.isReady`).
    pub fn python_ready(&self) -> bool {
        self.pipeline().python_ready()
    }

    /// The manifest changed on disk, whoever wrote it
    /// (ProjectOutput.swift:48-51): re-read the parameter rows.
    pub fn reload_parameters(&self) {
        self.pipeline().parameters = refresh_parameters(&self.root);
    }

    /// The parameter panel's rows, manifest order (upstream `parameters`).
    pub fn parameters(&self) -> Vec<ModelParameter> {
        self.pipeline().parameters.clone()
    }

    /// The last build's error line (upstream `buildError`).
    pub fn build_error(&self) -> Option<String> {
        self.pipeline().build_error.clone()
    }

    /// The expected outputs not on disk (upstream `missingOutputs`).
    pub fn missing_outputs(&self) -> Vec<String> {
        self.pipeline().missing_outputs.clone()
    }

    /// The version the part on screen is from, when model.py no longer
    /// builds to it; `None` while something is running.
    pub fn not_built(&self) -> Option<i64> {
        let pipeline = self.pipeline();
        (pipeline.unbuilt && !pipeline.busy())
            .then(|| current_version(&self.root, &pipeline.versions))
            .flatten()
    }

    /// [`Bridge::not_built`] after looking at model.py again, which may have
    /// been edited elsewhere.
    pub fn check_not_built(&self) -> Option<i64> {
        if !self.pipeline().busy() {
            let versions = self.pipeline().versions.clone();
            let stale = unbuilt(&self.root, &versions);
            self.pipeline().unbuilt = stale;
        }
        self.not_built()
    }

    /// Before the slicer gets "the version before it": output/ may hold a
    /// half-written build, left by another release of this app.
    pub fn restore_last_good_outputs(&self) {
        let versions = self.pipeline().versions.clone();
        if self.not_built().is_some() {
            last_good_outputs(&self.root, &versions);
        }
    }

    /// Ask the agent to fix a script that does not build: with the error it
    /// gave, when this run of the app saw this script fail.
    pub fn ask_agent_to_fix_current(&self) -> Result<(), BuildRefusal> {
        let script = std::fs::read(folder::model_script(&self.root)).ok();
        let error = self
            .pipeline()
            .failure
            .as_ref()
            .filter(|(failed, output)| Some(failed) == script.as_ref() && !output.is_empty())
            .map(|(_, output)| output.clone());
        match error {
            Some(error) => self.ask_agent_to_fix(&error),
            None => self.enqueue(fl!("model-py-does-not-build"), Vec::new()),
        }
    }

    /// The recorded version history (upstream `history.versions`).
    pub fn versions(&self) -> Vec<ProjectVersion> {
        self.pipeline().versions.clone()
    }

    /// The compare picker's selection (`None` = "Nessuna").
    pub fn compare_version(&self) -> Option<i64> {
        self.pipeline().compare_version
    }

    /// The compared version's parameter values (owned — the pipeline lives
    /// behind a mutex, so a reference cannot outlive the read).
    pub fn comparison_parameters(&self) -> BTreeMap<String, f64> {
        self.pipeline().comparison_parameters.clone()
    }

    /// The status line (upstream `activity`).
    pub fn activity(&self) -> Activity {
        self.pipeline().activity.clone()
    }

    /// The app's python-state mirror (upstream's `PythonEnvironment.shared`
    /// singleton: one environment, every Project observes it). The setup
    /// sheet's reducer owns the state — the startup check's and installs'
    /// outcomes reach every open bridge through the app, keeping all
    /// readiness guards in agreement.
    ///
    /// The port's addition: reaching Ready also starts the warm builder in
    /// the background (its imports take seconds, so the first build pays
    /// them only if it races the startup), and leaving Ready drops it — a
    /// reinstall swaps the interpreter underneath a live server.
    /// Whether the modeling tools are known to be unusable.
    pub fn python_missing(&self) -> bool {
        matches!(
            self.pipeline().python_state,
            EnvState::Missing | EnvState::Failed(_)
        )
    }

    pub fn set_python_state(&mut self, state: EnvState) {
        let mut pipeline = self.pipeline();
        pipeline.python_state = state;
        let waiting = if pipeline.python_state == EnvState::Checking {
            None
        } else {
            pipeline.waiting_build.take()
        };
        let refused = pipeline.activity == Activity::Failed(python_refusal_text());
        if waiting.is_some() || (refused && pipeline.python_ready()) {
            pipeline.activity = Activity::Idle;
        }
        if pipeline.python_ready() {
            if pipeline.warm.is_none() && !pipeline.warm_starting && warm_builder_enabled() {
                pipeline.warm_starting = true;
                let interpreter = self.interpreter.path();
                let pipeline = Arc::clone(&self.pipeline);
                tokio::spawn(async move {
                    let started =
                        WarmBuilder::start(&interpreter, &engine::python::warm::work_dir()).await;
                    let mut guard = pipeline.lock().unwrap_or_else(|e| e.into_inner());
                    guard.warm_starting = false;
                    if let Ok(warm) = started {
                        guard.warm = Some(warm);
                    }
                });
            }
        } else {
            pipeline.warm = None;
        }
        drop(pipeline);
        // a refusal asks for the setup sheet itself
        if let Some(version_prompt) = waiting {
            let _ = self.start_build(version_prompt);
        }
    }

    /// Test seam for the startup check / sheet completion: mark the
    /// environment verified so guards pass without a real venv (production
    /// goes through [`Bridge::set_python_state`] with the sheet's state).
    pub fn mark_python_ready_for_test(&self) {
        self.pipeline().python_state = EnvState::Ready {
            build123d_version: String::new(),
        };
    }

    /// Test seam: whether a refused command requested the setup sheet.
    pub fn sheet_requested_for_test(&self) -> bool {
        self.pipeline().sheet_requested
    }

    /// Drop the draft a refused send parked here — the input bar re-staged
    /// the text (upstream's `chat.draft` IS the input bar's; the window
    /// owns the one live copy, so the parked one must not linger where a
    /// later refusal could resurrect stale text).
    pub fn clear_parked_draft(&mut self) {
        self.pipeline().draft = None;
    }

    /// Test seam: the draft a refused send kept (upstream `chat.draft`).
    pub fn draft_text_for_test(&self) -> Option<String> {
        self.pipeline().draft.clone()
    }
}

/// What builds run: the interpreter handed in, else the one of the
/// environment that counts at that moment (the one path ambient; every other
/// path in the bridge is injected).
#[derive(Clone, Default)]
struct Interpreter(Option<PathBuf>);

impl Interpreter {
    fn path(&self) -> PathBuf {
        match &self.0 {
            Some(path) => path.clone(),
            None => interpreter_path(&venv_dir()),
        }
    }
}

/// Whether the warm builder may start. Off under the scripted-agent seam
/// (whose fake interpreters could not start a server); driven-UI smoke
/// runs keep it ON so they exercise the production wiring.
fn warm_builder_enabled() -> bool {
    std::env::var_os(TEST_CLAUDE_ENV).is_none()
}

/// What the turn was asked, for its version's entry.
fn last_prompt(transcript: &ChatState) -> String {
    transcript
        .messages
        .iter()
        .rev()
        .find(|row| row.role == Role::User)
        .map(|row| row.text.clone())
        .unwrap_or_default()
}

/// The status line for a refusal because python is not ready: the real
/// reason when programs cannot start on the host, else the setup prompt.
fn python_refusal_text() -> String {
    engine::host::unavailable_reason().unwrap_or_else(|| fl!("python-setup-required"))
}

/// How a drained turn ended, for the driver's queue decision.
#[derive(Debug, Clone, Copy, PartialEq)]
enum TurnEnd {
    /// A [`EngineEvent::TurnFinished`] arrived; `succeeded` is upstream's
    /// `failure == nil` (false for every failure AND cancellation).
    Finished { succeeded: bool },
    /// The event channel closed with no terminal event.
    Closed,
    /// The bridge handle was dropped mid-turn; the driver exits.
    Shutdown,
}

/// How a drained build ended — the runner's terminal classification, or the
/// channel/engine-task deaths a turn's [`TurnEnd`] mirrors.
enum BuildEnd {
    /// A [`BuildEvent::Finished`] arrived with the outcome.
    Finished(BuildOutcome),
    /// The event channel closed with no terminal event.
    Closed,
    /// The bridge handle was dropped mid-build; the driver exits.
    Shutdown,
}

/// The driver's phase: idle, draining a turn, draining a build, or in the
/// 1.0 s gap between a successful turn and the next queued send. The gap is
/// a deadline, not a spawned sleep, so re-entering the phase (a cancel
/// arriving mid-gap) restarts the wait where it left off.
enum Phase {
    Idle,
    Running {
        handle: TurnHandle,
        transcript: ChatState,
    },
    Building {
        handle: BuildHandle,
        version_prompt: Option<String>,
    },
    Delay {
        auto_at: tokio::time::Instant,
    },
}

/// What a command asks of the phase loop ([`Drive::command`]).
enum Next {
    /// Keep the current phase.
    Stay,
    /// Start this send as a turn now.
    Start(QueuedSend),
    /// Start the whole queue as one turn now, if the queue is not paused.
    SendQueued,
    /// Drain this build now.
    Build {
        handle: BuildHandle,
        version_prompt: Option<String>,
    },
}

/// The driver's end: the bridge handle is gone, so any running turn or build
/// was already cancelled; the engine's process registry is reaped (upstream's
/// quit path reaps orphans).
fn shutdown() {
    engine::processes::reap_orphans();
}

/// The driver: everything the message stream's far side owns — the session,
/// the queue, the pause flag, the build drains, and the transcript that
/// persists. One `run` call is the bridge's lifetime.
struct Drive {
    root: PathBuf,
    queue: VecDeque<QueuedSend>,
    paused: bool,
    cmds: CmdReceiver<Command>,
    out: UnboundedSender<Message>,
    pipeline: Arc<Mutex<Pipeline>>,
    /// What builds a finished turn's model.py.
    interpreter: Interpreter,
    /// model.py as the running turn found it.
    script_before: Option<Vec<u8>>,
    /// The bridge handle is gone: nobody sees how this ends.
    closing_down: bool,
    /// chat.json could not be read when the turn began: nothing of this turn
    /// is written over it.
    chat_unsaved: bool,
    /// The build a finished turn left to run, with its version's prompt.
    follow_up: Option<(BuildHandle, String)>,
    /// Where the running (or last) turn's permission answers go.
    answerer: Option<PermissionAnswerer>,
    /// Every message the driver sent, with the activity the pipeline held
    /// at that instant (`None` when the pipeline was locked mid-send):
    /// ordering tests read state at send time, not when a consumer wakes.
    #[cfg(test)]
    sent: Mutex<Vec<(Message, Option<Activity>)>>,
}

impl Drive {
    fn new(
        root: PathBuf,
        cmds: CmdReceiver<Command>,
        out: UnboundedSender<Message>,
        pipeline: Arc<Mutex<Pipeline>>,
    ) -> Self {
        Self {
            root,
            queue: VecDeque::new(),
            paused: false,
            cmds,
            out,
            pipeline,
            interpreter: Interpreter::default(),
            follow_up: None,
            script_before: None,
            closing_down: false,
            chat_unsaved: false,
            answerer: None,
            #[cfg(test)]
            sent: Mutex::new(Vec::new()),
        }
    }

    fn pipeline(&self) -> MutexGuard<'_, Pipeline> {
        self.pipeline.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Forward one message to the app layer. A dropped receiver is the app
    /// going away: the send never blocks and its failure is ignored.
    fn emit(&self, message: Message) {
        #[cfg(test)]
        self.sent.lock().unwrap_or_else(|e| e.into_inner()).push((
            message.clone(),
            self.pipeline.try_lock().ok().map(|p| p.activity.clone()),
        ));
        let _ = self.out.unbounded_send(message);
    }

    async fn run(mut self, mut session: Session) {
        let mut phase = Phase::Idle;
        loop {
            phase = match phase {
                Phase::Idle => match self.cmds.recv().await {
                    Some(cmd) => {
                        let next = self.command(cmd, None);
                        self.settle(next, &mut session, Phase::Idle)
                    }
                    None => return shutdown(),
                },
                Phase::Running {
                    mut handle,
                    transcript,
                } => {
                    // split the receiver from the interrupt switch once: the
                    // drain loop selects on the receiver while calling
                    // `cancel`, two borrows of one handle the borrow checker
                    // cannot express through `&TurnHandle`. The dummy
                    // receiver left in the handle is never polled.
                    let mut events = std::mem::replace(&mut handle.events, mpsc::channel(1).1);
                    let end = self
                        .drain_turn(&mut events, || handle.cancel(), transcript)
                        .await;
                    match end {
                        TurnEnd::Finished { succeeded } => match self.follow_up.take() {
                            // the queue waits for the build's own end
                            Some((handle, prompt)) => Phase::Building {
                                handle,
                                version_prompt: Some(prompt),
                            },
                            None => self.continue_queue(succeeded),
                        },
                        TurnEnd::Closed => self.continue_queue(false),
                        TurnEnd::Shutdown => return shutdown(),
                    }
                }
                Phase::Building {
                    mut handle,
                    version_prompt,
                } => {
                    // the same receiver/interrupt split a turn's drain needs
                    let mut events = std::mem::replace(&mut handle.events, mpsc::channel(1).1);
                    let end = self.drain_build(&mut events, || handle.cancel()).await;
                    match end {
                        BuildEnd::Shutdown => {
                            self.closing_down = true;
                            let _ = self.end_turn(Ending::Stopped);
                            return shutdown();
                        }
                        _ => self.finish_build(end, version_prompt),
                    }
                }
                // a direct send or a build arriving in the gap eats the
                // pending delay: its own end re-arms the queue's next step
                Phase::Delay { auto_at } => tokio::select! {
                    _ = tokio::time::sleep_until(auto_at) => self.send_queued(&mut session),
                    cmd = self.cmds.recv() => match cmd {
                        Some(cmd) => {
                            let next = self.command(cmd, None);
                            self.settle(next, &mut session, Phase::Delay { auto_at })
                        }
                        None => return shutdown(),
                    },
                },
            };
        }
    }

    /// One command, applied by the same rule in every phase. `running` is
    /// the interrupt switch of the turn or build being drained, `None` while
    /// nothing runs. It decides the three phase-dependent answers: a send
    /// starts now with the queue or joins it, a build starts now or is refused
    /// late (the handle's busy guard raced the running start), and a resume
    /// starts the queue now or at the running one's end. The queue edits
    /// themselves are phase-blind: upstream `removeQueued` drops the entry
    /// and an emptied queue loses its pause (Project.swift:278-283).
    fn command(&mut self, cmd: Command, running: Option<&dyn Fn()>) -> Next {
        match cmd {
            Command::Enqueue {
                prompt,
                attachments,
            } => {
                let send = QueuedSend::new(prompt, attachments);
                if running.is_none() {
                    return match self.take_queue(Some(send)) {
                        Some(send) => Next::Start(send),
                        None => Next::Stay,
                    };
                }
                self.queue.push_back(send);
                self.notify_queue();
                Next::Stay
            }
            // with nothing running, upstream's stop is a no-op
            Command::Cancel => {
                if let Some(cancel) = running {
                    cancel();
                }
                Next::Stay
            }
            Command::AnswerPermission {
                request_id,
                option_id,
            } => {
                if let Some(answerer) = &self.answerer {
                    answerer.answer(&request_id, option_id);
                }
                Next::Stay
            }
            Command::StartBuild {
                handle,
                version_prompt,
            } => {
                if running.is_some() {
                    handle.cancel();
                    return Next::Stay;
                }
                Next::Build {
                    handle,
                    version_prompt,
                }
            }
            Command::ResumeQueue => {
                self.paused = false;
                self.notify_queue();
                if running.is_some() {
                    Next::Stay
                } else {
                    Next::SendQueued
                }
            }
            Command::RemoveQueued(id) => {
                self.queue.retain(|send| send.id != id);
                if self.queue.is_empty() {
                    self.paused = false;
                }
                self.notify_queue();
                Next::Stay
            }
        }
    }

    /// The phase an idle-side command leads to; `stay` is the phase it was
    /// applied in.
    fn settle(&mut self, next: Next, session: &mut Session, stay: Phase) -> Phase {
        match next {
            Next::Stay => stay,
            Next::Start(send) => self.start_turn(session, send),
            Next::SendQueued => self.send_queued(session),
            Next::Build {
                handle,
                version_prompt,
            } => Phase::Building {
                handle,
                version_prompt,
            },
        }
    }

    /// One command absorbed inside a drain loop: `cancel` is the running
    /// turn's or build's interrupt switch, split from the event receiver the
    /// loop owns. Nothing starts while something runs, so every command
    /// leaves the phase as it is.
    fn absorb(&mut self, cmd: Command, cancel: &impl Fn()) {
        let next = self.command(cmd, Some(cancel));
        debug_assert!(matches!(next, Next::Stay), "a running phase starts nothing");
    }

    /// Start a turn (upstream `send`, Project.swift:192-208): copy the
    /// attachments into `references/` FIRST — before the user row is
    /// appended, exactly upstream's order — then hand the request to the
    /// engine's lifecycle dance, append the row carrying the COPY names,
    /// save, and announce. Every turn-start path lands here (a direct send,
    /// the 1 s auto-run, a resume), so a QUEUED send's copies are made here,
    /// at its own start, never at enqueue (Project.swift:177-190). The bridge
    /// is the single writer of `references/`: the engine's session consumes
    /// the names and writes nothing. The turn's ENGINE is the one the engine
    /// decided for it ([`TurnHandle::engine`]); it rides the transcript and
    /// the announcement, so the turn's rows and activity name the engine
    /// that actually runs them, whatever the settings say by the time they
    /// land. The transcript reloads from disk — the last turn's save is this
    /// turn's base, exactly the crash-recovery shape `load_chat`'s
    /// `unwrap_or_default` gives a fresh project.
    fn start_turn(&mut self, session: &mut Session, send: QueuedSend) -> Phase {
        let sources: Vec<PathBuf> = send.attachments.iter().map(PathBuf::from).collect();
        let references = attachments::copy_attachments(&sources, &self.root);
        let images: Vec<PathBuf> = references.iter().map(|name| self.root.join(name)).collect();
        let request = TurnRequest {
            prompt: send.prompt.clone(),
            references: references.clone(),
            images,
        };
        // busy from here: the copy below can take a while
        let kind = session.turn_settings().agent_kind();
        self.pipeline().begin_turn(kind);
        if !self.hold_copy() {
            return Phase::Idle;
        }
        let handle = session.send(&self.root, &request);
        self.answerer = Some(handle.answerer());
        let engine = handle.engine();
        self.pipeline().begin_turn(engine);
        let stored = chat_to_write(&self.root);
        self.chat_unsaved = stored.is_none();
        let mut transcript = ChatState::new(stored.unwrap_or_default());
        transcript.engine = engine;
        transcript.append(ChatMessage {
            id: Uuid::new_v4(),
            role: Role::User,
            text: send.prompt.clone(),
            date: OffsetDateTime::now_utc(),
            tool: None,
            detail: None,
            action: None,
            // the references/ copies upstream's row stores (Project.swift:201)
            attachments: references.clone(),
        });
        self.save_transcript(&transcript);
        self.emit(Message::TurnStarted {
            prompt: send.prompt,
            attachments: references,
            engine,
        });
        Phase::Running { handle, transcript }
    }

    /// Make the turn's copy; `false` when the app is going and nothing new
    /// may start.
    fn hold_copy(&mut self) -> bool {
        let settling = settling(&self.pipeline);
        let _settling = settling.lock().unwrap_or_else(|e| e.into_inner());
        if self.pipeline().quitting {
            return false;
        }
        // a copy left by an earlier turn is settled by its own rules first
        settle_cut_off_turn(&self.root);
        self.script_before = std::fs::read(folder::model_script(&self.root)).ok();
        let held = turn_backup::begin(&self.root).is_ok();
        let mut pipeline = self.pipeline();
        if pipeline.quitting {
            drop(pipeline);
            let _ = turn_backup::discard(&self.root);
            return false;
        }
        pipeline.turn = Some(TurnHold {
            held,
            script_before: self.script_before.clone(),
        });
        true
    }

    fn save_transcript(&self, transcript: &ChatState) {
        if !self.chat_unsaved {
            let _ = store::save_chat(&self.root, &transcript.messages);
        }
    }

    /// [`end_turn`] for the running turn; `None` when there is none. A stop
    /// that could not put the part back is said in the chat, and so is one
    /// nobody is there to see.
    fn end_turn(&mut self, ending: Ending) -> Option<Result<(), String>> {
        let unseen = self.closing_down || self.pipeline().quitting;
        match end_turn(&self.root, &self.pipeline, ending) {
            Ended::NoTurn => None,
            Ended::AsItIs => Some(Ok(())),
            Ended::PutBack => {
                if unseen {
                    note(&self.root, fl!("stopped-unchanged"), None);
                }
                Some(Ok(()))
            }
            Ended::NotPutBack(text) => {
                note(&self.root, text.clone(), None);
                Some(Err(text))
            }
        }
    }

    /// An agent that fails may have been signalled together with the app, at
    /// logout: give the quit a moment to arrive and put the part back.
    async fn wait_for_a_quit(&self) {
        let before = self
            .pipeline()
            .turn
            .as_ref()
            .map(|turn| turn.script_before.clone());
        if before.is_some_and(|b| std::fs::read(folder::model_script(&self.root)).ok() != b) {
            tokio::time::sleep(LOGOUT_GRACE).await;
        }
    }

    /// Empty the queue into one send, with `last` after the queued ones.
    /// The emptied queue loses its pause.
    fn take_queue(&mut self, last: Option<QueuedSend>) -> Option<QueuedSend> {
        if self.queue.is_empty() {
            return last;
        }
        let whole = QueuedSend::merged(self.queue.drain(..).chain(last));
        self.paused = false;
        self.notify_queue();
        whole
    }

    /// Start everything queued as one turn. Only ever called from idle
    /// states.
    fn send_queued(&mut self, session: &mut Session) -> Phase {
        if self.paused {
            return Phase::Idle;
        }
        match self.take_queue(None) {
            Some(send) => self.start_turn(session, send),
            None => Phase::Idle,
        }
    }

    /// Upstream `continueQueue(succeeded:)` (Project.swift:290-300): an empty
    /// queue needs nothing, a failure pauses, a success schedules the queue
    /// after the delay.
    fn continue_queue(&mut self, succeeded: bool) -> Phase {
        if self.queue.is_empty() {
            return Phase::Idle;
        }
        if !succeeded {
            self.paused = true;
            self.notify_queue();
            return Phase::Idle;
        }
        Phase::Delay {
            auto_at: tokio::time::Instant::now() + QUEUE_DELAY,
        }
    }

    /// Announce the queue's observable state (upstream exposes
    /// `queue`/`isQueuePaused` directly; the driver's copy is unreachable
    /// from the app, so changes travel as messages).
    fn notify_queue(&self) {
        self.emit(Message::QueueChanged {
            queue: self.queue.iter().map(QueuedItem::from).collect(),
            paused: self.paused,
        });
    }

    /// Drain one turn's events: forward each as a [`Message::Event`] while
    /// folding it into the transcript, saving at the terminal. Commands are
    /// absorbed between every translation and selected against while idle —
    /// the cancel law. The event receiver is passed split from the handle
    /// (whose `cancel` the loop must reach while the receiver is borrowed);
    /// the dummy receiver left in the handle is never polled.
    async fn drain_turn(
        &mut self,
        events: &mut mpsc::Receiver<EngineEvent>,
        cancel: impl Fn(),
        mut transcript: ChatState,
    ) -> TurnEnd {
        loop {
            // between every pair of translations: absorb whatever arrived
            while let Ok(cmd) = self.cmds.try_recv() {
                self.absorb(cmd, &cancel);
            }
            let event = match events.try_recv() {
                Ok(event) => event,
                Err(TryRecvError::Empty) => tokio::select! {
                    event = events.recv() => match event {
                        Some(event) => event,
                        None => {
                            self.wait_for_a_quit().await;
                            self.close_open_turn(&mut transcript, Ending::Broke);
                            return TurnEnd::Closed;
                        }
                    },
                    cmd = self.cmds.recv() => match cmd {
                        Some(cmd) => {
                            self.absorb(cmd, &cancel);
                            continue;
                        }
                        None => {
                            cancel();
                            // the agent may write until it is gone
                            let _ = tokio::time::timeout(STOP_GRACE, async {
                                while events.recv().await.is_some() {}
                            })
                            .await;
                            self.closing_down = true;
                            self.close_open_turn(&mut transcript, Ending::Stopped);
                            return TurnEnd::Shutdown;
                        }
                    },
                },
                Err(TryRecvError::Disconnected) => {
                    self.wait_for_a_quit().await;
                    self.close_open_turn(&mut transcript, Ending::Broke);
                    return TurnEnd::Closed;
                }
            };
            // a dropped receiver is the app going away: keep translating so
            // the engine's channel keeps draining, but never block on it
            transcript.apply(&event);
            let _ = turn_backup::note_written(&self.root);
            if let EngineEvent::ToolStarted { title, .. } = &event {
                let title = crate::engine_text::tool_title(title);
                self.pipeline().activity =
                    activity::next(Signal::ToolOpened(&title), false, transcript.engine);
            }
            if let EngineEvent::TurnFinished(outcome) = &event {
                let succeeded = matches!(outcome, TurnOutcome::Success { .. });
                // the terminal saves BEFORE it forwards: a consumer that saw
                // the TurnFinished message can read chat.json and the turn's
                // activity, outputs and parameters immediately (upstream's
                // agentDidFinish saves before the UI hears)
                self.save_transcript(&transcript);
                let record_prompt = if succeeded && self.build_after_turn(&transcript) {
                    None
                } else if succeeded {
                    let _ = self.end_turn(Ending::Done);
                    self.settle_turn_outputs(&transcript, outcome)
                } else {
                    let ending = if matches!(outcome, TurnOutcome::Cancelled) {
                        Ending::Stopped
                    } else {
                        Ending::Broke
                    };
                    if ending == Ending::Broke {
                        self.wait_for_a_quit().await;
                    }
                    let ended = self.end_turn(ending);
                    self.refresh_unbuilt();
                    self.show_last_good_part();
                    self.pipeline().parameters = refresh_parameters(&self.root);
                    self.pipeline().activity = match ended {
                        None | Some(Ok(())) => {
                            activity::next(Signal::TurnFinished(outcome), false, transcript.engine)
                        }
                        Some(Err(text)) => Activity::Failed(text),
                    };
                    None
                };
                self.emit(Message::Event(event));
                if succeeded {
                    self.turn_success_tail(record_prompt);
                }
                return TurnEnd::Finished { succeeded };
            }
            self.emit(Message::Event(event));
        }
    }

    /// The channel-close turn end: running tools fail
    /// open, the partial transcript saves, the app layer hears
    /// [`Message::Closed`].
    fn close_open_turn(&mut self, transcript: &mut ChatState, ending: Ending) {
        transcript.fail_running_tools();
        self.save_transcript(transcript);
        let _ = self.end_turn(ending);
        self.pipeline().activity = activity::next(Signal::Closed, false, transcript.engine);
        self.emit(Message::Closed);
    }

    /// Drain one build's events, forwarding each as
    /// [`Message::BuildEventBridge`] — the same absorb-between-translations
    /// law [`Self::drain_turn`] keeps for turns (a cancel lands between
    /// output lines, never after the terminal).
    async fn drain_build(
        &mut self,
        events: &mut mpsc::Receiver<BuildEvent>,
        cancel: impl Fn(),
    ) -> BuildEnd {
        loop {
            while let Ok(cmd) = self.cmds.try_recv() {
                self.absorb(cmd, &cancel);
            }
            let event = match events.try_recv() {
                Ok(event) => event,
                Err(TryRecvError::Empty) => tokio::select! {
                    event = events.recv() => match event {
                        Some(event) => event,
                        None => return BuildEnd::Closed,
                    },
                    cmd = self.cmds.recv() => match cmd {
                        Some(cmd) => {
                            self.absorb(cmd, &cancel);
                            continue;
                        }
                        None => {
                            cancel();
                            return BuildEnd::Shutdown;
                        }
                    },
                },
                Err(TryRecvError::Disconnected) => return BuildEnd::Closed,
            };
            self.emit(Message::BuildEventBridge(event.clone()));
            if let BuildEvent::Finished(outcome) = event {
                return BuildEnd::Finished(outcome);
            }
        }
    }

    /// A build's terminal bookkeeping (upstream `buildDidFinish`,
    /// Project.swift:393-415): every disk write lands BEFORE the
    /// [`Message::BuildFinished`] announcement, so a consumer that saw it can
    /// assert disk state. An interrupted build leaves the outputs, the
    /// history, and the queue untouched — upstream's interrupt branch calls
    /// no `continueQueue`.
    fn finish_build(&mut self, end: BuildEnd, version_prompt: Option<String>) -> Phase {
        // the runner task died before classifying: not a success by any
        // measure, with no output text to show
        let closed = matches!(end, BuildEnd::Closed);
        let outcome = match end {
            BuildEnd::Finished(outcome) => outcome,
            BuildEnd::Closed => BuildOutcome::Failed {
                last_line: None,
                output: String::new(),
            },
            BuildEnd::Shutdown => unreachable!("the run loop handles shutdown"),
        };
        let succeeded = matches!(outcome, BuildOutcome::Success);
        // the build after a turn is the turn's last step
        let ended = self.end_turn(match (&outcome, closed) {
            (BuildOutcome::Interrupted, _) => Ending::Stopped,
            (_, true) => Ending::Broke,
            _ => Ending::Done,
        });
        {
            let mut pipeline = self.pipeline();
            match &outcome {
                BuildOutcome::Interrupted => {
                    pipeline.parameters = refresh_parameters(&self.root);
                    pipeline.activity = Activity::Failed(match ended {
                        Some(Ok(())) => fl!("stopped-unchanged"),
                        Some(Err(text)) => text,
                        None => fl!("compilazione-interrotta"),
                    });
                }
                BuildOutcome::Success => {
                    pipeline.parameters = refresh_parameters(&self.root);
                    pipeline.missing_outputs = missing_files(&folder::output_dir(&self.root));
                    pipeline.activity = Activity::Succeeded(fl!("modello-generato"));
                }
                BuildOutcome::Failed { last_line, output } => {
                    pipeline.failure = std::fs::read(folder::model_script(&self.root))
                        .ok()
                        .map(|script| (script, output.clone()));
                    pipeline.build_error = Some(
                        last_line
                            .clone()
                            .unwrap_or_else(|| fl!("errore-nello-script")),
                    );
                    pipeline.activity = Activity::Failed(fl!("errore-nello-script"));
                    let stored = chat_to_write(&self.root);
                    let unsaved = stored.is_none();
                    let mut chat = stored.unwrap_or_default();
                    chat.push(ChatMessage {
                        id: Uuid::new_v4(),
                        role: Role::System,
                        text: fl!("la-compilazione-di-model-py-non-riuscita"),
                        date: OffsetDateTime::now_utc(),
                        tool: None,
                        detail: Some(output.clone()),
                        action: Some(Action::AskClaudeToFix),
                        attachments: Vec::new(),
                    });
                    if !unsaved {
                        let _ = store::save_chat(&self.root, &chat);
                    }
                }
            }
        }
        if succeeded {
            // the build path records on model.py changes alone — no outputs
            // gate (upstream :397-401 against :269-271)
            let prompt = version_prompt
                .clone()
                .unwrap_or_else(|| fl!("compilazione-manuale-di-model-py"));
            self.record_version(&prompt);
        }
        self.refresh_unbuilt();
        if !succeeded {
            self.show_last_good_part();
        }
        self.emit(Message::BuildFinished {
            outcome,
            version_prompt,
        });
        self.continue_queue(succeeded)
    }

    /// A successful turn's observed state (upstream `agentDidFinish`,
    /// Project.swift:262-276): parameters and missing outputs re-read and
    /// the finished activity set. Returns the prompt to record a version
    /// under, present only when ALL expected outputs exist.
    fn settle_turn_outputs(
        &mut self,
        transcript: &ChatState,
        outcome: &TurnOutcome,
    ) -> Option<String> {
        let mut pipeline = self.pipeline();
        pipeline.parameters = refresh_parameters(&self.root);
        pipeline.missing_outputs = missing_files(&folder::output_dir(&self.root));
        let complete = pipeline.missing_outputs.is_empty();
        pipeline.activity =
            activity::next(Signal::TurnFinished(outcome), complete, transcript.engine);
        complete.then(|| last_prompt(transcript))
    }

    /// A turn that changed model.py is done once the script has run: start
    /// it, before anything reports success. False when there is nothing to
    /// build or nothing to build it with.
    fn build_after_turn(&mut self, transcript: &ChatState) -> bool {
        let (ready, warm) = {
            let pipeline = self.pipeline();
            (pipeline.python_ready(), pipeline.warm.clone())
        };
        let script = std::fs::read(folder::model_script(&self.root)).ok();
        if !ready || script.is_none() || script == self.script_before {
            return false;
        }
        match spawn_model(warm, &self.interpreter.path(), &self.root) {
            Ok(handle) => {
                self.follow_up = Some((handle, last_prompt(transcript)));
                let mut pipeline = self.pipeline();
                pipeline.parameters = refresh_parameters(&self.root);
                pipeline.activity = Activity::Working(fl!("compilazione-di-model-py"));
                true
            }
            Err(_) => false,
        }
    }

    fn refresh_unbuilt(&mut self) {
        let versions = self.pipeline().versions.clone();
        let stale = unbuilt(&self.root, &versions);
        self.pipeline().unbuilt = stale;
    }

    /// A script that does not build may have left some of its files in
    /// output/: put the last version's back, so that the part shown and the
    /// one the slicer gets are that version's.
    fn show_last_good_part(&mut self) {
        let (unbuilt, versions) = {
            let pipeline = self.pipeline();
            (pipeline.unbuilt, pipeline.versions.clone())
        };
        if unbuilt && last_good_outputs(&self.root, &versions) {
            self.pipeline().parameters = refresh_parameters(&self.root);
        }
    }

    /// The successful turn's tail, after TurnFinished is forwarded: record
    /// the version, then announce — the announcement lands after every
    /// write the tail made (upstream's unconditional metadata `save()` has
    /// no dirty field to persist here — `current_version` moves only
    /// inside [`Self::record_version`], which loads and saves the metadata
    /// fresh).
    fn turn_success_tail(&mut self, record_prompt: Option<String>) {
        if let Some(prompt) = record_prompt {
            self.record_version(&prompt);
        }
        self.refresh_unbuilt();
        self.emit(Message::TurnSuccessBookkeeping);
    }

    /// Snapshot the project as the next version (upstream `recordVersion`,
    /// Project.swift:327-340): `has_changes` is the one guard, the summary
    /// row ("Version N", detail the number) lands before the snapshot, and
    /// a snapshot failure leaves the row in and surfaces as `build_error`.
    /// Metadata is loaded fresh at each record — the engine's session writes
    /// `session_id` into the same file mid-turn, and a copy held from launch
    /// would clobber it.
    fn record_version(&mut self, prompt: &str) {
        let metadata = self.load_metadata();
        if !versions::has_changes(
            &self.root,
            &self.pipeline().versions,
            metadata.current_version,
        ) {
            return;
        }
        let number = versions::next_number(&self.pipeline().versions);
        let stored = chat_to_write(&self.root);
        let unsaved = stored.is_none();
        let mut chat = stored.unwrap_or_default();
        chat.push(ChatMessage {
            id: Uuid::new_v4(),
            role: Role::Summary,
            text: fl!("versione-lld", version = number),
            date: OffsetDateTime::now_utc(),
            tool: None,
            detail: Some(number.to_string()),
            action: None,
            attachments: Vec::new(),
        });
        if !unsaved {
            let _ = store::save_chat(&self.root, &chat);
        }
        // the snapshot copies the whole output/ tree — run it on a local
        // copy of the history so the shared cell's guard is not held across
        // the file copies (the driver is this method's only caller, and the
        // engine never touches the in-memory list, so nothing races the
        // write-back)
        let mut versions = self.pipeline().versions.clone();
        let recorded = versions::record(
            &self.root,
            &mut versions,
            prompt,
            metadata.session_id.as_deref(),
            OffsetDateTime::now_utc(),
        );
        self.pipeline().versions = versions;
        match recorded {
            Ok(version) => {
                let _ = store::update_metadata(&self.root, |metadata| {
                    metadata.current_version = Some(version.number);
                });
            }
            Err(err) => {
                self.pipeline().build_error = Some(err.to_string());
            }
        }
    }

    /// The project's metadata as it is on disk now
    /// ([`store::load_metadata_or_new`]).
    fn load_metadata(&self) -> ProjectMetadata {
        store::load_metadata_or_new(&self.root)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cosmic::iced::futures::StreamExt;
    use engine::agent::tool_summary::live_title;
    use engine::project::store::{ToolActivity, ToolState, load_chat};
    use std::path::Path;

    /// The queue caption counts every attachment, a PDF included
    /// (upstream's "N immagini" over all attachments).
    #[test]
    fn queue_label_counts_every_attachment() {
        let send = QueuedSend::new(
            String::new(),
            vec!["a.png".into(), "b.jpg".into(), "spec.pdf".into()],
        );
        let item = QueuedItem::from(&send);
        let row = crate::chat_view::QueueItem {
            id: item.id,
            text: item.text,
            images: item.images,
        };
        assert_eq!(
            crate::chat_view::queue_attachment_label(&row),
            Some(fl!("lld-immagini", count = 3))
        );
        let text_only = QueuedItem::from(&QueuedSend::new("just text".into(), Vec::new()));
        let row = crate::chat_view::QueueItem {
            id: text_only.id,
            text: text_only.text,
            images: text_only.images,
        };
        assert_eq!(crate::chat_view::queue_attachment_label(&row), None);
    }

    /// The fakes read their env at spawn time and parallel tests share one
    /// process: every setter/clearer of a CAD_FAKE_*/CAD_TEST_CLAUDE var
    /// holds this lock for the whole test (house pattern — app/tests/
    /// build_pipeline.rs, engine/tests/session_lifecycle.rs).
    static ENV_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
        std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

    fn fake_agent() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../fixtures/fake-agent/fake_claude.py")
    }

    /// The crash-recovery shape a mid-turn app crash leaves behind
    /// (/tmp/crash-repro-jar): metadata holding the
    /// dead turn's session id and version pointer, a chat whose LAST row is
    /// the dead turn's user message, a recorded version, and stale turn
    /// logs — no busy flag anywhere, which is what the test asserts against.
    fn crashed_project() -> PathBuf {
        let root = std::env::temp_dir().join(format!("cad-crash-{}", Uuid::new_v4()));
        store::create_project(
            root.parent().unwrap(),
            root.file_name().unwrap().to_str().unwrap(),
        )
        .unwrap();
        std::fs::write(root.join("model.py"), "wall = 2\n").unwrap();
        std::fs::create_dir_all(root.join("output")).unwrap();
        let mut history = Vec::new();
        engine::project::versions::record(
            &root,
            &mut history,
            "a 20 mm cylinder jar",
            Some("97bfe962-15dd-46a0-93ca-e38aeaaf3515"),
            OffsetDateTime::now_utc(),
        )
        .unwrap();
        let mut metadata = store::load_metadata(&root).unwrap();
        metadata.session_id = Some("97bfe962-15dd-46a0-93ca-e38aeaaf3515".into());
        metadata.current_version = Some(1);
        store::save_metadata(&root, &metadata).unwrap();
        // the dead in-flight turn: ...assistant, summary, then the user row
        // that never got an answer
        let rows = [
            ChatMessage {
                id: Uuid::new_v4(),
                role: Role::Assistant,
                text: "I made a 20 mm x 100 mm container.".into(),
                date: OffsetDateTime::now_utc(),
                tool: None,
                detail: None,
                action: None,
                attachments: Vec::new(),
            },
            ChatMessage {
                id: Uuid::new_v4(),
                role: Role::Summary,
                text: "Version 1".into(),
                date: OffsetDateTime::now_utc(),
                tool: None,
                detail: None,
                action: None,
                attachments: Vec::new(),
            },
            ChatMessage {
                id: Uuid::new_v4(),
                role: Role::User,
                text: "Animate how this mechanism moves, with a physics simulation.".into(),
                date: OffsetDateTime::now_utc(),
                tool: None,
                detail: None,
                action: None,
                attachments: Vec::new(),
            },
        ];
        store::save_chat(&root, &rows).unwrap();
        root
    }

    /// Drains bridge messages until `pred`, never a fixed sleep
    /// (app/tests/build_pipeline.rs's helper, same shape). The deadline only
    /// ends a test whose message never comes: a turn starts processes, which
    /// takes seconds on a loaded machine.
    async fn run_until(
        messages: &mut UnboundedReceiver<Message>,
        mut pred: impl FnMut(&Message) -> bool,
    ) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            match tokio::time::timeout_at(deadline, messages.next()).await {
                Ok(Some(message)) if pred(&message) => return,
                Ok(Some(_)) => continue,
                Ok(None) => panic!("message stream ended before predicate"),
                Err(_) => panic!("timed out waiting for predicate"),
            }
        }
    }

    /// A cold start over the crashed store must not believe a turn is in
    /// flight: the first send starts a turn (spawns the agent, appends its
    /// user row), resumes the stored session, and a second send after the
    /// first lands starts another — nothing queues or wedges.
    #[tokio::test(flavor = "multi_thread")]
    async fn cold_start_over_crashed_store_starts_turns() {
        let _guard = ENV_LOCK.lock().await;
        let root = crashed_project();
        let argv_out = root.join("argv-out");
        // SAFETY: agent-fake env holds this suite's ENV_LOCK.
        unsafe {
            std::env::set_var("CAD_TEST_CLAUDE", fake_agent());
            std::env::set_var(
                "CAD_FAKE_SCENARIO",
                fake_agent().parent().unwrap().join("scenarios/pong.jsonl"),
            );
            std::env::set_var("CAD_FAKE_ARGV_OUT", &argv_out);
            std::env::set_var("CAD_STUDIO_RUNNING_PROCESSES", root.join("registry"));
        }

        let (bridge, mut messages) = Bridge::launch(Settings::default(), root.clone());
        assert!(
            !bridge.activity().is_working(),
            "a cold start opens idle over the crashed store"
        );
        bridge.mark_python_ready_for_test();
        bridge
            .enqueue("Animate how this mechanism moves.".into(), Vec::new())
            .expect("the first send after a cold start is not refused");
        run_until(&mut messages, |m| matches!(m, Message::TurnStarted { .. })).await;
        run_until(&mut messages, |m| {
            matches!(
                m,
                Message::Event(EngineEvent::TurnFinished(TurnOutcome::Success { .. }))
            )
        })
        .await;

        let argv_lines = std::fs::read_to_string(&argv_out).unwrap();
        let spawns: Vec<&str> = argv_lines.lines().collect();
        assert_eq!(spawns.len(), 1, "exactly one agent process: {argv_lines}");
        assert!(
            spawns[0].contains("97bfe962-15dd-46a0-93ca-e38aeaaf3515")
                && spawns[0].contains("--resume")
                && spawns[0].contains("--fork-session"),
            "the cold start resumes the stored session: {}",
            spawns[0]
        );
        let chat = load_chat(&root).unwrap();
        // 3 crashed-store rows + the new user row + the fake's thinking and
        // assistant rows
        assert_eq!(chat.len(), 6, "the new send's user row appended");
        assert_eq!(chat[3].role, Role::User);
        assert_eq!(
            chat[3].text, "Animate how this mechanism moves.",
            "the send's user row is the one the UI handed over"
        );
        assert_eq!(chat.last().unwrap().role, Role::Assistant);

        // the second send must land too — the queue never wedged
        bridge
            .enqueue("Now make it printable.".into(), Vec::new())
            .expect("the second send after a cold start is not refused");
        run_until(&mut messages, |m| matches!(m, Message::TurnStarted { .. })).await;
        run_until(&mut messages, |m| {
            matches!(
                m,
                Message::Event(EngineEvent::TurnFinished(TurnOutcome::Success { .. }))
            )
        })
        .await;
        assert_eq!(
            std::fs::read_to_string(&argv_out).unwrap().lines().count(),
            2,
            "the second turn spawned its own agent process"
        );

        unsafe {
            std::env::remove_var("CAD_TEST_CLAUDE");
            std::env::remove_var("CAD_FAKE_SCENARIO");
            std::env::remove_var("CAD_FAKE_ARGV_OUT");
            std::env::remove_var("CAD_STUDIO_RUNNING_PROCESSES");
        }
    }

    /// A python-readiness refusal names itself in the status line — the
    /// one surface a refused send otherwise lacks (no row opens, no
    /// process spawns, the draft stays in the bar) — and still parks the
    /// draft and requests the setup sheet.
    #[tokio::test(flavor = "multi_thread")]
    async fn python_refusal_names_itself_in_the_activity() {
        let _lang = crate::localize::pin_en();
        let root = std::env::temp_dir().join(format!("cad-refuse-{}", Uuid::new_v4()));
        store::create_project(
            root.parent().unwrap(),
            root.file_name().unwrap().to_str().unwrap(),
        )
        .unwrap();
        // python_state opens Unknown: the app-level check has not landed
        let (bridge, mut messages) = Bridge::launch(Settings::default(), root.clone());
        assert_eq!(
            bridge.enqueue("make a bracket".into(), Vec::new()),
            Err(BuildRefusal::PythonNotReady)
        );
        assert_eq!(
            bridge.activity(),
            Activity::Failed(fl!("python-setup-required")),
            "the refusal leaves its reason in the status line"
        );
        assert!(bridge.sheet_requested_for_test());
        assert_eq!(
            bridge.draft_text_for_test().as_deref(),
            Some("make a bracket"),
            "the refused text stays parked for the input bar"
        );
        let mut sheet_requested = false;
        while let Ok(message) = messages.try_recv() {
            if matches!(message, Message::PythonSheetRequested) {
                sheet_requested = true;
            }
        }
        assert!(sheet_requested, "the setup sheet request still travels");
    }

    /// The CAD contract resource is present: an empty template means agent
    /// turns run without the contract the engine substitutes into
    /// `--append-system-prompt`.
    #[tokio::test]
    async fn a_build_waits_for_the_setup_check() {
        let _lang = crate::localize::pin_en();
        let root = std::env::temp_dir().join(format!("cad-wait-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let (mut bridge, _messages) = Bridge::launch(Settings::default(), root.clone());
        bridge.set_python_state(EnvState::Checking);
        assert_eq!(bridge.start_build(None), Ok(()));
        assert_eq!(bridge.activity(), Activity::Working(fl!("checking-python")));
        assert!(!bridge.sheet_requested_for_test());
        // the answer arrives and the build goes ahead: here it finds no script
        bridge.set_python_state(EnvState::Ready {
            build123d_version: "0.13.0".into(),
        });
        assert_eq!(
            bridge.activity(),
            Activity::Failed(fl!("nessun-model-py-da-compilare"))
        );

        // and when the answer is no, the refusal comes then
        bridge.set_python_state(EnvState::Checking);
        assert_eq!(bridge.start_build(None), Ok(()));
        bridge.set_python_state(EnvState::Missing);
        assert_eq!(
            bridge.activity(),
            Activity::Failed(fl!("python-setup-required"))
        );
        assert!(bridge.sheet_requested_for_test());

        // which goes away once the setup is there
        bridge.set_python_state(EnvState::Ready {
            build123d_version: "0.13.0".into(),
        });
        assert_eq!(bridge.activity(), Activity::Idle);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn session_carries_system_template() {
        assert!(
            !SYSTEM_TEMPLATE.trim().is_empty(),
            "the template must not be empty"
        );
    }

    /// A project opens with no missing-output warning even when its
    /// output folder is empty (an empty project's header shows no issue
    /// count, shots/upstream/build-error.png): only a finished turn or a
    /// successful build fills the list.
    #[test]
    fn a_fresh_project_lists_no_missing_outputs() {
        let root = std::env::temp_dir().join(format!("cad-missing-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(folder::output_dir(&root)).unwrap();
        assert!(!missing_files(&folder::output_dir(&root)).is_empty());
        assert!(Pipeline::load(&root).missing_outputs.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The activity the pipeline held when the driver sent its
    /// TurnFinished message.
    fn activity_at_turn_finished(drive: &Drive) -> Activity {
        drive
            .sent
            .lock()
            .unwrap()
            .iter()
            .find(|(m, _)| matches!(m, Message::Event(EngineEvent::TurnFinished(_))))
            .expect("TurnFinished was sent")
            .1
            .clone()
            .expect("the pipeline was free at the send")
    }

    /// Drain one turn whose only event is `outcome`'s TurnFinished.
    async fn drain_terminal(root: &Path, outcome: TurnOutcome) -> (Drive, TurnEnd) {
        let (mut drive, _cmd_tx, _messages) = harness(root);
        drive.pipeline().activity = Activity::Working(fl!(
            "sta-lavorando",
            agent = AgentKind::Claude.display_name()
        ));
        let (ev_tx, mut ev_rx) = mpsc::channel::<EngineEvent>(1);
        ev_tx
            .send(EngineEvent::TurnFinished(outcome))
            .await
            .unwrap();
        drop(ev_tx);
        let end = drive
            .drain_turn(&mut ev_rx, || {}, ChatState::new(Vec::new()))
            .await;
        (drive, end)
    }

    /// A successful turn's activity is settled at the instant TurnFinished
    /// is sent: a consumer reading the bridge the moment it hears the
    /// terminal sees the finished state, never the turn's Working line,
    /// and the later TurnSuccessBookkeeping does not change it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_successful_turn_settles_its_activity_before_turn_finished() {
        let _lang = crate::localize::pin_en();
        let root = std::env::temp_dir().join(format!("cad-settle-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let (drive, end) = drain_terminal(
            &root,
            TurnOutcome::Success {
                session_id: None,
                text: String::new(),
            },
        )
        .await;
        assert_eq!(end, TurnEnd::Finished { succeeded: true });
        let at_send = activity_at_turn_finished(&drive);
        assert_eq!(
            at_send,
            Activity::Succeeded(fl!("risposta-completata")),
            "the terminal's activity is the finished one"
        );
        assert_eq!(
            at_send,
            drive.pipeline().activity,
            "the tail changes nothing more"
        );
    }

    /// A failed turn's activity is set at the instant TurnFinished is sent.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_turn_sets_its_activity_before_turn_finished() {
        let _lang = crate::localize::pin_en();
        let root = std::env::temp_dir().join(format!("cad-settle-fail-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let (drive, end) = drain_terminal(
            &root,
            TurnOutcome::Failed {
                error: String::new(),
                auth: true,
                exit_code: Some(1),
            },
        )
        .await;
        assert_eq!(end, TurnEnd::Finished { succeeded: false });
        assert_eq!(
            activity_at_turn_finished(&drive),
            Activity::Failed(fl!(
                "accesso-a-richiesto",
                agent = AgentKind::Claude.display_name()
            )),
        );
    }

    /// A codex turn announces its engine on TurnStarted and names itself in
    /// the working and failure activities, never a fixed "Claude". The
    /// scripted-agent seam suspends the settings re-read, so the launch
    /// snapshot's engine is the turn's engine here.
    #[tokio::test(flavor = "multi_thread")]
    async fn codex_turn_announces_its_engine_and_names_its_activities() {
        // LOCK ORDER: pin_en BEFORE ENV_LOCK, uniformly with every other
        // dual-lock test: one test taking them in the other order deadlocks
        // the suite (ABBA), and every pin_en waiter hangs behind it
        let _lang = crate::localize::pin_en();
        let _guard = ENV_LOCK.lock().await;
        let root = std::env::temp_dir().join(format!("cad-codex-name-{}", Uuid::new_v4()));
        store::create_project(
            root.parent().unwrap(),
            root.file_name().unwrap().to_str().unwrap(),
        )
        .unwrap();
        unsafe {
            std::env::set_var("CAD_TEST_CLAUDE", fake_agent());
            std::env::set_var(
                "CAD_FAKE_SCENARIO",
                fake_agent()
                    .parent()
                    .unwrap()
                    .join("scenarios/auth-error.jsonl"),
            );
            std::env::set_var(
                "CAD_FAKE_STDERR",
                fake_agent()
                    .parent()
                    .unwrap()
                    .join("scenarios/auth-error.stderr"),
            );
            std::env::set_var("CAD_FAKE_ARGV_OUT", root.join("argv-out"));
            std::env::set_var("CAD_STUDIO_RUNNING_PROCESSES", root.join("registry"));
        }

        let mut settings = Settings::default();
        settings.agent_engine = "codex".into();
        let (bridge, mut messages) = Bridge::launch(settings, root.clone());
        bridge.mark_python_ready_for_test();
        assert_eq!(
            bridge.activity(),
            Activity::Idle,
            "the activity starts idle, not pre-named"
        );
        bridge
            .enqueue("make a bracket".into(), Vec::new())
            .expect("the send is not refused");
        run_until(&mut messages, |m| {
            matches!(
                m,
                Message::TurnStarted {
                    engine: AgentKind::Codex,
                    ..
                }
            )
        })
        .await;
        assert_eq!(
            bridge.activity(),
            Activity::Working(fl!("sta-lavorando", agent = "Codex")),
            "the working activity names the turn's engine"
        );
        run_until(&mut messages, |m| {
            matches!(
                m,
                Message::Event(EngineEvent::TurnFinished(TurnOutcome::Failed { .. }))
            )
        })
        .await;
        assert_eq!(
            bridge.activity(),
            Activity::Failed(fl!("accesso-a-richiesto", agent = "Codex")),
            "the auth failure names the turn's engine"
        );

        unsafe {
            std::env::remove_var("CAD_TEST_CLAUDE");
            std::env::remove_var("CAD_FAKE_SCENARIO");
            std::env::remove_var("CAD_FAKE_STDERR");
            std::env::remove_var("CAD_FAKE_ARGV_OUT");
            std::env::remove_var("CAD_STUDIO_RUNNING_PROCESSES");
        }
    }

    fn tool_row(id: &str) -> ChatMessage {
        ChatMessage {
            id: Uuid::new_v4(),
            role: Role::Tool,
            text: crate::engine_text::tool_title(&live_title("Write", "")),
            date: OffsetDateTime::now_utc(),
            tool: Some(ToolActivity {
                tool_use_id: id.into(),
                name: "Write".into(),
                input: String::new(),
                output: None,
                preview: None,
                state: ToolState::Running,
            }),
            detail: None,
            action: None,
            attachments: Vec::new(),
        }
    }

    /// A driver over synthetic channels, its command sender, and its
    /// message stream.
    fn harness(root: &Path) -> (Drive, CmdSender<Command>, UnboundedReceiver<Message>) {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (msg_tx, msg_rx) = unbounded();
        (
            Drive::new(
                root.to_path_buf(),
                cmd_rx,
                msg_tx,
                Arc::new(Mutex::new(Pipeline::load(root))),
            ),
            cmd_tx,
            msg_rx,
        )
    }

    /// The event channel closing without a TurnFinished (the engine task
    /// dying) ends the turn cleanly: the open tool row fails open and
    /// persists, the app layer hears `Closed`, and the queue treats it as a
    /// failure.
    #[tokio::test(flavor = "multi_thread")]
    async fn channel_close_without_turn_finished() {
        let root = std::env::temp_dir().join(format!("cad-bridge-close-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let (mut drive, _cmd_tx, mut messages) = harness(&root);
        let (ev_tx, mut ev_rx) = mpsc::channel::<EngineEvent>(8);
        ev_tx
            .send(EngineEvent::ToolStarted {
                id: "t1".into(),
                name: "Write".into(),
                title: live_title("Write", ""),
            })
            .await
            .unwrap();
        drop(ev_tx);

        let transcript = ChatState::new(vec![tool_row("t1")]);
        engine::project::turn_backup::begin(&root).unwrap();
        drive.pipeline().turn = Some(TurnHold {
            held: true,
            script_before: None,
        });
        let end = drive.drain_turn(&mut ev_rx, || {}, transcript).await;
        assert_eq!(end, TurnEnd::Closed);
        assert!(
            !root.join(".cadstudio/turn").exists(),
            "a turn that is over holds no copy"
        );
        drive.queue.push_back(QueuedSend {
            id: Uuid::new_v4(),
            prompt: "next".into(),
            attachments: Vec::new(),
        });
        drive.continue_queue(false);
        assert!(
            drive.paused,
            "a channel close pauses the queue like any failure"
        );

        let saved = load_chat(&root).unwrap();
        let tool = saved[0].tool.as_ref().unwrap();
        assert_eq!(
            tool.state,
            ToolState::Failed,
            "the open tool row failed open"
        );
        assert_eq!(tool.preview, None);
        assert_eq!(
            messages.next().await,
            Some(Message::Event(EngineEvent::ToolStarted {
                id: "t1".into(),
                name: "Write".into(),
                title: live_title("Write", ""),
            })),
            "events already in flight still forward before the close"
        );
        assert_eq!(messages.next().await, Some(Message::Closed));
    }

    /// A cancel command is absorbed between event translations — no engine,
    /// no spawn: the interrupt switch fires while events keep flowing.
    #[tokio::test(flavor = "multi_thread")]
    async fn cancel_command_lands_between_translations() {
        let root = std::env::temp_dir().join(format!("cad-bridge-cancel-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let (mut drive, cmd_tx, mut messages) = harness(&root);
        let (ev_tx, mut ev_rx) = mpsc::channel::<EngineEvent>(1);
        let fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = std::sync::Arc::clone(&fired);
        let cancel = move || flag.store(true, std::sync::atomic::Ordering::SeqCst);

        // one event, then the channel goes quiet: the cancel must land in
        // the idle wait, not only between ready events
        ev_tx.send(EngineEvent::ThinkingStarted).await.unwrap();
        let transcript = ChatState::new(Vec::new());
        let (end, ()) = tokio::join!(drive.drain_turn(&mut ev_rx, cancel, transcript), async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            cmd_tx.send(Command::Cancel).unwrap();
            cmd_tx
                .send(Command::Enqueue {
                    prompt: "queued".into(),
                    attachments: Vec::new(),
                })
                .unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
            let _ = ev_tx
                .send(EngineEvent::TurnFinished(TurnOutcome::Cancelled))
                .await;
        });
        assert!(
            fired.load(std::sync::atomic::Ordering::SeqCst),
            "cancel fired mid-drain"
        );
        assert_eq!(end, TurnEnd::Finished { succeeded: false });
        assert_eq!(drive.queue.len(), 1, "the enqueue landed while draining");
        assert_eq!(
            messages.next().await,
            Some(Message::Event(EngineEvent::ThinkingStarted))
        );
    }

    /// Queued sends go out as one: their texts in order as separate
    /// paragraphs, no blank paragraph for an attachments-only send, and
    /// every attachment.
    #[test]
    fn queued_sends_merge_into_one_in_order() {
        let send = |text: &str, files: &[&str]| {
            QueuedSend::new(text.into(), files.iter().map(|f| f.to_string()).collect())
        };
        let merged = QueuedSend::merged([
            send("make it taller", &["a.png"]),
            send("", &["b.png"]),
            send("round the corners", &[]),
        ])
        .unwrap();
        assert_eq!(merged.prompt, "make it taller\n\nround the corners");
        assert_eq!(merged.attachments, ["a.png", "b.png"]);
        assert_eq!(QueuedSend::merged([]), None);
    }

    /// Stopping a build holds the queue, as stopping a turn does.
    #[tokio::test]
    async fn a_stopped_build_pauses_the_queue() {
        let root = std::env::temp_dir().join(format!("cad-bridge-stopb-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let (mut drive, _cmd_tx, _messages) = harness(&root);
        drive
            .queue
            .push_back(QueuedSend::new("later".into(), Vec::new()));
        let phase = drive.finish_build(BuildEnd::Finished(BuildOutcome::Interrupted), None);
        assert!(matches!(phase, Phase::Idle));
        assert!(drive.paused);
        assert_eq!(drive.queue.len(), 1);
    }

    /// `remove_queued` drops the addressed entry mid-drain and un-pauses an
    /// emptied queue (upstream `removeQueued`, Project.swift:278-283); the
    /// queue's observable contents travel with the change.
    #[tokio::test(flavor = "multi_thread")]
    async fn remove_queued_drops_entry_and_unpauses_when_empty() {
        let root = std::env::temp_dir().join(format!("cad-bridge-remove-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let (mut drive, cmd_tx, mut messages) = harness(&root);
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        drive.queue.push_back(QueuedSend {
            id: first,
            prompt: "first".into(),
            attachments: vec!["shot.png".into(), "notes.txt".into()],
        });
        drive.queue.push_back(QueuedSend {
            id: second,
            prompt: "second".into(),
            attachments: Vec::new(),
        });
        drive.paused = true;
        drive.notify_queue();

        drive.absorb(Command::RemoveQueued(first), &|| {});
        assert_eq!(drive.queue.len(), 1, "the addressed entry is gone");
        assert_eq!(drive.queue.front().unwrap().id, second);
        assert!(
            drive.paused,
            "a queue that still holds items keeps its pause"
        );

        drive.absorb(Command::RemoveQueued(second), &|| {});
        assert!(drive.queue.is_empty());
        assert!(!drive.paused, "emptying the queue clears the pause");

        let mut seen = Vec::new();
        while let Ok(m) = messages.try_recv() {
            if let Message::QueueChanged { queue, paused } = m {
                seen.push((queue, paused));
            }
        }
        assert_eq!(
            seen.last().map(|(queue, paused)| (queue.len(), *paused)),
            Some((0, false)),
            "the final announcement carries the emptied, un-paused queue"
        );
        // the item view carries the image count the queue list renders
        let before_removal = seen.first().and_then(|(queue, _)| queue.first().cloned());
        assert_eq!(
            before_removal.map(|item| (item.text, item.images)),
            Some(("first".to_string(), 2)),
            "queued items expose preview text and the attachment count, non-images included"
        );
        drop(cmd_tx);
    }

    /// A failed turn leaves the driver idle over a paused, non-empty queue.
    /// Removing one queued send there drops exactly that send and keeps the
    /// pause, as it does while a turn runs: the idle driver applies queue
    /// commands by the same rule as every other phase.
    #[tokio::test(flavor = "multi_thread")]
    async fn remove_queued_after_a_failed_turn_removes_and_keeps_the_pause() {
        let root = std::env::temp_dir().join(format!("cad-bridge-idle-rm-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let (mut drive, cmd_tx, mut messages) = harness(&root);
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        for (id, prompt) in [(first, "first"), (second, "second")] {
            drive.queue.push_back(QueuedSend {
                id,
                prompt: prompt.into(),
                attachments: Vec::new(),
            });
        }
        assert!(
            matches!(drive.continue_queue(false), Phase::Idle),
            "a failed turn ends idle"
        );
        assert!(drive.paused, "a failed turn pauses the queue");

        let driver = tokio::spawn(drive.run(Session::new(Settings::default())));
        cmd_tx.send(Command::RemoveQueued(first)).unwrap();
        let mut after = None;
        run_until(&mut messages, |m| match m {
            Message::QueueChanged { queue, paused } if queue.len() != 2 || !paused => {
                after = Some((
                    queue.iter().map(|item| item.id).collect::<Vec<_>>(),
                    *paused,
                ));
                true
            }
            _ => false,
        })
        .await;
        driver.abort();
        assert_eq!(
            after,
            Some((vec![second], true)),
            "the addressed send is gone and the rest stays paused"
        );
    }

    /// The send's attachments are copied into `references/` at TURN START,
    /// before anything else happens (upstream `copyReferences` inside
    /// `send`, Project.swift:199-201): the persisted user row, the
    /// [`Message::TurnStarted`] announcement, and the child's prompt all
    /// carry the `references/<stamp>-<n>-<name>` COPY names — never the
    /// original request paths.
    #[tokio::test(flavor = "multi_thread")]
    async fn turn_rows_carry_reference_copy_names() {
        let _lang = crate::localize::pin_en();
        let root = std::env::temp_dir().join(format!("cad-bridge-refs-{}", Uuid::new_v4()));
        store::create_project(
            root.parent().unwrap(),
            root.file_name().unwrap().to_str().unwrap(),
        )
        .unwrap();
        let source = std::env::temp_dir().join(format!("cad-src-{}.png", Uuid::new_v4()));
        std::fs::write(&source, b"png").unwrap();
        let leaf = source.file_name().unwrap().to_string_lossy().into_owned();
        let argv_out = root.join("argv-out");

        let guard = ENV_LOCK.lock().await;
        // SAFETY: agent-fake env holds this suite's ENV_LOCK.
        unsafe {
            std::env::set_var("CAD_TEST_CLAUDE", fake_agent());
            std::env::set_var(
                "CAD_FAKE_SCENARIO",
                fake_agent().parent().unwrap().join("scenarios/pong.jsonl"),
            );
            std::env::set_var("CAD_FAKE_ARGV_OUT", &argv_out);
            std::env::set_var("CAD_STUDIO_RUNNING_PROCESSES", root.join("registry"));
        }
        let (bridge, mut messages) = Bridge::launch(Settings::default(), root.clone());
        bridge.mark_python_ready_for_test();
        bridge
            .enqueue(
                "model this".into(),
                vec![source.to_string_lossy().into_owned()],
            )
            .expect("the send starts");

        // the announcement carries copy names, not request paths
        let mut announced = Vec::new();
        run_until(&mut messages, |m| {
            if let Message::TurnStarted { attachments, .. } = m {
                announced = attachments.clone();
                true
            } else {
                false
            }
        })
        .await;
        assert_eq!(announced.len(), 1, "{announced:?}");
        assert!(
            announced[0].starts_with("references/")
                && announced[0].ends_with(&format!("-1-{leaf}")),
            "the copy name is upstream's <stamp>-1-<name>: {}",
            announced[0]
        );
        // the copy is on disk BEFORE the row is even read by the app
        assert!(root.join(&announced[0]).is_file(), "{}", announced[0]);

        run_until(&mut messages, |m| {
            matches!(
                m,
                Message::Event(EngineEvent::TurnFinished(TurnOutcome::Success { .. }))
            )
        })
        .await;
        drop(guard);
        unsafe {
            std::env::remove_var("CAD_TEST_CLAUDE");
            std::env::remove_var("CAD_FAKE_SCENARIO");
            std::env::remove_var("CAD_FAKE_ARGV_OUT");
            std::env::remove_var("CAD_STUDIO_RUNNING_PROCESSES");
        }

        // the persisted row carries the same names
        let chat = load_chat(&root).unwrap();
        let row = chat
            .iter()
            .find(|row| row.role == Role::User)
            .expect("the send's user row");
        assert_eq!(row.attachments, announced, "row and announcement agree");
        // and the prompt the child received names the same copy
        let argv = std::fs::read_to_string(&argv_out).unwrap();
        let prompt = argv.lines().next().unwrap();
        assert!(prompt.contains(&announced[0]), "prompt: {prompt}");
        assert!(
            !prompt.contains(source.to_string_lossy().as_ref()),
            "the original path never reaches the prompt"
        );
    }

    /// A QUEUED send copies when it STARTS, not when it is queued
    /// (upstream's queue holds pre-copy urls — Project.swift:177-190 — and
    /// `sendNextQueued` runs the same copy-on-send path as a direct send).
    #[tokio::test(flavor = "multi_thread")]
    async fn queued_send_copies_when_it_starts_not_when_queued() {
        let _lang = crate::localize::pin_en();
        let root = std::env::temp_dir().join(format!("cad-bridge-qrefs-{}", Uuid::new_v4()));
        store::create_project(
            root.parent().unwrap(),
            root.file_name().unwrap().to_str().unwrap(),
        )
        .unwrap();
        let source = std::env::temp_dir().join(format!("cad-qsrc-{}.png", Uuid::new_v4()));
        std::fs::write(&source, b"png").unwrap();
        let leaf = source.file_name().unwrap().to_string_lossy().into_owned();

        let guard = ENV_LOCK.lock().await;
        // SAFETY: agent-fake env holds this suite's ENV_LOCK.
        unsafe {
            std::env::set_var("CAD_TEST_CLAUDE", fake_agent());
            std::env::set_var(
                "CAD_FAKE_SCENARIO",
                fake_agent().parent().unwrap().join("scenarios/pong.jsonl"),
            );
            std::env::set_var("CAD_FAKE_ARGV_OUT", root.join("argv-out"));
            std::env::set_var("CAD_STUDIO_RUNNING_PROCESSES", root.join("registry"));
        }
        let (mut drive, _cmd_tx, mut messages) = harness(&root);

        // absorbed mid-drain, the enqueue only queues: nothing is copied
        drive.absorb(
            Command::Enqueue {
                prompt: "model this".into(),
                attachments: vec![source.to_string_lossy().into_owned()],
            },
            &|| {},
        );
        assert!(
            !root.join("references").exists(),
            "queueing copies nothing upstream-side"
        );

        // the turn START makes the copy and the row together
        let mut session = Session::new(Settings::default()).with_system_template(SYSTEM_TEMPLATE);
        let phase = drive.send_queued(&mut session);
        assert!(matches!(phase, Phase::Running { .. }));
        let names: Vec<String> = std::fs::read_dir(root.join("references"))
            .expect("references/ exists once the queued turn starts")
            .flatten()
            .map(|entry| entry.file_name().into_string().unwrap())
            .collect();
        assert_eq!(names.len(), 1, "{names:?}");
        assert!(names[0].ends_with(&format!("-1-{leaf}")), "{names:?}");

        // the announcement carries the copy name (start_turn announces
        // synchronously; the queue's own announcements precede it)
        let mut announced = Vec::new();
        run_until(&mut messages, |m| {
            if let Message::TurnStarted { attachments, .. } = m {
                announced = attachments.clone();
                true
            } else {
                false
            }
        })
        .await;
        assert_eq!(
            announced,
            vec![format!("references/{}", names[0])],
            "the queued turn's row carries the copy made at its start"
        );
        let chat = load_chat(&root).unwrap();
        assert_eq!(
            chat[0].role,
            Role::User,
            "the queued turn's user row persisted"
        );
        assert_eq!(
            chat[0].attachments,
            vec![format!("references/{}", names[0])]
        );
        drop(guard);
        unsafe {
            std::env::remove_var("CAD_TEST_CLAUDE");
            std::env::remove_var("CAD_FAKE_SCENARIO");
            std::env::remove_var("CAD_FAKE_ARGV_OUT");
            std::env::remove_var("CAD_STUDIO_RUNNING_PROCESSES");
        }
    }

    /// A successful turn's tail records a version whose snapshot carries the
    /// session id the ENGINE wrote mid-turn, and the record's metadata save
    /// keeps it: project.json is loaded fresh at each record, never held
    /// from launch. The engine's write lands AFTER the driver exists (a
    /// held-from-launch copy would have captured `session_id: None` and the
    /// tail's save would revert it — that is the regression pinned here).
    #[tokio::test(flavor = "multi_thread")]
    async fn turn_tail_record_keeps_engine_session_id() {
        let _lang = crate::localize::pin_en();
        let root = std::env::temp_dir().join(format!("cad-bridge-rec-{}", Uuid::new_v4()));
        std::fs::create_dir_all(root.join("output")).unwrap();
        // every expected output on disk, so the tail records
        for name in engine::project::outputs::expected_outputs() {
            std::fs::write(root.join("output").join(name), b"x").unwrap();
        }
        let (mut drive, _cmd_tx, mut messages) = harness(&root);
        // the "engine's" mid-turn write: a session id in project.json,
        // BETWEEN the driver's construction and the tail's save
        let mut metadata = ProjectMetadata::new("test");
        metadata.session_id = Some("engine-session".into());
        store::save_metadata(&root, &metadata).unwrap();

        let (ev_tx, mut ev_rx) = mpsc::channel::<EngineEvent>(4);
        ev_tx
            .send(EngineEvent::TurnFinished(TurnOutcome::Success {
                session_id: Some("engine-session".into()),
                text: String::new(),
            }))
            .await
            .unwrap();
        drop(ev_tx);
        let transcript = ChatState::new(vec![ChatMessage {
            id: Uuid::new_v4(),
            role: Role::User,
            text: "a 20 mm cube".into(),
            date: OffsetDateTime::now_utc(),
            tool: None,
            detail: None,
            action: None,
            attachments: Vec::new(),
        }]);
        let end = drive.drain_turn(&mut ev_rx, || {}, transcript).await;
        assert_eq!(end, TurnEnd::Finished { succeeded: true });

        let saved = store::load_metadata(&root).unwrap();
        assert_eq!(saved.session_id.as_deref(), Some("engine-session"));
        assert_eq!(saved.current_version, Some(1));
        let version = &drive.pipeline().versions[0];
        assert_eq!(
            version.session_id.as_deref(),
            Some("engine-session"),
            "the snapshot carries the engine's session id"
        );
        assert_eq!(version.prompt, "a 20 mm cube");
        let chat = load_chat(&root).unwrap();
        assert_eq!(chat.last().unwrap().role, Role::Summary);
        assert_eq!(chat.last().unwrap().text, "Version 1");
        assert_eq!(
            messages.next().await,
            Some(Message::Event(EngineEvent::TurnFinished(
                TurnOutcome::Success {
                    session_id: Some("engine-session".into()),
                    text: String::new(),
                }
            )))
        );
        assert_eq!(messages.next().await, Some(Message::TurnSuccessBookkeeping));
    }
}
