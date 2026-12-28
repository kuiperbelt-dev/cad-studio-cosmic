//! Fixtures the render unit tests share.

use engine::parsing::stl::parse_stl;
use engine::parsing::threemf::parse_3mf;

pub(crate) fn fixture(rel: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fixtures/golden")
        .join(rel)
}

pub(crate) fn golden_stl_parts() -> Vec<engine::parsing::Part> {
    let bytes = std::fs::read(fixture("model.stl"))
        .unwrap_or_else(|e| panic!("read fixture model.stl: {e}"));
    vec![parse_stl(&bytes).expect("golden model.stl parses")]
}

pub(crate) fn golden_3mf_parts() -> Vec<engine::parsing::Part> {
    let bytes = std::fs::read(fixture("model.3mf"))
        .unwrap_or_else(|e| panic!("read fixture model.3mf: {e}"));
    parse_3mf(&bytes).expect("golden model.3mf parses: 2 parts x 12 triangles")
}
