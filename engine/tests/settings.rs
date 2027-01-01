use engine::settings::{MeasurementUnit, PartsLayout, PrinterType, Settings};
use std::path::PathBuf;

fn tmp_dir() -> PathBuf {
    let d = std::env::temp_dir().join(format!("cad-settings-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn json_uses_upstream_key_names() {
    let mut s = Settings {
        printer_model: Some("Bambu Lab P1S".into()),
        ..Default::default()
    };
    s.recent_projects.push("/tmp/p1".into());
    let json = serde_json::to_string(&s).unwrap();
    for key in [
        "defaultProjectLocation",
        "agentEngine",
        "claudePath",
        "codexPath",
        "claudeModel",
        "codexModel",
        "claudeEffort",
        "restrictedBash",
        "streamingOutput",
        "isolatesClaude",
        "measurementUnit",
        "printerType",
        "printerModel",
        "hasCompletedSetup",
        "defaultLayout",
        "recentProjects",
        "partsLayout",
        "partsCollapsed",
        "parametersCollapsed",
    ] {
        assert!(json.contains(&format!("\"{key}\"")), "missing key {key}");
    }
    assert!(
        json.contains("\"millimeters\""),
        "units store upstream rawValues"
    );
    assert!(json.contains("\"exploded\""));
    let back: Settings = serde_json::from_str(&json).unwrap();
    assert_eq!(back.printer_model.as_deref(), Some("Bambu Lab P1S"));
}

#[test]
fn load_tolerates_unknown_and_invalid_values() {
    let d = tmp_dir();
    let p = d.join("settings.json");
    std::fs::write(
        &p,
        "{\"agentEngine\":\"codex\",\"measurementUnit\":\"furlongs\",\"futureKey\":42}",
    )
    .unwrap();
    let s = Settings::load(&p).unwrap();
    assert_eq!(s.agent_engine, "codex");
    assert_eq!(
        s.measurement_unit,
        MeasurementUnit::Millimeters,
        "unknown enum falls back, load never fails"
    );
    // upstream reads every key with ?? default: unknown enum rawValues and
    // non-string values (null) fall back per key instead of failing the load
    std::fs::write(
        &p,
        "{\"printerType\":\"resinXL\",\"partsLayout\":\"diagonal\",\"measurementUnit\":null}",
    )
    .unwrap();
    let s = Settings::load(&p).unwrap();
    assert_eq!(
        s.printer_type,
        PrinterType::Fdm,
        "unknown printerType -> default"
    );
    assert_eq!(
        s.parts_layout,
        PartsLayout::Exploded,
        "unknown partsLayout -> default"
    );
    assert_eq!(
        s.measurement_unit,
        MeasurementUnit::Millimeters,
        "null -> default"
    );
    assert!(Settings::load(&d.join("absent.json")).unwrap().agent_engine == "claude");
}

#[test]
fn units_convert_like_upstream() {
    assert_eq!(MeasurementUnit::Millimeters.mm_per_unit(), 1.0);
    assert_eq!(MeasurementUnit::Centimeters.mm_per_unit(), 10.0);
    assert_eq!(MeasurementUnit::Meters.mm_per_unit(), 1000.0);
    assert!((MeasurementUnit::Inches.mm_per_unit() - 25.4).abs() < f64::EPSILON);
    assert_eq!(MeasurementUnit::Millimeters.fraction_digits(), 1);
    assert_eq!(MeasurementUnit::Centimeters.fraction_digits(), 2);
    assert_eq!(MeasurementUnit::Inches.fraction_digits(), 2);
    assert_eq!(
        MeasurementUnit::Millimeters.prompt_name(),
        "millimeters (mm)"
    );
}

// ─── agent-engine readers ───────────────────────────────────────────────────
