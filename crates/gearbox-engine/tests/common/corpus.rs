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

/// How many descriptions -- `gear.gdl` files -- the corpus at `root` holds.
///
/// Counted here, apart from the engine, so a test can hold the catalogue to the
/// files on disk without pinning a number gears-rust changes whenever it adds a
/// gear: a description that fails to project, or a gear lost between discovery
/// and the catalogue, makes the two disagree, and a new gear moves both.
///
/// The walk mirrors `discover` in `src/catalogue.rs`, whose rules are private to
/// the engine: links are not followed, and below the root every directory named
/// `.*`, `target` or `node_modules` is pruned (`is_pruned` and `SKIP_DIRS`
/// there). Change the two together. A directory the walk cannot read panics:
/// discovery reports one as an error, and a count that skipped it would agree
/// with a catalogue missing the gears inside.
#[allow(
    dead_code,
    reason = "only the tests that check the catalogue against the files use it"
)]
#[must_use]
pub fn descriptions(root: &Path) -> usize {
    const SKIP_DIRS: &[&str] = &["target", "node_modules"];

    walkdir::WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| {
            !(entry.depth() > 0
                && entry.file_type().is_dir()
                && entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with('.') || SKIP_DIRS.contains(&name)))
        })
        .map(|entry| {
            entry.unwrap_or_else(|error| panic!("walking the corpus for descriptions: {error}"))
        })
        .filter(|entry| {
            entry.file_type().is_file() && entry.file_name() == gearbox_engine::catalogue::GEAR_FILE
        })
        .count()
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
