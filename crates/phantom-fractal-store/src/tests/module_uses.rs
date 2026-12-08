//! The TypeScript import read: every value `use` row of a `ts` file, with
//! the other indexed file its `import` edge resolved to.

use super::{TempDb, assert_outside_workspace};
use crate::{ModuleUse, Store};

fn module_use(scope: &str, alias: Option<&str>, target: Option<&str>) -> ModuleUse {
    ModuleUse {
        file: "src/a.ts".to_owned(),
        target: target.map(str::to_owned),
        alias: alias.map(str::to_owned),
        scope: scope.to_owned(),
        glob: false,
    }
}

/// Three files (two `ts`, one `rust`), two modules, one symbol, and one
/// `use` row of each shape, three of them with an `import` edge.
fn seed(conn: &rusqlite::Connection) {
    conn.execute_batch(
        "INSERT INTO files(id, path, lang, blake3, size, mtime_ns, parse_status) VALUES
             (1, 'src/a.ts', 'ts', x'00', 0, 0, 'ok'),
             (2, 'src/u.ts', 'ts', x'00', 0, 0, 'ok'),
             (3, 'src/lib.rs', 'rust', x'00', 0, 0, 'ok');
         INSERT INTO packages(id, name, manifest_path) VALUES (1, 'p', 'package.json');
         INSERT INTO targets(id, package_id, kind, name, root_file) VALUES (1, 1, 'lib', 'p', 'src/a.ts');
         INSERT INTO modules(id, target_id, path, file_id) VALUES (1, 1, 'a', 1), (2, 1, 'u', 2);
         INSERT INTO symbols(id, file_id, kind, name, qual_name, stable_key, visibility)
             VALUES (10, 2, 'function', 'run', 'run', 'k10', 'public');
         INSERT INTO refs(id, file_id, kind, text, last_segment, scope, alias, glob) VALUES
             (100, 1, 'use', './u', 'u', '__namespace__', 'ns', 0),
             (101, 1, 'use', './u', 'u', 'run', 'run', 0),
             (102, 1, 'use', './v', 'v', '', NULL, 1),
             (103, 1, 'use', 'outside', 'outside', '', NULL, 0),
             (104, 1, 'use', './t', 't', '__type__', 'T', 0),
             (105, 3, 'use', 'crate::x', 'x', '', NULL, 0),
             (106, 1, 'call', 'run', 'run', '', NULL, 0);
         INSERT INTO edges(kind, src_kind, src_id, dst_kind, dst_id, reason, ref_id) VALUES
             ('import', 'module', 1, 'module', 2, 'use-alias', 100),
             ('import', 'module', 1, 'symbol', 10, 'use-alias', 101),
             ('import', 'module', 1, 'module', 1, 'path-exact', 102);",
    )
    .expect("rows");
}

#[test]
fn ts_module_uses_resolve_targets_and_skip_type_rust_and_call_rows() {
    let db = TempDb::new("module-uses");
    assert_outside_workspace(db.path());
    let store = Store::open(db.path()).expect("open");
    assert_eq!(store.ts_module_uses().expect("empty"), []);
    seed(&rusqlite::Connection::open(db.path()).expect("sqlite"));
    assert_eq!(
        store.ts_module_uses().expect("uses"),
        [
            module_use("__namespace__", Some("ns"), Some("src/u.ts")),
            module_use("run", Some("run"), Some("src/u.ts")),
            ModuleUse {
                glob: true,
                ..module_use("", None, None)
            },
            module_use("", None, None),
        ]
    );
}
