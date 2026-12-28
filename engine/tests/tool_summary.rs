use engine::agent::tool_summary::{ToolAction, ToolTitle, live_title, short_command};

#[test]
fn live_title_marks_streaming_partials() {
    let title = |action, lines, streaming| ToolTitle {
        action,
        lines,
        streaming,
    };
    // file_path classifies, the content key is still truncated: title plus ellipsis
    assert_eq!(
        live_title("Write", r#"{"file_path": "/tmp/p/model.py", "conte"#),
        title(ToolAction::WriteModel, None, true)
    );
    // complete content value: line count, no ellipsis
    assert_eq!(
        live_title(
            "Write",
            r#"{"file_path": "/tmp/p/model.py", "content": "a\nb\nc"}"#
        ),
        title(ToolAction::WriteModel, Some(3), false)
    );
    // content still streaming: lines so far plus the ellipsis
    assert_eq!(
        live_title(
            "Write",
            r#"{"file_path": "/tmp/p/model.py", "content": "a\nb"#
        ),
        title(ToolAction::WriteModel, Some(2), true)
    );
    // bare prefix and garbage never panic: the tool's generic title comes back
    assert_eq!(live_title("Write", "{"), ToolAction::WriteFile.into());
    assert_eq!(
        live_title("Bash", "not json"),
        ToolAction::WorkProject.into()
    );
    // the line suffix is Write-only; Edit keeps its plain title
    assert_eq!(
        live_title(
            "Edit",
            r#"{"file_path": "/tmp/p/model.py", "new_string": "x = 1"#
        ),
        title(ToolAction::EditModel, None, true)
    );
    // command partials classify too
    assert_eq!(
        live_title("Bash", r#"{"command": "python model.py"#),
        title(ToolAction::BuildModel, None, true)
    );
}

#[test]
fn short_command_normalizes_venv_and_cd() {
    let py = "/root/.venv/bin/python";
    assert_eq!(
        short_command("cd /root && python model.py", "/root", py),
        "python model.py"
    );
    assert_eq!(
        short_command("/root/.venv/bin/python model.py", "/root", py),
        "python model.py"
    );
    // replacement happens before the cd strip, like upstream
    assert_eq!(
        short_command("cd /root && /root/.venv/bin/python model.py", "/root", py),
        "python model.py"
    );
    // quoted venv paths (spaces) are replaced first, then the bare path
    assert_eq!(
        short_command(
            "\"/opt/my venv/python\" model.py",
            "/w",
            "/opt/my venv/python"
        ),
        "python model.py"
    );
    // only the first line counts
    assert_eq!(
        short_command("/root/.venv/bin/python model.py\nls -la", "/root", py),
        "python model.py"
    );
    // ';' separates when no "&&" is present
    assert_eq!(
        short_command("cd /root; python x.py", "/root", py),
        "python x.py"
    );
    // the cd target must contain the root, otherwise nothing is stripped
    assert_eq!(
        short_command("cd /elsewhere && python x.py", "/root", py),
        "cd /elsewhere && python x.py"
    );
    assert_eq!(
        short_command("python model.py", "/root", py),
        "python model.py"
    );
}
