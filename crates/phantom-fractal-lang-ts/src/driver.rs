//! TypeScript directory pruning (Q11).

use std::path::Path;

const PRUNE_DIRS: &[&str] = &[
    "node_modules",
    "dist",
    "build",
    ".next",
    ".turbo",
    ".astro",
    "coverage",
    ".svelte-kit",
    ".parcel-cache",
    ".vite",
];

pub fn is_ts_dir_pruned(parent: &Path, name: &str, depth: usize) -> bool {
    PRUNE_DIRS.contains(&name) && has_package_json_ancestor(parent, depth)
}

fn has_package_json_ancestor(parent: &Path, depth: usize) -> bool {
    let mut cur = Some(parent);
    for _ in 0..depth {
        let Some(dir) = cur else {
            break;
        };
        if dir.join("package.json").is_file() {
            return true;
        }
        cur = dir.parent();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn prunes_node_modules_only_under_package_json() {
        let dir = tempdir().unwrap();
        let pkg = dir.path().join("pkg");
        fs::create_dir_all(pkg.join("node_modules")).unwrap();
        fs::write(pkg.join("package.json"), r#"{"name":"x"}"#).unwrap();
        assert!(is_ts_dir_pruned(&pkg, "node_modules", 1));
        assert!(!is_ts_dir_pruned(dir.path(), "node_modules", 1));
    }
}
