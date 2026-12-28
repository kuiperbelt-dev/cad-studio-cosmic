use engine::agent::stream_event::{StreamEvent, parse_line};
use std::path::PathBuf;

fn fixture(p: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fixtures/fake-agent")
        .join(p)
}

#[test]
fn corpus_02_decodes_line_by_line() {
    let lines = std::fs::read_to_string(fixture("02-minimal-session.jsonl")).unwrap();
    let mut n = 0;
    for line in lines.lines().filter(|l| !l.trim().is_empty()) {
        let ev = parse_line(line).unwrap_or_else(|| panic!("line failed: {line}"));
        n += 1;
        let _ = ev; // every line decodes to SOME variant
    }
    assert_eq!(n, 19);
    // terminal line is a result with is_error false
    let last = lines
        .lines()
        .filter(|l| !l.trim().is_empty())
        .last()
        .unwrap();
    match parse_line(last).unwrap() {
        StreamEvent::Result(r) => {
            assert!(!r.is_error);
            assert_eq!(r.result, "pong");
        }
        other => panic!("last line is a result, got {other:?}"),
    }
}

#[test]
fn unknown_types_and_subtypes_never_error() {
    for line in std::fs::read_to_string(fixture("scenarios/unknown-events.jsonl"))
        .unwrap()
        .lines()
    {
        if line.trim().is_empty() {
            continue;
        }
        let ev = parse_line(line).unwrap_or_else(|| panic!("rejected: {line}"));
        let _ = ev;
    }
    assert!(
        matches!(parse_line(r#"{"type":"future_event","x":1}"#).unwrap(), StreamEvent::Unknown(t) if t == "future_event")
    );
    assert!(matches!(
        parse_line(r#"{"type":"system","subtype":"brand_new","session_id":"s"}"#).unwrap(),
        StreamEvent::System(s) if matches!(s.kind, engine::agent::stream_event::SystemKind::Other(ref k) if k == "brand_new")
    ));
}
