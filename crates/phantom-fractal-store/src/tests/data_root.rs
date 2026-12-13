//! `data_root` and `set_data_root`: one data directory per process.
//!
//! The override is process-wide, so this test runs in the library's own
//! unit-test binary and only asserts shapes that the other tests in that
//! binary do not depend on (they build index paths, never open them here).

#[test]
fn the_override_wins_once_and_names_the_index_path() {
    let base = std::env::temp_dir().join(format!("phantom-data-root-{}", std::process::id()));
    std::fs::create_dir_all(&base).expect("create temp data root");
    assert!(crate::set_data_root(&base), "the first call sets it");
    assert_eq!(crate::data_root(), base);
    assert_eq!(crate::data_root(), base, "a second read is the same root");
    assert!(
        !crate::set_data_root(std::path::Path::new("/elsewhere")),
        "a later call changes nothing"
    );
    assert_eq!(crate::data_root(), base, "the first root still wins");
    let database = crate::index_database_path(std::path::Path::new("/some/repo"));
    assert!(database.starts_with(&base), "{database:?}");
    assert!(database.ends_with("graph.db"), "{database:?}");
    let _ = std::fs::remove_dir_all(&base);
}
