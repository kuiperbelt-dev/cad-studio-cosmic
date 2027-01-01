//! The claude runner's pure surface, transcribed from the vendored Swift:
//! argv construction (fixtures/upstream-source/ClaudeRunner.swift:28-65),
//! system-prompt rendering (:67-79), the environment bullets
//! (AgentSession.swift:197-217) and turn-prompt assembly with the attachment
//! and missing-output notes (Project.swift:210-256).

use engine::agent::attachments::copy_attachments;
use engine::agent::claude::{TurnRequest, build_args, build_prompt};
use engine::agent::locator::AgentPath;
use std::path::{Path, PathBuf};

mod common;

fn fake_path() -> AgentPath {
    AgentPath {
        path: "/usr/bin/claude".into(),
        version: String::new(),
    }
}

fn golden() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../fixtures/golden")
}

/// A temp project with the real on-disk layout: model.py at the root when
/// asked, the named golden files under output/.
fn mk_project(root_files: &[&str], output_files: &[&str]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("cad-claude-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join("output")).unwrap();
    if root_files.contains(&"model.py") {
        std::fs::write(root.join("model.py"), "# model\n").unwrap();
    }
    for file in output_files {
        std::fs::copy(golden().join(file), root.join("output").join(file)).unwrap();
    }
    root
}

#[test]
fn argv_restricted_bash_allowlist_is_15_separate_entries() {
    let s = engine::settings::Settings {
        restricted_bash: true,
        ..Default::default()
    };
    let args = build_args(
        &fake_path(),
        "p",
        "SYS",
        &s,
        None,
        std::path::Path::new("/v/python"),
    );
    let expected = [
        "Read",
        "Write",
        "Edit",
        "Glob",
        "Grep",
        "Bash(/v/python:*)",
        "Bash(ls:*)",
        "Bash(cat:*)",
        "Bash(head:*)",
        "Bash(tail:*)",
        "Bash(wc:*)",
        "Bash(file:*)",
        "Bash(test:*)",
        "Bash(pwd:*)",
        "Bash(stat:*)",
    ];
    // 15 consecutive separate argv entries after --allowedTools
    let i = args
        .iter()
        .position(|a| a == "--allowedTools")
        .expect("flag present");
    assert_eq!(
        &args[i + 1..i + 16],
        expected,
        "15 separate entries, exact order"
    );
    // spacey python path → the entry itself carries quotes
    let args2 = build_args(
        &fake_path(),
        "p",
        "SYS",
        &s,
        None,
        std::path::Path::new("/opt/my venv/python"),
    );
    assert!(
        args2.contains(&"Bash(\"/opt/my venv/python\":*)".to_string()),
        "quoted inside the entry"
    );
}

#[test]
fn argv_resume_fork_model_effort() {
    let s = engine::settings::Settings {
        claude_model: Some("opus".into()),
        claude_effort: Some("high".into()),
        ..Default::default()
    };
    let args = build_args(
        &fake_path(),
        "p",
        "SYS",
        &s,
        Some("sid-123"),
        std::path::Path::new("/v/python"),
    );
    let joined = args.join("\u{1f}");
    assert!(joined.contains("--resume\u{1f}sid-123"));
    assert!(joined.contains("--fork-session"));
    assert!(joined.contains("--model\u{1f}opus"));
    assert!(joined.contains("--effort\u{1f}high"));
}

#[test]
fn prompt_assembly_with_attachments_and_missing_note() {
    // temp project: model.py present, output/ has model.3mf only
    let root = mk_project(&["model.py"], &["model.3mf"]);
    std::fs::write("/tmp/sketch.png", b"png").unwrap();
    // the bridge's turn start: copy first, then the request carries the
    // copy names (Project.swift:199-203)
    let sources = vec![PathBuf::from("/tmp/sketch.png")];
    let rels = copy_attachments(&sources, &root);
    assert_eq!(rels.len(), 1);
    let req = TurnRequest {
        prompt: String::new(),
        references: rels,
        images: Vec::new(),
    };
    // a ctx over a root without model.py reports nothing missing (the
    // missing_requirements gate), so the attachment sections stand alone
    let no_missing = engine::project::outputs::MissingCtx {
        project_root: Path::new("/nonexistent"),
        output_dir: Path::new("/nonexistent/output"),
        parts_count: 2,
        printer_model: None,
        manifest: None,
    };
    let env = vec!["- output/: empty".to_string()];
    let p = build_prompt(&req, &no_missing, None, &env);
    assert!(p.contains("Create a model based on the attached files."));
    assert!(p.contains(&req.references[0]));
    let missing = engine::project::outputs::MissingCtx {
        project_root: &root,
        output_dir: &root.join("output"),
        parts_count: 2,
        printer_model: Some("P1S"),
        manifest: None,
    };
    let p2 = build_prompt(
        &TurnRequest {
            prompt: "go".into(),
            references: Vec::new(),
            images: Vec::new(),
        },
        &missing,
        Some("the printer changed."),
        &env,
    );
    assert!(p2.contains("Note from CAD Studio: the printer changed."));
    assert!(
        p2.contains("Note from CAD Studio: model.py does not produce these required outputs yet.")
    );
    assert!(p2.contains("model.stl"));
    assert!(
        p2.contains("one drawing page per piece"),
        "parts_count>1 note flows through"
    );
    // the environment note closes every message, after the missing note
    let env_note =
        "\n\nEnvironment (checked by CAD Studio right before this message):\n- output/: empty";
    assert!(p.ends_with(env_note), "{p}");
    assert!(p2.ends_with(env_note), "{p2}");
}

#[test]
fn attachments_copied_with_timestamp_names() {
    let root = mk_project(&[], &[]);
    std::fs::write("/tmp/cad-att-sketch.png", b"png").unwrap();
    let sources = vec![PathBuf::from("/tmp/cad-att-sketch.png")];
    let rels = copy_attachments(&sources, &root);
    let refs_dir = root.join("references");
    let names: Vec<_> = std::fs::read_dir(&refs_dir).unwrap().flatten().collect();
    assert_eq!(names.len(), 1);
    let name = names[0].file_name().into_string().unwrap();
    assert!(
        name.ends_with("-1-cad-att-sketch.png"),
        "unixts-1-name (upstream numbers from 1): {name}"
    );
    assert_eq!(rels[0], format!("references/{name}"));
}
