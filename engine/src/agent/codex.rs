//! The codex runner's pure half: argv construction (with TOML scalar
//! escaping) and the JSONL translator that maps codex's event lines onto
//! the claude-shaped [`StreamEvent`] pipeline the session already drains —
//! transcribed from fixtures/upstream-source/Agent/CodexRunner.swift:19-40
//! (argv + `tomlString`) and :63-171 (`CodexTranslator`). Nothing here
//! spawns a process or reads settings state the caller did not hand it.
//!
//! Translator semantics (CodexRunner.swift:63-171): one codex line may
//! yield ZERO, ONE, or several `StreamEvent`s — `file_change` synthesizes a
//! Write/Edit toolUse+toolResult pair per change, `agent_message` opens a
//! text block then confirms it. The failure paths: `turn.failed` finishes
//! the turn with `error.message` (fallback: the message stashed from an
//! earlier top-level `error` line, then "Codex failed"); a bare top-level
//! `error` line only stashes. Command text arrives wrapped
//! (`/bin/zsh -lc '…'`) and is unwrapped before it reaches the tool row.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::agent::attachments::is_image;
use crate::agent::stream_event::{
    AssistantEvent, ContentBlock, InnerEvent, ResultEvent, StreamEvent, StreamInner, SystemEvent,
    SystemKind, ToolResult, ToolResultContent,
};
use crate::settings::Settings;

/// The argv of one codex turn, in upstream order (CodexRunner.swift:19-40):
/// the exec block with `-C <directory>`, the two `-c` overrides, the
/// optional isolation/model/effort flags, `resume`, one `-i` per IMAGE
/// attachment, then the prompt. `prompt` is the ASSEMBLED turn prompt —
/// attachment list and missing-output notes included — exactly the string
/// the claude argv carries (both runners append upstream's one
/// `request.prompt`).
pub fn build_args(
    s: &Settings,
    prompt: &str,
    images: &[PathBuf],
    directory: &Path,
    system_prompt: &str,
    session_id: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "exec".to_string(),
        "--json".to_string(),
        "--skip-git-repo-check".to_string(),
        "--sandbox".to_string(),
        "workspace-write".to_string(),
        "-C".to_string(),
        directory.to_string_lossy().into_owned(),
    ];
    args.push("-c".to_string());
    args.push("approval_policy=\"never\"".to_string());
    args.push("-c".to_string());
    args.push(format!(
        "developer_instructions={}",
        toml_string(system_prompt)
    ));
    if s.isolates_claude {
        args.push("--ignore-user-config".to_string());
    }
    if let Some(model) = &s.codex_model {
        args.extend(["--model", model.as_str()].map(String::from));
    }
    if let Some(effort) = &s.claude_effort {
        args.push("-c".to_string());
        args.push(format!("model_reasoning_effort={}", toml_string(effort)));
    }
    if let Some(session_id) = session_id {
        args.extend(["resume", session_id].map(String::from));
    }
    for image in images {
        if is_image(image) {
            args.extend(["-i", &image.to_string_lossy()].map(String::from));
        }
    }
    args.push(prompt.to_string());
    args
}

/// A TOML basic string scalar: quoted, with backslash/quote/newline/carriage
/// return/tab escaped and every other C0 control (plus DEL) as `\uXXXX`
/// (CodexRunner.swift:42-60). Non-ASCII scalars pass through untouched.
fn toml_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for scalar in text.chars() {
        match scalar {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            // Rust chars are scalar values; the C0 range and DEL are the
            // ones TOML basic strings refuse verbatim
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\u{:04X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Per-turn translation state (CodexRunner.swift:63-69): the thread id, the
/// last agent message (turn.completed's result text), the stashed
/// top-level error message, the command ids that already opened a row, and
/// the stable block index per reasoning/message id.
#[derive(Debug, Default)]
pub struct CodexTranslator {
    thread_id: Option<String>,
    last_message: String,
    error_message: Option<String>,
    started: HashSet<String>,
    indexes: HashMap<String, i64>,
}

impl CodexTranslator {
    /// Translate one raw codex stdout line into zero or more stream events
    /// (CodexRunner.swift:70-95). A line that is not a JSON object with a
    /// string `type` yields nothing, like upstream's guard.
    pub fn events(&mut self, line: &str) -> Vec<StreamEvent> {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        let Value::Object(event) = &value else {
            return Vec::new();
        };
        let Some(kind) = event.get("type").and_then(Value::as_str) else {
            return Vec::new();
        };
        match kind {
            "thread.started" => {
                // no thread id → nothing (the guard)
                let Some(id) = event.get("thread_id").and_then(Value::as_str) else {
                    return Vec::new();
                };
                self.thread_id = Some(id.to_string());
                vec![StreamEvent::System(SystemEvent {
                    kind: SystemKind::Init,
                    session_id: Some(id.to_string()),
                    estimated_tokens: None,
                })]
            }
            "item.started" => self.item_started(event.get("item")),
            "item.completed" => self.item_completed(event.get("item")),
            "turn.completed" => vec![self.turn_result(false, self.last_message.clone())],
            "turn.failed" => {
                let message = value
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| self.error_message.clone())
                    .unwrap_or_else(|| "Codex failed".to_string());
                vec![self.turn_result(true, message)]
            }
            "error" => {
                self.error_message = event
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// The terminal result event both turn endings emit
    /// (CodexRunner.swift:84-88): subtype success/error, the text, and the
    /// thread id as the (engine-blind) session id.
    fn turn_result(&self, is_error: bool, text: String) -> StreamEvent {
        StreamEvent::Result(ResultEvent {
            subtype: if is_error { "error" } else { "success" }.to_string(),
            is_error,
            result: text,
            session_id: self.thread_id.clone(),
            terminal_reason: None,
            api_error_status: None,
            context_tokens: None,
        })
    }

    /// The stable block index for `id`, assigning the next sequential one on
    /// first sight (CodexRunner.swift:97-104).
    fn index_for(&mut self, id: &str) -> i64 {
        let next = self.indexes.len() as i64;
        *self.indexes.entry(id.to_string()).or_insert(next)
    }

    /// `item.started` (CodexRunner.swift:106-117): a command execution opens
    /// its Bash row (unwrapping the shell wrapper from the command text);
    /// reasoning opens a thinking block. Upstream pairs the reasoning start
    /// with a bare `.thinking` activity-only event the port's pipeline has
    /// no analog for — the thinking row itself opens here.
    fn item_started(&mut self, item: Option<&Value>) -> Vec<StreamEvent> {
        let Some(item) = item else { return Vec::new() };
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            return Vec::new();
        };
        let Some(kind) = item.get("type").and_then(Value::as_str) else {
            return Vec::new();
        };
        match kind {
            "command_execution" => {
                self.started.insert(id.to_string());
                vec![command_event(id, item)]
            }
            "reasoning" => vec![StreamEvent::Stream {
                event: StreamInner {
                    session_id: None,
                    event: InnerEvent::ContentStart {
                        index: self.index_for(id),
                        block: ContentBlock::Thinking {
                            thinking: String::new(),
                            signature: String::new(),
                        },
                    },
                },
            }],
            _ => Vec::new(),
        }
    }

    /// `item.completed` (CodexRunner.swift:119-152).
    fn item_completed(&mut self, item: Option<&Value>) -> Vec<StreamEvent> {
        let Some(item) = item else { return Vec::new() };
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            return Vec::new();
        };
        let Some(kind) = item.get("type").and_then(Value::as_str) else {
            return Vec::new();
        };
        match kind {
            "command_execution" => {
                // a row item.started never announced opens here first
                let mut events = Vec::new();
                if !self.started.contains(id) {
                    events.push(command_event(id, item));
                }
                let failed = item.get("status").and_then(Value::as_str) == Some("failed")
                    || item.get("exit_code").and_then(Value::as_f64).unwrap_or(0.0) != 0.0;
                let output = item
                    .get("aggregated_output")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                events.push(StreamEvent::UserToolResult(ToolResult {
                    tool_use_id: id.to_string(),
                    content: ToolResultContent::Text(output),
                    is_error: Some(failed),
                }));
                events
            }
            "file_change" => {
                let failed = item.get("status").and_then(Value::as_str) == Some("failed");
                let changes = item
                    .get("changes")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let mut events = Vec::new();
                for (offset, change) in changes.iter().enumerate() {
                    let tool_id = format!("{id}-{offset}");
                    let path = change
                        .get("path")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let name = if change.get("kind").and_then(Value::as_str) == Some("add") {
                        "Write"
                    } else {
                        "Edit"
                    };
                    events.push(StreamEvent::Assistant(AssistantEvent {
                        session_id: None,
                        block: ContentBlock::ToolUse {
                            id: tool_id.clone(),
                            name: name.to_string(),
                            input: json!({ "file_path": path }),
                        },
                    }));
                    events.push(StreamEvent::UserToolResult(ToolResult {
                        tool_use_id: tool_id,
                        content: ToolResultContent::Text(String::new()),
                        is_error: Some(failed),
                    }));
                }
                events
            }
            "agent_message" => {
                let Some(text) = item.get("text").and_then(Value::as_str) else {
                    return Vec::new();
                };
                if text.is_empty() {
                    return Vec::new();
                }
                self.last_message = text.to_string();
                vec![
                    StreamEvent::Stream {
                        event: StreamInner {
                            session_id: None,
                            event: InnerEvent::ContentStart {
                                index: self.index_for(id),
                                block: ContentBlock::Text {
                                    text: String::new(),
                                },
                            },
                        },
                    },
                    StreamEvent::Assistant(AssistantEvent {
                        session_id: None,
                        block: ContentBlock::Text {
                            text: text.to_string(),
                        },
                    }),
                ]
            }
            "reasoning" => vec![StreamEvent::Stream {
                event: StreamInner {
                    session_id: None,
                    event: InnerEvent::ContentStop {
                        index: self.index_for(id),
                    },
                },
            }],
            "error" => {
                self.error_message = item
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }
}

/// The Bash toolUse event a command execution opens
/// (CodexRunner.swift:154-156): the command unwrapped from its shell
/// wrapper, as the row's input JSON.
fn command_event(id: &str, item: &Value) -> StreamEvent {
    let command = unwrapped(
        item.get("command")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );
    StreamEvent::Assistant(AssistantEvent {
        session_id: None,
        block: ContentBlock::ToolUse {
            id: id.to_string(),
            name: "Bash".to_string(),
            input: json!({ "command": command }),
        },
    })
}

/// Strip the shell wrapper codex wraps commands in
/// (CodexRunner.swift:158-170): a known `-lc` prefix, then one layer of
/// matching quotes; double-quoted inner text additionally unescapes `\"`
/// and `\$`.
fn unwrapped(command: &str) -> String {
    for prefix in ["/bin/zsh -lc ", "/bin/bash -lc ", "bash -lc ", "zsh -lc "] {
        let Some(mut inner) = command.strip_prefix(prefix) else {
            continue;
        };
        let first = inner.chars().next();
        let quoted = matches!(first, Some('\'' | '"'))
            && inner.chars().next_back() == first
            && inner.chars().count() > 1;
        if quoted {
            inner = &inner[1..inner.len() - 1];
            if first == Some('"') {
                return inner.replace("\\\"", "\"").replace("\\$", "$");
            }
        }
        return inner.to_string();
    }
    command.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    // ─── toml_string (CodexRunner.swift:42-60) ─────────────────────────────

    // ─── unwrapped (CodexRunner.swift:158-170) ─────────────────────────────

    // ─── the translator, from recorded codex lines ─────────────────────────

    fn started(id: &str, command: &str) -> StreamEvent {
        StreamEvent::Assistant(AssistantEvent {
            session_id: None,
            block: ContentBlock::ToolUse {
                id: id.into(),
                name: "Bash".into(),
                input: json!({ "command": command }),
            },
        })
    }

    fn tool_finished(id: &str, output: &str, failed: bool) -> StreamEvent {
        StreamEvent::UserToolResult(ToolResult {
            tool_use_id: id.into(),
            content: ToolResultContent::Text(output.into()),
            is_error: Some(failed),
        })
    }

    fn result(subtype: &str, is_error: bool, text: &str, session_id: Option<&str>) -> StreamEvent {
        StreamEvent::Result(ResultEvent {
            subtype: subtype.into(),
            is_error,
            result: text.into(),
            session_id: session_id.map(str::to_string),
            terminal_reason: None,
            api_error_status: None,
            context_tokens: None,
        })
    }

    /// item.completed command_execution closes the row: output from
    /// aggregated_output, failed when status says failed OR the exit code is
    /// nonzero. A row item.started never announced opens here first.
    #[test]
    fn command_completion_closes_the_row() {
        let mut t = CodexTranslator::default();
        t.events(r#"{"type":"item.started","item":{"id":"cmd_1","type":"command_execution","command":"ls"}}"#);
        assert_eq!(
            t.events(
                r#"{"type":"item.completed","item":{"id":"cmd_1","type":"command_execution","command":"ls","status":"completed","exit_code":0,"aggregated_output":"file1\nfile2"}}"#
            ),
            vec![tool_finished("cmd_1", "file1\nfile2", false)]
        );

        // never started: the row opens at completion, then closes
        let mut t = CodexTranslator::default();
        assert_eq!(
            t.events(
                r#"{"type":"item.completed","item":{"id":"cmd_2","type":"command_execution","command":"/bin/zsh -lc 'make'","status":"failed","aggregated_output":"boom"}}"#
            ),
            vec![
                started("cmd_2", "make"),
                tool_finished("cmd_2", "boom", true),
            ]
        );

        // nonzero exit code alone marks the row failed
        let mut t = CodexTranslator::default();
        t.events(r#"{"type":"item.started","item":{"id":"cmd_3","type":"command_execution","command":"ls"}}"#);
        assert_eq!(
            t.events(
                r#"{"type":"item.completed","item":{"id":"cmd_3","type":"command_execution","command":"ls","status":"completed","exit_code":2,"aggregated_output":""}}"#
            ),
            vec![tool_finished("cmd_3", "", true)]
        );
    }

    /// turn.failed finishes errored with error.message, falling back to the
    /// message stashed by an earlier top-level `error` line, then to
    /// "Codex failed" (CodexRunner.swift:86-91).
    #[test]
    fn turn_failed_uses_inline_then_stashed_then_default_message() {
        // inline error wins over a stash
        let mut t = CodexTranslator::default();
        t.events(r#"{"type":"error","message":"stashed earlier"}"#);
        t.events(r#"{"type":"thread.started","thread_id":"th_1"}"#);
        assert_eq!(
            t.events(r#"{"type":"turn.failed","error":{"message":"stream dropped"}}"#),
            vec![result("error", true, "stream dropped", Some("th_1"))]
        );

        // no inline error: the stash
        let mut t = CodexTranslator::default();
        t.events(r#"{"type":"error","message":"experimental api"}"#);
        assert_eq!(
            t.events(r#"{"type":"turn.failed"}"#),
            vec![result("error", true, "experimental api", None)]
        );

        // neither: the fixed fallback
        let mut t = CodexTranslator::default();
        assert_eq!(
            t.events(r#"{"type":"turn.failed"}"#),
            vec![result("error", true, "Codex failed", None)]
        );
    }

    // ─── build_args (CodexRunner.swift:19-40) ──────────────────────────────

    fn images(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(Path::new).map(Path::to_path_buf).collect()
    }

    /// The whole argv, in upstream order, for the default flag combination.
    #[test]
    fn argv_default_full_vector() {
        let s = Settings::default(); // isolates_claude = true
        let args = build_args(
            &s,
            "make a box",
            &images(&[]),
            Path::new("/proj"),
            "SYS",
            None,
        );
        assert_eq!(
            args,
            [
                "exec",
                "--json",
                "--skip-git-repo-check",
                "--sandbox",
                "workspace-write",
                "-C",
                "/proj",
                "-c",
                "approval_policy=\"never\"",
                "-c",
                "developer_instructions=\"SYS\"",
                "--ignore-user-config",
                "make a box",
            ]
        );
    }
}
