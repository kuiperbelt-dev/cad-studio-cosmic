//! What becomes of model.py however a turn ends: stopped, quit, cut off, or
//! over with the put-back failing. The agent and the interpreter are fakes.

use app::bridge::{Bridge, Message};
use cosmic::iced::futures::StreamExt;
use cosmic::iced::futures::channel::mpsc::UnboundedReceiver;
use engine::agent::session::EngineEvent;
use engine::project::store::{self, load_chat};
use engine::project::{turn_backup, versions};
use engine::settings::Settings;
use std::path::{Path, PathBuf};
use std::time::Duration;

static ENV_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));
const BEFORE: &str = "wall = 2\nheight = 10\n";

fn fixture(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fixtures")
        .join(path)
}

fn project() -> PathBuf {
    let root = std::env::temp_dir().join(format!("cad-end-{}", uuid::Uuid::new_v4()));
    store::create_project(
        root.parent().unwrap(),
        root.file_name().unwrap().to_str().unwrap(),
    )
    .unwrap();
    std::fs::write(root.join("model.py"), BEFORE).unwrap();
    root
}

fn script(root: &Path) -> Option<String> {
    std::fs::read_to_string(root.join("model.py")).ok()
}

/// The fakes, with an agent that parks mid-tool.
fn fakes(root: &Path) {
    let tool_use = std::fs::read_to_string(fixture("fake-agent/scenarios/tool-use.jsonl")).unwrap();
    let result = tool_use.find("{\"type\":\"user\"").expect("a tool result");
    let (opening, rest) = tool_use.split_at(result);
    let scenario = root.join("scenario.jsonl");
    std::fs::write(&scenario, format!("{opening}#sleep 4000\n{rest}")).unwrap();
    // SAFETY: every caller holds ENV_LOCK.
    unsafe {
        std::env::set_var("CAD_TEST_CLAUDE", fixture("fake-agent/fake_claude.py"));
        std::env::set_var("CAD_FAKE_SCENARIO", scenario);
        std::env::set_var("CAD_STUDIO_RUNNING_PROCESSES", root.join("registry"));
        std::env::set_var("CAD_FAKE_PY_MODE", "copy");
        std::env::set_var("CAD_FAKE_PY_FIXTURES", fixture("golden"));
    }
}

fn open(root: &Path) -> (Bridge, UnboundedReceiver<Message>) {
    app::localize::select("en");
    let (bridge, messages) = Bridge::with_interpreter(fixture("fake-agent/fake_python.py"))
        .launch(Settings::default(), root.to_path_buf());
    bridge.mark_python_ready_for_test();
    (bridge, messages)
}

async fn until(messages: &mut UnboundedReceiver<Message>, pred: impl Fn(&Message) -> bool) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(message) = messages.next().await {
            if pred(&message) {
                return;
            }
        }
        panic!("the message stream ended");
    })
    .await
    .expect("timed out");
}

fn tool(m: &Message) -> bool {
    matches!(m, Message::Event(EngineEvent::ToolStarted { .. }))
}
fn finished(m: &Message) -> bool {
    matches!(m, Message::Event(EngineEvent::TurnFinished(_)))
}
fn built(m: &Message) -> bool {
    matches!(m, Message::BuildFinished { .. })
}

#[tokio::test]
async fn quit_mid_turn_puts_the_script_back() {
    let _guard = ENV_LOCK.lock().await;
    let root = project();
    fakes(&root);
    let (bridge, mut messages) = open(&root);
    bridge.enqueue("longer".into(), vec![]).unwrap();
    until(&mut messages, tool).await;
    std::fs::write(root.join("model.py"), "half\n").unwrap();
    Bridge::quit([&bridge]);
    // on disk before the process may end
    assert_eq!(script(&root).as_deref(), Some(BEFORE));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(script(&root).as_deref(), Some(BEFORE));
}

#[tokio::test]
async fn work_done_after_a_cut_off_turn_survives_the_next_open() {
    let root = project();
    turn_backup::begin(&root).unwrap();
    std::fs::write(root.join("model.py"), "wall = 5\nheight = 50\n").unwrap();
    turn_backup::note_written(&root).unwrap();
    // worked on elsewhere, which recorded a version
    let mut history = Vec::new();
    let now = time::OffsetDateTime::now_utc();
    versions::record(&root, &mut history, "elsewhere", None, now).unwrap();
    store::update_metadata(&root, |m| m.current_version = Some(1)).unwrap();
    let _bridge = open(&root);
    assert_eq!(script(&root).as_deref(), Some("wall = 5\nheight = 50\n"));
    let last = load_chat(&root).unwrap().pop().unwrap();
    assert!(last.text.contains("so it was kept"), "{}", last.text);
}

#[tokio::test]
async fn a_put_back_that_fails_keeps_the_copy_and_says_so() {
    let _guard = ENV_LOCK.lock().await;
    let root = project();
    fakes(&root);
    std::fs::write(root.join(".cadstudio/replaced"), "in the way").unwrap();
    let (bridge, mut messages) = open(&root);
    bridge.enqueue("longer".into(), vec![]).unwrap();
    until(&mut messages, tool).await;
    std::fs::write(root.join("model.py"), "half\n").unwrap();
    bridge.cancel();
    until(&mut messages, finished).await;
    assert_eq!(
        std::fs::read_to_string(root.join(".cadstudio/turn/model.py")).unwrap(),
        BEFORE
    );
    let text = bridge.activity().text();
    assert!(text.contains("couldn’t be put back"), "{text}");
}

#[tokio::test]
async fn stop_in_the_build_after_a_turn_puts_the_script_back() {
    let _guard = ENV_LOCK.lock().await;
    let root = project();
    fakes(&root);
    let (mut bridge, mut messages) = open(&root);
    bridge.start_build(None).unwrap();
    until(&mut messages, built).await;
    let pong = std::fs::read_to_string(fixture("fake-agent/scenarios/pong.jsonl")).unwrap();
    std::fs::write(root.join("scenario.jsonl"), format!("#sleep 600\n{pong}")).unwrap();
    // SAFETY: this test holds ENV_LOCK.
    unsafe { std::env::set_var("CAD_FAKE_PY_MODE", "hang") };
    bridge.enqueue("longer".into(), vec![]).unwrap();
    until(&mut messages, |m| matches!(m, Message::TurnStarted { .. })).await;
    std::fs::write(root.join("model.py"), "wall = 2\nheight = 99\n").unwrap();
    until(&mut messages, finished).await;
    bridge.cancel();
    until(&mut messages, built).await;
    assert_eq!(script(&root).as_deref(), Some(BEFORE));
    assert_eq!(bridge.activity().text(), "Stopped. Your part is unchanged.");
    assert!(!root.join(".cadstudio/turn").exists());
}

#[tokio::test]
async fn stop_leaves_no_outputs_of_the_stopped_turn() {
    let _guard = ENV_LOCK.lock().await;
    let root = project();
    fakes(&root);
    let (mut bridge, mut messages) = open(&root);
    bridge.start_build(None).unwrap();
    until(&mut messages, built).await;
    bridge.enqueue("two plates".into(), vec![]).unwrap();
    until(&mut messages, tool).await;
    std::fs::write(root.join("model.py"), "half\n").unwrap();
    std::fs::write(root.join("output/plate-2.3mf"), "stopped").unwrap();
    bridge.cancel();
    until(&mut messages, finished).await;
    assert!(!root.join("output/plate-2.3mf").exists());
    assert!(root.join("output/model.3mf").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn a_chat_unreadable_for_a_moment_is_not_written_over() {
    use std::os::unix::fs::PermissionsExt;
    let _guard = ENV_LOCK.lock().await;
    let root = project();
    fakes(&root);
    let (mut bridge, mut messages) = open(&root);
    bridge.start_build(None).unwrap();
    until(&mut messages, built).await;
    let before = load_chat(&root).unwrap();
    let chat = root.join(".cadstudio/chat.json");
    std::fs::set_permissions(&chat, std::fs::Permissions::from_mode(0o000)).unwrap();
    bridge.enqueue("longer".into(), vec![]).unwrap();
    until(&mut messages, tool).await;
    bridge.cancel();
    until(&mut messages, finished).await;
    std::fs::set_permissions(&chat, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(load_chat(&root).unwrap(), before);
}

#[tokio::test]
async fn a_failed_build_leaves_the_last_part_that_worked_in_output() {
    let _guard = ENV_LOCK.lock().await;
    let root = project();
    fakes(&root);
    let (mut bridge, mut messages) = open(&root);
    bridge.start_build(None).unwrap();
    until(&mut messages, built).await;
    let part = std::fs::read(root.join("output/model.3mf")).unwrap();
    std::fs::write(root.join("model.py"), "broken\n").unwrap();
    // what a script that fails late has already written
    std::fs::write(root.join("output/model.3mf"), "new shape").unwrap();
    // SAFETY: this test holds ENV_LOCK.
    unsafe { std::env::set_var("CAD_FAKE_PY_MODE", "fail") };
    bridge.start_build(None).unwrap();
    until(&mut messages, built).await;
    assert_eq!(std::fs::read(root.join("output/model.3mf")).unwrap(), part);

    // the error belongs to this script and to no other
    std::fs::write(root.join("model.py"), "edited\n").unwrap();
    assert_eq!(bridge.check_not_built(), Some(1));
    bridge.ask_agent_to_fix_current().unwrap();
    until(&mut messages, |m| matches!(m, Message::TurnStarted { .. })).await;
    let asked = load_chat(&root).unwrap().pop().unwrap().text;
    assert_eq!(asked, "model.py doesn’t build. Run it and fix the script.");
}

#[tokio::test]
async fn a_value_written_but_not_built_is_marked() {
    let _guard = ENV_LOCK.lock().await;
    let root = project();
    fakes(&root);
    let (mut bridge, mut messages) = open(&root);
    bridge.start_build(None).unwrap();
    until(&mut messages, built).await;
    bridge.set_python_state(engine::python::env::EnvState::Unknown);
    bridge.set_parameter("wall", 9.0).unwrap();
    assert_eq!(script(&root).as_deref(), Some("wall = 9\nheight = 10\n"));
    assert_eq!(bridge.not_built(), Some(1));
}

async fn with_a_version(root: &Path) -> (Bridge, UnboundedReceiver<Message>) {
    fakes(root);
    let (mut bridge, mut messages) = open(root);
    bridge.start_build(None).unwrap();
    until(&mut messages, built).await;
    (bridge, messages)
}

/// A message whose stop cannot put the part back: its copy stays held.
async fn leave_a_copy_behind(
    root: &Path,
    bridge: &Bridge,
    messages: &mut UnboundedReceiver<Message>,
) {
    std::fs::write(root.join(".cadstudio/replaced"), "in the way").unwrap();
    bridge.enqueue("longer".into(), vec![]).unwrap();
    until(messages, tool).await;
    std::fs::write(root.join("model.py"), "half\n").unwrap();
    bridge.cancel();
    until(messages, finished).await;
}

#[tokio::test]
async fn an_idle_quit_does_not_undo_later_work() {
    let _guard = ENV_LOCK.lock().await;
    let root = project();
    let (mut bridge, mut messages) = with_a_version(&root).await;
    leave_a_copy_behind(&root, &bridge, &mut messages).await;
    std::fs::remove_file(root.join(".cadstudio/replaced")).unwrap();
    std::fs::write(root.join("model.py"), "wall = 7\nheight = 70\n").unwrap();
    bridge.start_build(None).unwrap();
    until(&mut messages, built).await;
    Bridge::quit([&bridge]);
    assert_eq!(script(&root).as_deref(), Some("wall = 7\nheight = 70\n"));
}

#[tokio::test]
async fn a_turn_without_a_copy_does_not_put_an_older_one_back() {
    let _guard = ENV_LOCK.lock().await;
    let root = project();
    let (bridge, mut messages) = with_a_version(&root).await;
    leave_a_copy_behind(&root, &bridge, &mut messages).await;
    std::fs::write(root.join("model.py"), "wall = 7\nheight = 70\n").unwrap();
    bridge.enqueue("more".into(), vec![]).unwrap();
    until(&mut messages, tool).await;
    std::fs::remove_file(root.join(".cadstudio/replaced")).unwrap();
    std::fs::write(root.join("model.py"), "half again\n").unwrap();
    bridge.cancel();
    until(&mut messages, finished).await;
    assert_eq!(script(&root).as_deref(), Some("half again\n"));
    let text = bridge.activity().text();
    assert!(text.contains("couldn’t be put back"), "{text}");
}

/// As at logout: the agent is gone before the app hears it has to go.
#[tokio::test]
async fn quit_after_the_agent_ended_first_puts_the_script_back() {
    let _guard = ENV_LOCK.lock().await;
    let root = project();
    fakes(&root);
    let (bridge, mut messages) = open(&root);
    bridge.enqueue("longer".into(), vec![]).unwrap();
    until(&mut messages, tool).await;
    std::fs::write(root.join("model.py"), "half\n").unwrap();
    engine::processes::terminate_all();
    tokio::time::sleep(Duration::from_millis(100)).await;
    Bridge::quit([&bridge]);
    assert_eq!(script(&root).as_deref(), Some(BEFORE));
}

#[tokio::test]
async fn stop_keeps_what_was_in_output_when_the_turn_built_nothing() {
    let _guard = ENV_LOCK.lock().await;
    let root = project();
    let (bridge, mut messages) = with_a_version(&root).await;
    // saved by the person, and a part no version has
    std::fs::write(root.join("output/my print.3mf"), "mine").unwrap();
    std::fs::write(root.join("output/model.stl"), "newer part").unwrap();
    bridge.enqueue("what is this?".into(), vec![]).unwrap();
    until(&mut messages, tool).await;
    std::fs::write(root.join("output/saved meanwhile.3mf"), "also mine").unwrap();
    bridge.cancel();
    until(&mut messages, finished).await;
    for (name, content) in [
        ("my print.3mf", "mine"),
        ("model.stl", "newer part"),
        ("saved meanwhile.3mf", "also mine"),
    ] {
        let now = std::fs::read_to_string(root.join("output").join(name)).unwrap();
        assert_eq!(now, content);
    }
}

#[tokio::test]
async fn a_failed_build_keeps_a_file_the_person_put_in_output() {
    let _guard = ENV_LOCK.lock().await;
    let root = project();
    let (mut bridge, mut messages) = with_a_version(&root).await;
    std::fs::write(root.join("output/my print.3mf"), "mine").unwrap();
    // SAFETY: this test holds ENV_LOCK.
    unsafe { std::env::set_var("CAD_FAKE_PY_MODE", "fail") };
    bridge.set_parameter("wall", 9.0).unwrap();
    until(&mut messages, built).await;
    assert!(root.join("output/my print.3mf").exists());
}

#[tokio::test]
async fn a_chat_of_bytes_that_are_not_text_is_moved_aside() {
    let _guard = ENV_LOCK.lock().await;
    let root = project();
    fakes(&root);
    let chat = root.join(".cadstudio/chat.json");
    std::fs::write(&chat, b"[{\"id\": \xff\xfe\x80").unwrap();
    let (bridge, mut messages) = open(&root);
    assert!(root.join(".cadstudio/chat.json.damaged").exists());
    bridge.enqueue("a hook".into(), vec![]).unwrap();
    until(&mut messages, tool).await;
    bridge.cancel();
    until(&mut messages, finished).await;
    let rows = load_chat(&root).unwrap();
    assert!(rows.iter().any(|row| row.text == "a hook"));
    assert!(rows[0].text.contains("can’t be read"), "{}", rows[0].text);
}

/// Plates of `mb` MiB in all, each different from the last call's.
fn fill_output(root: &Path, mb: usize, round: u8) {
    for n in 0..10 {
        let block = vec![round; (mb << 20) / 10];
        std::fs::write(root.join(format!("output/plate-{}.3mf", n + 2)), block).unwrap();
    }
}

/// Run by hand, on a quiet disk:
/// `cargo test -p app --test turn_endings the_window_does_not_wait -- --ignored --nocapture`
#[ignore = "times half a gigabyte of copying"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_window_does_not_wait_for_the_copy() {
    let _guard = ENV_LOCK.lock().await;
    let root = project();
    fakes(&root);
    fill_output(&root, 500, 1);
    let (bridge, mut messages) = open(&root);
    // the longest one of the window's calls took until `done`
    let longest = |done: &dyn Fn() -> bool| {
        let started = std::time::Instant::now();
        let mut longest = Duration::ZERO;
        while !done() {
            let call = std::time::Instant::now();
            let _ = bridge.not_built();
            longest = longest.max(call.elapsed());
            std::thread::sleep(Duration::from_millis(5));
            assert!(started.elapsed() < Duration::from_secs(120));
        }
        (longest, started.elapsed())
    };
    let held = root.join(".cadstudio/turn");
    bridge.enqueue("longer".into(), vec![]).unwrap();
    let start = longest(&|| held.exists());
    until(&mut messages, tool).await;
    std::fs::write(root.join("model.py"), "half\n").unwrap();
    fill_output(&root, 500, 2);
    bridge.cancel();
    let stop = longest(&|| !held.exists());
    until(&mut messages, finished).await;
    println!("(longest wait, whole step): start {start:?}, stop {stop:?}");
    std::fs::remove_dir_all(&root).unwrap();
    assert!(start.0 < Duration::from_millis(200));
    assert!(stop.0 < Duration::from_millis(200));
}

/// Needs a small file system in `CAD_SMALL_FS`. Build the tests, then, with
/// `$d` an empty folder and `$test` this test's binary:
/// `unshare -rm sh -c "mount -t tmpfs -o size=42m none $d && CAD_SMALL_FS=$d $test no_room --ignored"`
#[ignore = "needs a small file system"]
#[test]
fn no_room_for_the_copy_of_output_still_holds_the_script() {
    let small = std::env::var_os("CAD_SMALL_FS").expect("CAD_SMALL_FS names a small file system");
    let dir = tempfile::tempdir_in(small).unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("output")).unwrap();
    std::fs::write(root.join("model.py"), BEFORE).unwrap();
    fill_output(root, 25, 1);
    turn_backup::begin(root).unwrap();
    assert!(!root.join(".cadstudio/turn.new").exists());
    assert!(!root.join(".cadstudio/turn/output").exists());
    // there is room for the turn to work
    std::fs::write(root.join("model.py"), vec![b'#'; 2 << 20]).unwrap();
    turn_backup::note_written(root).unwrap();
    assert_eq!(
        turn_backup::recover(root),
        turn_backup::Recovery::ScriptOnly
    );
    assert_eq!(script(root).as_deref(), Some(BEFORE));
}
