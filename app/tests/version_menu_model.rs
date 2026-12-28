//! version menu model tests: the pure entry projection the toolbar
//! menu renders — prompt summaries, newest-first order, the current
//! checkmark, and the subtitle's relative + abbreviated date formatting.

use app::version_menu::{abbreviated, menu_entries};
use engine::project::versions::ProjectVersion;
use time::OffsetDateTime;

#[test]
fn entries_are_newest_first_with_current_marked() {
    let vs = (1..=3)
        .map(|n| ProjectVersion {
            number: n,
            created_at: OffsetDateTime::now_utc(),
            prompt: format!("p{n}"),
            session_id: None,
        })
        .collect::<Vec<_>>();
    let entries = menu_entries(&vs, Some(2), &Default::default());
    assert_eq!(
        entries.iter().map(|e| e.number).collect::<Vec<_>>(),
        [3, 2, 1]
    );
    assert!(entries[1].is_current && !entries[0].is_current);
}

/// `abbreviated` shows the wall-clock time of the machine's zone: its
/// hour and minute agree with the system's own conversion of the instant.
#[test]
fn abbreviated_converts_to_the_system_time_zone() {
    use chrono::TimeZone;
    let at = OffsetDateTime::parse(
        "2026-10-13T15:24:00Z",
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap();
    let local = chrono::Local.timestamp_opt(at.unix_timestamp(), 0).unwrap();
    let clock = local.format("%-I:%M %p").to_string();
    assert!(
        abbreviated(at).ends_with(&format!("at {clock}")),
        "{} should end with {clock}",
        abbreviated(at)
    );
}
