//! The UI drive harness: a script of app messages, parsed from a file and
//! streamed into the update loop with delays — UI smoke-driving without
//! synthetic input (COSMIC 1.6 gates injected pointer/keyboard events
//! per connection, making xdotool-style automation unusable).
//!
//! Enabled only when `CAD_STUDIO_DRIVE` names a script file at launch;
//! unset, the app is untouched. Lines are `<command> [args…]`; `#` starts
//! a comment. The commands are the handful of user actions the smoke
//! flow needs, each mapping to exactly the Message a real interaction
//! would produce:
//!
//! ```text
//! setup Continue                  # the first-run sheet's Continue
//! welcome NewProject              # the Create New Project button
//! sheet Name <text…>              # type a project name
//! sheet Advance                   # the sheet's Next ( Return)
//! sheet Cancel                    # the sheet's Cancel
//! parent <dir>                    # the folder portal answering <dir>
//! saveas <path>                   # the export save portal answering
//!                                 # <path> (the portal needs a user; the
//!                                 # zip + activity path downstream is real)
//! recent <path>                   # click a recents row
//! chat <text…>                    # stage the text as the chat draft and
//!                                 # SEND it through the real shell path
//!                                 # (a keyboard-free user turn)
//! versioncard                     # toggle the project window's version-
//!                                 # history card open/closed — the
//!                                 # toolbar clock button's message (the
//!                                 # frame pass's card capture)
//! build                           # the toolbar's Build Model button
//! viewer <toggle>                 # a viewer toggle on the project window:
//!                                 # Parameters (the overlay), Section,
//!                                 # Animation, PartsCollapsed (the Parts
//!                                 # card's chevron), Playback (play/pause),
//!                                 # Scrub <seconds> (the motion scrubber)
//! python Close                    # the python setup sheet's Close
//! python Install                  # the python setup sheet's Install
//! python Cancel                   # ... its Cancel, and `python Retry`
//! agent Close                     # the agent-missing sheet's Close
//! settings <tab name>             # open (or focus) the settings window
//!                                 # at Generale/Agente/Avanzate —
//!                                 # the ⌘, route without a keyboard
//!                                 # (the :99 frame pass's per-tab capture)
//! about                           # open or close the About window
//! shortcuts                       # open or close the Keyboard shortcuts window
//! permit <option id>              # answer the agent's open permission
//!                                 # question with that option
//! restore <n>                     # the version card's Ripristina on
//!                                 # version n
//! layout <Assembled|Exploded|Plate> # the parts overlay's layout picker
//! cancel                          # the toolbar's Stop button
//! attach <path>                   # add a file to the chat draft's
//!                                 # attachments, as a drop does
//! viewer Compare <n>              # the parameters overlay's compare
//!                                 # picker on version n
//! param <row> <value|*factor>     # commit the row-th parameter (1-based,
//!                                 # the overlay's order) to a value, or
//!                                 # scale its current value by a factor
//! waitturn <secs>                 # wait until the project window's turn
//!                                 # (or build) is over; past <secs> the
//!                                 # script fails and stops
//! mark <label>                    # log a capture point for the runner
//!                                 # (scripts/rig/e2e/run.sh), with the
//!                                 # project's activity kind
//!                                 # (idle/working/succeeded/failed)
//! noop                            # a no-op message (forces a view pass)
//! sleep <ms>                      # pause before the next line
//! ```
//!
//! Every log line goes to stderr as `<HH:MM:SS.mmm> CAD_STUDIO_DRIVE: …`;
//! a failed script logs `FAIL …` and a finished one logs `DONE`.
//!
//! Parsing is pure and unit-tested; `startup_task` is the only impure
//! seam (env + file read), called once from `init`.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use cosmic::Task;
use engine::settings::PartsLayout;

use crate::activity::Activity;
use crate::app::Message;
use crate::sheets;
use crate::viewer_pane;
use crate::windows::{project, welcome};

/// One parsed script line: a pause, a message to feed the app, a wait for
/// the project's turn, or a capture point.
#[derive(Debug, Clone)]
pub enum Step {
    Sleep(Duration),
    Msg(Message),
    WaitTurn(Duration),
    Mark(String),
}

/// A `param` line's target value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ParamValue {
    To(f64),
    Times(f64),
}

impl ParamValue {
    /// The committed value given the row's current one.
    pub fn apply(self, current: f64) -> f64 {
        match self {
            ParamValue::To(value) => value,
            ParamValue::Times(factor) => current * factor,
        }
    }
}

/// How long a project must have been idle before `waitturn` trusts it: a
/// finished turn can hand straight over to a build.
const SETTLE: Duration = Duration::from_millis(1500);
/// How long `waitturn` waits for a just-sent turn to show up as busy before
/// taking an idle project as "nothing started" (a refused send).
const START_GRACE: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(100);

/// The app's side of `waitturn` and `mark`: the project window's activity
/// kind, published after every update, and how many busy-to-idle edges
/// (finished turns or builds) it has seen.
#[derive(Debug, Default)]
pub struct TurnProbe {
    kind: AtomicU8,
    finished: AtomicU64,
}

const IDLE: u8 = 0;
const WORKING: u8 = 1;
const SUCCEEDED: u8 = 2;
const FAILED: u8 = 3;

impl TurnProbe {
    pub fn publish(&self, activity: &Activity) {
        let kind = match activity {
            Activity::Idle => IDLE,
            Activity::Working(_) => WORKING,
            Activity::Succeeded(_) => SUCCEEDED,
            Activity::Failed(_) => FAILED,
        };
        if self.kind.swap(kind, Ordering::SeqCst) == WORKING && kind != WORKING {
            self.finished.fetch_add(1, Ordering::SeqCst);
        }
    }

    pub fn busy(&self) -> bool {
        self.kind.load(Ordering::SeqCst) == WORKING
    }

    /// The activity kind as a `mark` line logs it.
    pub fn activity(&self) -> &'static str {
        match self.kind.load(Ordering::SeqCst) {
            WORKING => "working",
            SUCCEEDED => "succeeded",
            FAILED => "failed",
            _ => "idle",
        }
    }

    pub fn finished(&self) -> u64 {
        self.finished.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitVerdict {
    Wait,
    Idle,
    TimedOut,
}

/// One `waitturn` poll: `turn_ended` is whether a busy-to-idle edge
/// happened since the wait began, `idle_for` how long the project has been
/// continuously idle as the waiter saw it.
fn wait_verdict(
    elapsed: Duration,
    timeout: Duration,
    busy: bool,
    turn_ended: bool,
    idle_for: Duration,
) -> WaitVerdict {
    if !busy && idle_for >= SETTLE && (turn_ended || elapsed >= START_GRACE) {
        WaitVerdict::Idle
    } else if elapsed >= timeout {
        WaitVerdict::TimedOut
    } else {
        WaitVerdict::Wait
    }
}

/// Poll the probe until [`wait_verdict`] settles; `Ok` carries the wait.
async fn wait_turn(probe: &TurnProbe, timeout: Duration) -> Result<Duration, Duration> {
    let start = Instant::now();
    let before = probe.finished();
    let mut idle_since = (!probe.busy()).then_some(start);
    loop {
        let now = Instant::now();
        let busy = probe.busy();
        idle_since = match (busy, idle_since) {
            (true, _) => None,
            (false, None) => Some(now),
            (false, since) => since,
        };
        let idle_for = idle_since.map_or(Duration::ZERO, |since| now - since);
        let elapsed = now - start;
        match wait_verdict(elapsed, timeout, busy, probe.finished() > before, idle_for) {
            WaitVerdict::Idle => return Ok(elapsed),
            WaitVerdict::TimedOut => return Err(elapsed),
            WaitVerdict::Wait => tokio::time::sleep(POLL).await,
        }
    }
}

/// A drive log line on stderr, timestamped.
pub fn log(line: &str) {
    eprintln!(
        "{} CAD_STUDIO_DRIVE: {line}",
        chrono::Local::now().format("%H:%M:%S%.3f")
    );
}

/// `<command> <arg>` lines whose argument is required.
fn required<'a>(rest: &'a str, number: usize, what: &str) -> Result<&'a str, String> {
    if rest.is_empty() {
        Err(format!("line {}: {what}", number + 1))
    } else {
        Ok(rest)
    }
}

fn project_msg(message: project::Message) -> Step {
    Step::Msg(Message::DriveProject(message))
}

/// Parse a drive script. Unknown commands are errors (a typo'd line
/// should fail the smoke run loudly, not silently no-op).
pub fn parse(script: &str) -> Result<Vec<Step>, String> {
    let mut steps = Vec::new();
    for (number, raw) in script.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let (command, rest) = match line.split_once(' ') {
            Some((command, rest)) => (command, rest.trim()),
            None => (line, ""),
        };
        let step = match command {
            "sleep" => {
                let ms: u64 = rest
                    .parse()
                    .map_err(|_| format!("line {}: sleep wants milliseconds", number + 1))?;
                Step::Sleep(Duration::from_millis(ms))
            }
            "setup" => {
                let (sub, text) = rest
                    .split_once(' ')
                    .map(|(c, r)| (c, r.trim()))
                    .unwrap_or((rest, ""));
                match (sub, text) {
                    ("Continue", "") => {
                        Step::Msg(Message::SetupSheet(sheets::SetupMessage::Continue))
                    }
                    _ => return Err(format!("line {}: unknown setup command", number + 1)),
                }
            }
            "welcome" => match rest {
                "NewProject" => Step::Msg(Message::Welcome(welcome::Message::NewProject)),
                _ => return Err(format!("line {}: unknown welcome command", number + 1)),
            },
            "sheet" => {
                let (sub, text) = rest
                    .split_once(' ')
                    .map(|(c, r)| (c, r.trim()))
                    .unwrap_or((rest, ""));
                match sub {
                    "Name" => Step::Msg(Message::Welcome(welcome::Message::NewSheet(
                        welcome::new_project::Message::Name(text.to_string()),
                    ))),
                    "Advance" => Step::Msg(Message::Welcome(welcome::Message::NewSheet(
                        welcome::new_project::Message::Advance,
                    ))),
                    "Cancel" => Step::Msg(Message::Welcome(welcome::Message::NewSheet(
                        welcome::new_project::Message::Cancel,
                    ))),
                    _ => return Err(format!("line {}: unknown sheet command", number + 1)),
                }
            }
            "parent" => Step::Msg(Message::ParentFolderChosen(Ok(vec![PathBuf::from(rest)]))),
            "saveas" => {
                if rest.is_empty() {
                    return Err(format!(
                        "line {}: saveas wants a destination path",
                        number + 1
                    ));
                }
                Step::Msg(Message::DriveSaveAs(PathBuf::from(rest)))
            }
            "recent" => Step::Msg(Message::Welcome(welcome::Message::OpenRecent(
                PathBuf::from(rest),
            ))),
            "chat" => {
                if rest.is_empty() {
                    return Err(format!("line {}: chat wants text", number + 1));
                }
                Step::Msg(Message::DriveChat(rest.to_string()))
            }
            "versioncard" => Step::Msg(Message::DriveVersionCard),
            "build" => Step::Msg(Message::DriveBuild),
            "viewer" => project_msg(project::Message::Viewer(viewer_toggle(rest).ok_or_else(
                || {
                    format!(
                        "line {}: viewer wants Parameters/Section/Animation/PartsCollapsed/Playback/Scrub <s>/Compare <n>",
                        number + 1
                    )
                },
            )?)),
            "python" => match rest {
                "Close" => Step::Msg(Message::PythonSheet(sheets::PythonMessage::Close)),
                "Install" => Step::Msg(Message::PythonSheet(sheets::PythonMessage::Install)),
                "Cancel" => Step::Msg(Message::PythonSheet(sheets::PythonMessage::Cancel)),
                "Retry" => Step::Msg(Message::PythonSheet(sheets::PythonMessage::Retry)),
                _ => return Err(format!("line {}: unknown python command", number + 1)),
            },
            "agent" => match rest {
                "Close" => Step::Msg(Message::AgentSheet(sheets::AgentMessage::Close)),
                _ => return Err(format!("line {}: unknown agent command", number + 1)),
            },
            "noop" => Step::Msg(Message::Noop),
            "settings" => {
                let tab = match rest {
                    "Generale" | "" => crate::windows::settings::Tab::General,
                    "Agente" => crate::windows::settings::Tab::Agent,
                    "Avanzate" | "Python" => crate::windows::settings::Tab::Advanced,
                    _ => {
                        return Err(format!(
                            "line {}: settings wants a tab (Generale/Agente/Avanzate)",
                            number + 1
                        ));
                    }
                };
                Step::Msg(Message::OpenSettings(tab))
            }
            "about" => Step::Msg(Message::ToggleAbout),
            "shortcuts" => Step::Msg(Message::ToggleShortcuts),
            "permit" => project_msg(project::Message::DrivePermit(
                required(rest, number, "permit wants an option id")?.to_string(),
            )),
            "restore" => project_msg(project::Message::Restore(
                rest.parse()
                    .map_err(|_| format!("line {}: restore wants a version number", number + 1))?,
            )),
            "layout" => {
                let layout = match rest {
                    "Assembled" => PartsLayout::Assembled,
                    "Exploded" => PartsLayout::Exploded,
                    "Plate" => PartsLayout::Plate,
                    _ => {
                        return Err(format!(
                            "line {}: layout wants Assembled/Exploded/Plate",
                            number + 1
                        ));
                    }
                };
                project_msg(project::Message::Viewer(viewer_pane::Message::SetLayout(
                    layout,
                )))
            }
            "cancel" => {
                if !rest.is_empty() {
                    return Err(format!("line {}: cancel takes no argument", number + 1));
                }
                project_msg(project::Message::Command(project::Command::Stop))
            }
            "attach" => project_msg(project::Message::Chat(
                crate::chat_view::Message::AttachContent(
                    crate::attachments::ClipboardContent::Files(vec![PathBuf::from(required(
                        rest,
                        number,
                        "attach wants a file path",
                    )?)]),
                ),
            )),
            "param" => {
                let wants = || format!("line {}: param wants <row ≥ 1> <value|*factor>", number + 1);
                let (row, value) = rest.split_once(' ').ok_or_else(wants)?;
                let row: usize = row.parse().ok().filter(|row| *row >= 1).ok_or_else(wants)?;
                let value = value.trim();
                let value = match value.strip_prefix('*') {
                    Some(factor) => ParamValue::Times(factor.parse().map_err(|_| wants())?),
                    None => ParamValue::To(value.parse().map_err(|_| wants())?),
                };
                Step::Msg(Message::DriveParameter(row, value))
            }
            "waitturn" => {
                let seconds: u64 = rest.parse().ok().filter(|s| *s > 0).ok_or_else(|| {
                    format!("line {}: waitturn wants a timeout in seconds", number + 1)
                })?;
                Step::WaitTurn(Duration::from_secs(seconds))
            }
            "mark" => Step::Mark(required(rest, number, "mark wants a label")?.to_string()),
            _ => return Err(format!("line {}: unknown command `{command}`", number + 1)),
        };
        steps.push(step);
    }
    Ok(steps)
}

/// The viewer toggle a `viewer` line names.
fn viewer_toggle(name: &str) -> Option<viewer_pane::Message> {
    Some(match name {
        "Parameters" => viewer_pane::Message::ToggleParameters,
        "Section" => viewer_pane::Message::ToggleSection,
        "Animation" => viewer_pane::Message::ToggleAnimation,
        "PartsCollapsed" => viewer_pane::Message::TogglePartsCollapsed,
        "Playback" => viewer_pane::Message::TogglePlayback,
        _ => {
            if let Some(version) = name.strip_prefix("Compare ") {
                return Some(viewer_pane::Message::Parameters(
                    crate::parameters_view::Message::Compare(Some(version.trim().parse().ok()?)),
                ));
            }
            let seconds = name.strip_prefix("Scrub ")?.trim().parse().ok()?;
            viewer_pane::Message::Scrub(seconds)
        }
    })
}

/// The `init` seam: when `CAD_STUDIO_DRIVE` names a script, stream its
/// steps into the update loop (a `sleep` line delays the next message, a
/// `waitturn` line polls the returned probe, which the app publishes into).
pub fn startup_task() -> (Task<Message>, Option<Arc<TurnProbe>>) {
    let Some(path) = std::env::var_os("CAD_STUDIO_DRIVE") else {
        return (Task::none(), None);
    };
    let script = match std::fs::read_to_string(&path) {
        Ok(script) => script,
        Err(why) => {
            log(&format!("FAIL cannot read {}: {why}", path.display()));
            return (Task::none(), None);
        }
    };
    let steps = match parse(&script) {
        Ok(steps) => steps,
        Err(why) => {
            log(&format!("FAIL {why}"));
            return (Task::none(), None);
        }
    };
    let probe = Arc::new(TurnProbe::default());
    let waiter = probe.clone();
    let task = Task::stream(cosmic::iced::stream::channel(
        16,
        async move |mut sender| {
            for step in steps {
                match step {
                    Step::Sleep(duration) => tokio::time::sleep(duration).await,
                    Step::Msg(message) => {
                        let _ = sender.try_send(message);
                    }
                    Step::WaitTurn(timeout) => match wait_turn(&waiter, timeout).await {
                        Ok(waited) => {
                            log(&format!("waitturn idle after {:.1}s", waited.as_secs_f64()))
                        }
                        Err(waited) => {
                            log(&format!(
                                "FAIL waitturn: still busy after {:.1}s (timeout {}s)",
                                waited.as_secs_f64(),
                                timeout.as_secs()
                            ));
                            return;
                        }
                    },
                    Step::Mark(label) => {
                        log(&format!("MARK {label} activity={}", waiter.activity()))
                    }
                }
            }
            log("DONE");
        },
    ));
    (task, Some(probe))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real-agent end-to-end script (scripts/rig/e2e/e2e.drive) parses
    /// once run.sh renders its paths, and waits for every turn it sends.
    #[test]
    fn the_e2e_script_parses() {
        let script = include_str!("../../scripts/rig/e2e/e2e.drive")
            .replace("@PROJECT@", "/tmp/e2e/e2e-cubo")
            .replace("@PNG@", "/tmp/e2e/schizzo.png")
            .replace("@ZIP@", "/tmp/e2e/e2e-cubo.zip");
        let steps = parse(&script).unwrap();
        let chats = steps
            .iter()
            .filter(|step| matches!(step, Step::Msg(Message::DriveChat(_))))
            .count();
        let waits = steps
            .iter()
            .filter(|step| matches!(step, Step::WaitTurn(_)))
            .count();
        assert_eq!(chats, 5, "the five agent turns");
        assert!(waits >= chats, "every turn is waited for");
    }

    /// `waitturn` returns once the project has been idle for the settle
    /// time AND either a turn ended since the wait began or the start grace
    /// passed without one starting (a refused send never goes busy); it
    /// fails once the timeout passes first.
    #[test]
    fn wait_verdicts() {
        let s = Duration::from_secs;
        let ms = Duration::from_millis;
        let t = s(60);
        // just sent: idle, nothing ended, inside the grace — keep waiting
        assert_eq!(
            wait_verdict(ms(200), t, false, false, ms(200)),
            WaitVerdict::Wait
        );
        // the turn is running
        assert_eq!(
            wait_verdict(s(30), t, true, false, ms(0)),
            WaitVerdict::Wait
        );
        // the turn ended, but idle only briefly (a build may follow)
        assert_eq!(
            wait_verdict(s(31), t, false, true, ms(300)),
            WaitVerdict::Wait
        );
        // the turn ended and the project settled idle
        assert_eq!(
            wait_verdict(s(33), t, false, true, SETTLE),
            WaitVerdict::Idle
        );
        // nothing ever started: idle past the grace
        assert_eq!(
            wait_verdict(START_GRACE, t, false, false, START_GRACE),
            WaitVerdict::Idle
        );
        // still busy at the timeout
        assert_eq!(
            wait_verdict(t, t, true, false, ms(0)),
            WaitVerdict::TimedOut
        );
        // idle at the timeout but not yet settled after an ended turn
        assert_eq!(
            wait_verdict(t, t, false, true, ms(100)),
            WaitVerdict::TimedOut
        );
    }
}
