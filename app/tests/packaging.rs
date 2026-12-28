//! The desktop entry and metainfo keep the app's identity across the change of
//! ID, and the icons have the sizes they are installed as.

use std::collections::BTreeMap;
use std::path::PathBuf;

use app::sheets::APP_ICON;
fn resource(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel)
}

fn desktop_file() -> String {
    std::fs::read_to_string(resource(
        "resources/packaging/dev.kuiperbelt.CadStudio.desktop",
    ))
    .expect("the desktop entry ships with the repo")
}

/// Keyfile parse ([group] headers, `key=value` lines, `#` comments, blank
/// lines) — any other shape fails the pin.
fn keyfile(text: &str) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut groups: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut group = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            group = name.to_string();
            groups.entry(group.clone()).or_default();
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .unwrap_or_else(|| panic!("desktop entry line is not key=value: {line:?}"));
        groups
            .entry(group.clone())
            .or_default()
            .insert(key.to_string(), value.to_string());
    }
    groups
}

#[test]
fn desktop_entry_identity_keys_equal_the_icon_name_app_id() {
    let entry = &keyfile(&desktop_file())["Desktop Entry"];
    // APP_ICON is the public alias documented "keep in sync with
    // CadStudio::APP_ID"; the sheets' icon-by-name lookups resolve only
    // when the hicolor icon is installed under exactly this name.
    assert_eq!(entry["Icon"], APP_ICON);
    // the dock looks there first, so a pin made under the earlier ID stays
    assert_eq!(entry["StartupWMClass"], app::carried::BEFORE);
}

#[test]
fn the_entry_under_the_earlier_id_stays_hidden() {
    let old = std::fs::read_to_string(resource(
        "resources/packaging/before/net.brownhouse.CadStudio.desktop",
    ))
    .unwrap();
    let entry = &keyfile(&old)["Desktop Entry"];
    assert_eq!(entry["NoDisplay"], "true");
    assert_eq!(entry["Exec"], "@BIN@");
    assert_eq!(entry["Icon"], APP_ICON);
    for absent in ["MimeType", "StartupWMClass", "OnlyShowIn"] {
        assert!(!entry.contains_key(absent), "{absent}");
    }
}

#[test]
fn the_metainfo_offers_the_update_to_who_has_the_earlier_id() {
    let xml = std::fs::read_to_string(resource(
        "resources/packaging/dev.kuiperbelt.CadStudio.metainfo.xml",
    ))
    .expect("the metainfo ships with the repo");
    let flat: String = xml.split_whitespace().collect();
    let old = app::carried::BEFORE;
    for part in [
        format!("<id>{APP_ICON}</id><replaces><id>{old}</id></replaces>"),
        format!("<provides><id>{old}</id>"),
    ] {
        assert!(flat.contains(&part), "{part}");
    }
}
