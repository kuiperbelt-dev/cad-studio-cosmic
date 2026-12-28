//! setup sheet tests: event-to-state reduction and button model —
//! synthetic EnvEvents, no processes.

use app::sheets::SetupSheetState;
use engine::python::env::{EnvEvent, EnvFailure, EnvLog, EnvState, EnvStep, InstallError};

#[test]
fn events_reduce_to_sheet_state() {
    app::localize::select("en");
    let mut s = SetupSheetState::new();
    assert_eq!(s.state, EnvState::Unknown);
    s.apply(&EnvEvent::Progress {
        value: 0.1,
        step: EnvStep::CreatingVenv,
    });
    assert_eq!((s.progress, s.step.as_str()), (0.1, "Preparing…"));
    s.apply(&EnvEvent::Log(EnvLog::Text("$ uv venv".into())));
    s.apply(&EnvEvent::Log(EnvLog::Step(EnvStep::UpgradingPip)));
    assert!(s.log.contains("$ uv venv\nPreparing…\n"), "{}", s.log);
    s.apply(&EnvEvent::Finished(Ok(engine::python::env::EnvReady {
        build123d_version: "0.8.1".into(),
        versions: "Python 3.12.4, build123d 0.8.1".into(),
    })));
    assert_eq!(
        s.state,
        EnvState::Ready {
            build123d_version: "0.8.1".into()
        }
    );
    // no versions_display() assertion here: the shared cell is set by the
    // python::env drivers, not by the sheet reducer — their tests pin it.
    let mut f = SetupSheetState::new();
    // typed failures — Missing is its own sheet state
    f.apply(&EnvEvent::Finished(Err(
        engine::python::env::EnvFailure::Missing,
    )));
    assert_eq!(f.state, EnvState::Missing);
    f.apply(&EnvEvent::Finished(Err(EnvFailure::InstallFailed(
        InstallError::CommandFailed {
            command: "uv".into(),
        },
    ))));
    assert_eq!(
        f.state,
        EnvState::Failed("The installation didn’t finish. Show Details says why.".into())
    );
    // CheckFailed localizes its catalog label into Failed
    f.apply(&EnvEvent::Finished(Err(EnvFailure::CheckFailed)));
    assert_eq!(
        f.state,
        EnvState::Failed("The modeling tools are damaged. Install them again.".into())
    );
}

/// `interactiveDismissDisabled(python.isInstalling)`
/// (PythonSetupSheet.swift:58) — dismissal is blocked while an INSTALL
/// runs only; a check and every terminal state stay dismissable.
#[test]
fn dismissal_blocked_only_while_installing() {
    assert!(app::sheets::dismiss_blocked(&EnvState::Installing));
    for state in [
        EnvState::Unknown,
        EnvState::Checking,
        EnvState::Missing,
        EnvState::Ready {
            build123d_version: String::new(),
        },
        EnvState::Failed("x".into()),
    ] {
        assert!(
            !app::sheets::dismiss_blocked(&state),
            "{state:?} must be dismissable"
        );
    }
}
