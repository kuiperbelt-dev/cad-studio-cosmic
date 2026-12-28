//! Tests can never reach a real agent or the developer's own settings.

use std::path::Path;

use engine::agent::guard;

mod common;

/// A script named `name` that records that it ran.
fn marker_script(dir: &Path, name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let marker = dir.join("ran");
    let script = dir.join(name);
    std::fs::write(
        &script,
        format!("#!/bin/sh\ntouch {}\nexit 0\n", marker.display()),
    )
    .unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    std::fs::set_permissions(&script, perms).unwrap();
    (script, marker)
}

#[test]
fn real_agent_names_and_non_fake_launches_are_refused() {
    for program in ["claude", "/usr/bin/codex", "gemini", "npx"] {
        assert!(guard::check_program(program).is_err(), "{program}");
    }
    assert!(guard::check_program("python3").is_ok());
    assert!(guard::check_agent_launch(&["python3".into(), "/x/other.py".into()]).is_err());
    assert!(
        guard::check_agent_launch(&[
            "python3".into(),
            "/r/fixtures/fake-agent/fake_acp.py".into(),
            "text".into()
        ])
        .is_ok()
    );
}

#[test]
fn locating_a_real_agent_stops_at_the_stub_and_never_reaches_a_real_one() {
    // a "real" claude further down the PATH that records that it ran
    let dir = tempfile::tempdir().unwrap();
    let (_script, marker) = marker_script(dir.path(), "claude");
    // SAFETY: the only test in this binary that touches PATH.
    let old = std::env::var("PATH").unwrap_or_default();
    unsafe { std::env::set_var("PATH", format!("{}:{old}", dir.path().display())) };
    let found = engine::agent::locator::find_agent(engine::agent::locator::AgentKind::Claude, None);
    unsafe { std::env::set_var("PATH", old) };
    assert!(found.is_none(), "{found:?}");
    assert!(!marker.exists(), "the real candidate must never be probed");
}
