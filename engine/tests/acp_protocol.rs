//! The pure half of the ACP client: line framing, update translation,
//! permission questions and command parsing. No process is spawned.

use engine::agent::acp::command::{self};
use engine::agent::acp::translate::UpdateTranslator;
use engine::agent::session::{EngineEvent, PermissionChoice};
use engine::settings::Settings;
use serde_json::json;

fn chunk(text: &str) -> serde_json::Value {
    json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}})
}

// ─── framing ────────────────────────────────────────────────────────────────

// ─── updates ────────────────────────────────────────────────────────────────

#[test]
fn message_chunks_accumulate_and_confirm_when_the_turn_finishes() {
    let mut t = UpdateTranslator::default();
    assert_eq!(
        t.update(&chunk("Hel")),
        vec![EngineEvent::TextStreaming { text: "Hel".into() }]
    );
    assert_eq!(
        t.update(&chunk("lo")),
        vec![EngineEvent::TextStreaming {
            text: "Hello".into()
        }]
    );
    assert_eq!(
        t.finish(),
        vec![EngineEvent::TextConfirmed {
            text: "Hello".into()
        }]
    );
    assert_eq!(t.last_text(), "Hello");
    assert!(t.finish().is_empty(), "nothing left to confirm");
}

#[test]
fn a_tool_update_finishes_the_row_with_its_text_or_marks_it_failed() {
    let mut t = UpdateTranslator::default();
    t.update(&json!({"sessionUpdate": "tool_call", "toolCallId": "t1", "kind": "read"}));
    assert!(
        t.update(
            &json!({"sessionUpdate": "tool_call_update", "toolCallId": "t1",
                         "status": "in_progress"})
        )
        .is_empty(),
        "progress needs no event"
    );
    let done = t.update(&json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed",
        "content": [{"type": "content", "content": {"type": "text", "text": "a"}},
                    {"type": "diff", "path": "/p/m.py", "newText": "x"},
                    {"type": "content", "content": {"type": "text", "text": "b"}}]}));
    assert_eq!(
        done,
        vec![EngineEvent::ToolFinished {
            id: "t1".into(),
            output: "a\nChanged /p/m.py\nb".into(),
            is_error: false
        }]
    );
    let failed = t.update(&json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "failed",
        "rawOutput": "exit 1"}));
    assert_eq!(
        failed,
        vec![EngineEvent::ToolFinished {
            id: "t1".into(),
            output: "exit 1".into(),
            is_error: true
        }]
    );
}

// ─── permission questions ───────────────────────────────────────────────────

#[test]
fn a_permission_request_becomes_a_question_with_the_command_in_full() {
    let request = UpdateTranslator::default()
        .permission_request(
            "100",
            &json!({"sessionId": "s", "toolCall": {"toolCallId": "p1", "title": "Run it",
                 "rawInput": {"command": "rm -rf build"}},
                "options": [
                    {"optionId": "a", "name": "Allow once", "kind": "allow_once"},
                    {"optionId": "b", "name": "Always", "kind": "allow_always"},
                    {"optionId": "c", "name": "Reject", "kind": "reject_once"}]}),
        )
        .expect("a request with options");
    assert_eq!(request.request_id, "100");
    assert_eq!(request.title, "Run it");
    assert_eq!(request.detail, "rm -rf build");
    assert_eq!(
        request.choices,
        vec![
            PermissionChoice {
                id: "a".into(),
                label: "Allow once".into(),
                allows: true
            },
            PermissionChoice {
                id: "b".into(),
                label: "Always".into(),
                allows: true
            },
            PermissionChoice {
                id: "c".into(),
                label: "Reject".into(),
                allows: false
            },
        ]
    );
}

// ─── commands ───────────────────────────────────────────────────────────────

#[test]
fn a_command_line_splits_on_spaces_and_honors_quotes() {
    assert_eq!(
        command::split(r#"gemini --flag  "two words" 'a b' c\ d"#),
        Some(
            ["gemini", "--flag", "two words", "a b", "c d"]
                .map(String::from)
                .to_vec()
        )
    );
    assert_eq!(command::split("   "), Some(vec![]));
    assert_eq!(command::split(r#"a "b"#), None, "an open quote is an error");
    assert_eq!(command::split(r#"a """#), Some(vec!["a".into(), "".into()]));
}

fn settings_with(agent: &str, command: Option<&str>) -> Settings {
    Settings {
        acp_agent: agent.into(),
        acp_command: command.map(String::from),
        ..Settings::default()
    }
}

const ONE_OPTION: fn() -> serde_json::Value =
    || json!([{"optionId": "a", "name": "Allow once", "kind": "allow_once"}]);

#[test]
fn a_request_that_says_nothing_still_says_so_and_lists_the_files_it_names() {
    let t = UpdateTranslator::default();
    let bare = t
        .permission_request("7", &json!({"toolCall": {}, "options": ONE_OPTION()}))
        .unwrap();
    assert_eq!(bare.title, "An action the agent did not describe");
    let located = t
        .permission_request(
            "7",
            &json!({"toolCall": {"kind": "edit",
                "locations": [{"path": "/p/model.py"}, {"path": "/p/b.py"}]},
                "options": ONE_OPTION()}),
        )
        .unwrap();
    assert_eq!(located.title, "Change files");
    assert_eq!(located.detail, "/p/model.py\n/p/b.py");
}

#[test]
fn a_gemini_that_never_answers_help_ends_with_a_plain_message_and_is_killed() {
    let temp = tempfile::tempdir().unwrap();
    let program = temp.path().join("gemini");
    let started = temp.path().join("started");
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\n: > {}\nwhile :; do :; done\n",
            started.display()
        ),
    )
    .unwrap();
    let mut perms = std::fs::metadata(&program).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    std::fs::set_permissions(&program, perms).unwrap();
    let env =
        std::collections::HashMap::from([("PATH".to_string(), temp.path().display().to_string())]);
    let began = std::time::Instant::now();
    let error = command::resolve_with(
        &settings_with("gemini", None),
        &env,
        std::time::Duration::from_millis(400),
    )
    .unwrap_err();
    assert!(started.exists(), "the probe did run");
    assert!(began.elapsed() < std::time::Duration::from_secs(5));
    assert_eq!(
        error.0,
        "Gemini CLI did not answer \"gemini --help\" within 1 second."
    );
}
