//! The real source corpus, shared by integration-test binaries.
use std::path::{Path, PathBuf};

/// Returns the explicit or discovered checkout, refusing to skip a required corpus.
#[must_use]
pub fn root() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("GEARBOX_CORPUS_ROOT") {
        let path = PathBuf::from(path)
            .canonicalize()
            .unwrap_or_else(|error| panic!("GEARBOX_CORPUS_ROOT: {error}"));
        assert!(
            path.join("gears").is_dir(),
            "GEARBOX_CORPUS_ROOT must name a gears-rust checkout containing gears/"
        );
        return Some(path);
    }
    let found = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .map(|dir| dir.join("gears-rust"))
        .find(|candidate| candidate.join("gears").is_dir())
        .map(|candidate| {
            candidate
                .canonicalize()
                .unwrap_or_else(|error| panic!("gears-rust corpus: {error}"))
        });
    assert!(
        found.is_some() || std::env::var_os("GEARBOX_CORPUS_REQUIRED").is_none(),
        "GEARBOX_CORPUS_REQUIRED is set but no gears-rust checkout was found; set GEARBOX_CORPUS_ROOT"
    );
    found
}

/// Whether a diagnostic is one gears-rust itself reports at the pinned commit
/// (`GEARS_RUST_REF` in `.github/workflows/ci.yml`), and is for it to fix.
///
/// Each is a description that drifted from its code, which is exactly what
/// these checks exist to say; the tests that assert the whole tree is clean
/// ignore these and nothing else. Drop a line once gears-rust no longer
/// reports it -- bumping the pin is when to look.
#[allow(
    dead_code,
    reason = "only the tests that read the whole tree's diagnostics use it"
)]
#[must_use]
pub fn known_in_corpus(diagnostic: &gearbox_ir::Diagnostic) -> bool {
    use gearbox_ir::DiagnosticCode as Code;

    let message = diagnostic.message.as_str();
    match diagnostic.code {
        // cluster names a unit chart it does not ship.
        Code::GdlUnitChartMissing => message.starts_with("`cluster`"),
        // construct's `deps` mirror lacks the graph-storage its code links.
        Code::ValidateDependencyMismatch => message.starts_with("gear `construct` "),
        // event-broker consumes the types registry's contract in code, and its
        // description does not say so.
        Code::ValidateConsumerWiringMismatch => message.starts_with("gear `event-broker` "),
        _ => false,
    }
}
