//! Codex-runner integration tests: one fake-agent turn per
//! test, driven end to end through `Session::run_turn` — engine dispatch,
//! the codex argv, per-line translation onto the SAME StreamEvent pipeline
//! claude uses, metadata persistence, and the mid-conversation engine flip
//! (the engine is re-read per turn; the stored session id is
//! engine-blind). The fake codex is fixtures/fake-agent/fake_codex.py
//! (reached through the `CAD_TEST_CLAUDE` seam, never the locator, so no
//! `--version` probe runs against it); scenarios are recorded codex-JSON
//! lines.

use std::path::{Path, PathBuf};

use engine::agent::claude::TurnRequest;
use engine::agent::session::{EngineEvent, Session, TurnOutcome};
use engine::agent::tool_summary::{ToolAction, ToolTitle};
use engine::project::store::load_metadata;
use engine::settings::Settings;

mod common;
use common::*;

/// The fake reads its env at spawn time and `Session::run_turn` snapshots
/// the login environment per turn, so every [set env → run_turn → turn
/// finished] window must be exclusive across the parallel test threads.
static ENV_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

/// A temp project with the real on-disk layout: empty output/, no model.py.
fn mk_project() -> PathBuf {
    let root = std::env::temp_dir().join(format!("cad-codex-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join("output")).unwrap();
    root
}

fn codex_request() -> TurnRequest {
    TurnRequest {
        prompt: "please respond".into(),
        references: Vec::new(),
        images: Vec::new(),
    }
}

/// Point the CAD_* env at one fake invocation (fake_codex.py unless
/// overridden), then run a whole turn to its TurnFinished, returning every
/// EngineEvent in order. `settings_file` attaches the per-turn re-read seam
/// (None = the session's startup snapshot decides the engine).
#[allow(clippy::too_many_arguments)]
async fn run_turn(
    root: &Path,
    scenario: &Path,
    settings: &Settings,
    settings_file: Option<&Path>,
    argv_out: Option<&Path>,
    fake: Option<&Path>,
    request: &TurnRequest,
) -> Vec<EngineEvent> {
    let guard = ENV_LOCK.lock().await;
    // SAFETY: all setters and readers of the CAD_* variables hold ENV_LOCK.
    unsafe {
        std::env::set_var(
            "CAD_TEST_CLAUDE",
            fake.unwrap_or(&fixture_fake("fake_codex.py")),
        );
        std::env::set_var("CAD_FAKE_SCENARIO", scenario);
        std::env::set_var("CAD_STUDIO_RUNNING_PROCESSES", root.join("registry"));
        match argv_out {
            Some(path) => std::env::set_var("CAD_FAKE_ARGV_OUT", path),
            None => std::env::remove_var("CAD_FAKE_ARGV_OUT"),
        }
        std::env::remove_var("CAD_FAKE_STDERR");
    }
    let mut session = Session::new(settings.clone()).with_system_template(system_template());
    if let Some(file) = settings_file {
        session = session.with_settings_file(file.to_path_buf());
    }
    let mut handle = session.run_turn(root, request);
    let events = collect_until_finished(&mut handle).await;
    drop(guard);
    events
}

fn started_sid(event: &EngineEvent) -> Option<&str> {
    match event {
        EngineEvent::Started { session_id } => session_id.as_deref(),
        _ => None,
    }
}

fn finished<'a>(events: &'a [EngineEvent]) -> &'a TurnOutcome {
    match events.last() {
        Some(EngineEvent::TurnFinished(outcome)) => outcome,
        other => panic!("last event is TurnFinished, got {other:?}"),
    }
}

fn tool<'a>(events: &'a [EngineEvent], id: &str) -> &'a EngineEvent {
    events
        .iter()
        .find(|event| matches!(event, EngineEvent::ToolStarted { id: got, .. } if got == id))
        .unwrap_or_else(|| panic!("no ToolStarted for {id}: {events:?}"))
}

/// The argv of dump line `n` (0-based) of an argv dump file.
fn argv_of(dump: &Path, n: usize) -> Vec<String> {
    let lines: Vec<String> = std::fs::read_to_string(dump)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_string)
        .collect();
    let invocation: serde_json::Value = serde_json::from_str(
        lines
            .get(n)
            .unwrap_or_else(|| panic!("dump line {n}: {lines:?}")),
    )
    .unwrap();
    invocation["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect()
}

/// `argv` contains `flag` followed immediately by `value`.
fn has_pair(argv: &[String], flag: &str, value: &str) -> bool {
    argv.windows(2)
        .any(|pair| pair[0] == flag && pair[1] == value)
}

fn codex_settings() -> Settings {
    Settings {
        agent_engine: "codex".into(),
        ..Default::default()
    }
}

// ─── the full codex turn ─────────────────────────────────────────────────────

/// One scripted codex turn: thread started → thinking pair → Bash tool row
/// (command unwrapped) → file_change Write pair → agent message →
/// completed. Every row the claude pipeline produces has its codex twin.
#[tokio::test(flavor = "multi_thread")]
async fn codex_turn_translates_full_sequence() {
    let root = mk_project();
    let events = run_turn(
        &root,
        &fixture_fake("scenarios/codex-turn.jsonl"),
        &codex_settings(),
        None,
        None,
        None,
        &codex_request(),
    )
    .await;

    // thread.started is the Started event; the thread id persists as the
    // engine-blind session id
    assert_eq!(started_sid(&events[0]), Some("th_codex_1"), "{events:?}");
    assert_eq!(
        load_metadata(&root).unwrap().session_id.as_deref(),
        Some("th_codex_1")
    );

    // reasoning opens and closes a thinking pair
    let thinking = events
        .iter()
        .filter(|e| {
            matches!(
                e,
                EngineEvent::ThinkingStarted | EngineEvent::ThinkingFinished
            )
        })
        .count();
    assert_eq!(thinking, 2, "one start/stop pair: {events:?}");

    // the command_execution row: Bash, title from the unwrapped command
    match tool(&events, "cmd_1") {
        EngineEvent::ToolStarted { name, title, .. } => {
            assert_eq!(name, "Bash");
            assert_eq!(
                title,
                &ToolTitle::from(ToolAction::BuildModel),
                "unwrapped `python model.py`"
            );
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        events.iter().find(|e| matches!(e, EngineEvent::ToolFinished { id, .. } if id == "cmd_1")),
        Some(EngineEvent::ToolFinished { output, is_error, .. })
            if output == "built" && !is_error
    ));

    // the file_change synthesized pair: a Write row for model.py, closed
    // immediately, not failed
    match tool(&events, "fc_1-0") {
        EngineEvent::ToolStarted { name, .. } => assert_eq!(name, "Write"),
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        events
            .iter()
            .find(|e| matches!(e, EngineEvent::ToolFinished { id, .. } if id == "fc_1-0")),
        Some(EngineEvent::ToolFinished {
            is_error: false,
            ..
        })
    ));

    // the agent message confirms as assistant text and becomes the
    // outcome's text (the hasText rule)
    assert!(events.contains(&EngineEvent::TextConfirmed {
        text: "I created model.py.".into()
    }));
    assert_eq!(
        finished(&events),
        &TurnOutcome::Success {
            session_id: Some("th_codex_1".into()),
            text: "I created model.py.".into(),
        }
    );

    // the tee log carries every raw codex line (8 in the scenario)
    let logs_dir = root.join(".cadstudio/logs");
    let log: Vec<String> = std::fs::read_dir(&logs_dir)
        .expect("logs dir")
        .flatten()
        .flat_map(|entry| std::fs::read_to_string(entry.path()))
        .collect();
    assert_eq!(log.len(), 1, "one log per turn");
    assert_eq!(log[0].lines().count(), 8, "{}", log[0]);
}
