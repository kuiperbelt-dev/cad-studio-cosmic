//! setup sheet tests: event-to-state reduction and button model —
//! synthetic EnvEvents, no processes.

use app::sheets::{Bar, SetupButtons, SetupSheetState};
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
    assert_eq!(
        (s.progress, s.step.as_str()),
        (0.1, "Creating the virtual environment…")
    );
    s.apply(&EnvEvent::Log(EnvLog::Text("$ uv venv".into())));
    s.apply(&EnvEvent::Log(EnvLog::Step(EnvStep::UpgradingPip)));
    assert!(s.log.contains("$ uv venv\nUpdating pip…\n"), "{}", s.log);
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
        EnvState::Failed(
            "The Python environment exists, but build123d or matplotlib can’t be imported.".into()
        )
    );
}

#[test]
fn button_model_matches_upstream_states() {
    assert!(matches!(
        app::sheets::buttons(&EnvState::Ready {
            build123d_version: String::new()
        }),
        SetupButtons::Done
    ));
    assert!(matches!(
        app::sheets::buttons(&EnvState::Installing),
        SetupButtons::Busy
    ));
    assert!(matches!(
        app::sheets::buttons(&EnvState::Checking),
        SetupButtons::Busy
    ));
    assert!(matches!(
        app::sheets::buttons(&EnvState::Unknown),
        SetupButtons::LaterAndInstall
    ));
    assert!(matches!(
        app::sheets::buttons(&EnvState::Missing),
        SetupButtons::LaterAndInstall
    ));
    assert!(matches!(
        app::sheets::buttons(&EnvState::Failed("x".into())),
        SetupButtons::LaterAndInstall
    ));
}

/// The app-side state entries: `check`'s kick marks Checking (upstream
/// `check()` sets `.checking` first thing, PythonEnvironment.swift:35) and
/// `install`'s kick clears the previous run — upstream install()'s
/// `state = .installing; log = ""; progress = 0` (:56-58) — so a failed
/// run's log and bar never bleed into the retry.
#[test]
fn kicks_enter_checking_and_installing() {
    let mut sheet = SetupSheetState::new();
    sheet.apply(&EnvEvent::Log(EnvLog::Text(
        "stale log from a failed run".into(),
    )));
    sheet.apply(&EnvEvent::Progress {
        value: 0.4,
        step: EnvStep::InstallFailed,
    });
    sheet.begin_checking();
    assert_eq!(sheet.state, EnvState::Checking);
    assert_eq!(
        sheet.log, "stale log from a failed run\n",
        "checking keeps the log"
    );
    sheet.begin_installing();
    assert_eq!(sheet.state, EnvState::Installing);
    assert_eq!(sheet.log, "");
    assert_eq!((sheet.progress, sheet.step.as_str()), (0.0, ""));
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

/// The sheet's strings read through `fl!`; their keys resolve to the en
/// catalog values for the sheet's surfaces (PythonSetupSheet.swift:15-17,
/// 37, 63-80), verbatim. `select("en")` pins the shared loader so the host
/// locale cannot decide the outcome.
#[test]
fn sheet_strings_match_the_en_catalog() {
    app::localize::select("en");
    assert_eq!(
        app::localize::lookup("installazione-componenti"),
        "Modeling tools"
    );
    assert_eq!(
        app::localize::lookup(
            "cad-studio-usa-un-ambiente-python-dedicato-con-build123d-matplotlib-e-numpy-per-generare-modelli-e-tavole-tecniche-l-installazione-scarica-circa-200-mb"
        ),
        "CAD Studio needs its modeling tools: about 340 MB to download, 1.1 GB on disk."
    );
    assert_eq!(app::localize::lookup("mostra-dettagli"), "Show Details");
    assert_eq!(app::localize::lookup("fine"), "Done");
    assert_eq!(app::localize::lookup("pi-tardi"), "Later");
    assert_eq!(app::localize::lookup("installa"), "Install");
    assert_eq!(
        app::localize::lookup("installazione-in-corso"),
        "Installing…"
    );
}

/// Element construction is pure (the viewer pane's established pattern):
/// the sheet renders one frame in every button shape, with the log
/// disclosure both closed and open.
#[test]
fn python_sheet_view_builds_in_every_button_shape() {
    for state in [
        EnvState::Unknown,
        EnvState::Checking,
        EnvState::Missing,
        EnvState::Installing,
        EnvState::Ready {
            build123d_version: "0.8.1".into(),
        },
        EnvState::Failed("The command “uv” failed. Check the log for details.".into()),
    ] {
        let mut sheet = app::sheets::PythonSetup::default();
        sheet.state.state = state;
        sheet.state.progress = 0.5;
        sheet.state.step = "Installing build123d, matplotlib and numpy…".into();
        sheet.state.log = "$ uv venv\nresolving…\n".into();
        let _ = app::sheets::view_python_setup(&sheet);
        sheet.shows_log = true;
        let _ = app::sheets::view_python_setup(&sheet);
    }
}

#[test]
fn a_lost_connection_is_said_in_plain_words_with_the_button_to_press() {
    app::localize::select("en");
    let mut sheet = SetupSheetState::new();
    sheet.apply(&EnvEvent::Finished(Err(EnvFailure::InstallFailed(
        InstallError::ConnectionLost,
    ))));
    assert_eq!(
        sheet.state,
        EnvState::Failed(
            "The internet connection was lost. Check it, then press Try Again.".into()
        )
    );
    assert_eq!(app::sheets::install_label(&sheet.state), "Try Again");
    assert_eq!(app::sheets::install_label(&EnvState::Missing), "Install");
}

#[test]
fn a_canceled_install_offers_install_again_with_an_empty_bar() {
    let mut sheet = SetupSheetState::new();
    sheet.begin_installing();
    sheet.apply(&EnvEvent::Progress {
        value: 0.25,
        step: EnvStep::InstallingPackages,
    });
    sheet.apply(&EnvEvent::Silent(true));
    assert!(sheet.silent);
    sheet.apply(&EnvEvent::Finished(Err(EnvFailure::Canceled)));
    assert_eq!(
        (sheet.state.clone(), sheet.progress),
        (EnvState::Missing, 0.0)
    );
    sheet.begin_installing();
    assert!(!sheet.silent);
}

/// Measured from an empty computer: 336 MB downloaded, 1.1 GB on disk.
#[test]
fn the_setup_says_what_is_really_downloaded_and_used() {
    for (language, down, disk) in [
        ("de", "340 MB", "1,1 GB"),
        ("fr", "340 Mo", "1,1 Go"),
        ("it", "340 MB", "1,1 GB"),
        ("en", "340 MB", "1.1 GB"),
    ] {
        app::localize::select(language);
        let text = app::fl!(
            "cad-studio-usa-un-ambiente-python-dedicato-con-build123d-matplotlib-e-numpy-per-generare-modelli-e-tavole-tecniche-l-installazione-scarica-circa-200-mb"
        );
        assert!(text.contains(down) && text.contains(disk), "{text}");
    }
}

/// The bar never stands still while something of unknown size is fetched,
/// and a download of known size says how far it is.
#[test]
fn the_bar_moves_or_counts_megabytes() {
    let mut sheet = SetupSheetState::new();
    sheet.state = EnvState::Installing;
    let step = |value, step| EnvEvent::Progress { value, step };
    sheet.apply(&step(0.06, EnvStep::DownloadingInstaller));
    assert_eq!(sheet.bar(), Bar::Moving);
    sheet.apply(&EnvEvent::Received {
        bytes: 5_500_000,
        total: 22_000_000,
    });
    assert_eq!(sheet.bar(), Bar::At(0.25));
    // the words around the numbers are the language's
    let line = sheet.step_line();
    assert!(line.contains('5') && line.contains("22"), "{line}");
    // more of the same step keeps the count
    sheet.apply(&step(0.08, EnvStep::DownloadingInstaller));
    assert_eq!(sheet.bar(), Bar::At(0.25));

    sheet.apply(&step(0.25, EnvStep::InstallingPackages));
    assert_eq!(sheet.bar(), Bar::Moving);
    assert!(!sheet.step_line().contains("22"));
    sheet.apply(&EnvEvent::Silent(true));
    assert_eq!(sheet.bar(), Bar::At(0.25));
}
