//! The TypeScript import read a computed member call is checked against:
//! every `use` row of a `ts` file that is not type-only, with the indexed
//! file its `import` edge resolved to. It writes nothing.

use crate::StoreError;
use crate::fetch::collect_rows;

/// One TypeScript import or re-export that binds a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleUse {
    /// The importing file, relative to the indexed tree.
    pub file: String,
    /// The other indexed file the `import` edge resolved to, or none when
    /// it resolved to no other indexed file (an outside package, say).
    pub target: Option<String>,
    /// The local name the import binds, if it binds one.
    pub alias: Option<String>,
    /// `__namespace__` for `import * as`, the exported name for a named
    /// binding, `__default__` for a default one, and empty for a
    /// side-effect, `export *`, `import()` or `require()` of a literal path.
    pub scope: String,
    /// An `export *` or `export * as` re-export.
    pub glob: bool,
}

const MODULE_USES_SQL: &str = "SELECT f.path, r.alias, r.scope, r.glob,
        CASE WHEN tf.id = r.file_id THEN NULL ELSE tf.path END
 FROM refs r
 JOIN files f ON f.id = r.file_id
 LEFT JOIN edges e ON e.ref_id = r.id AND e.kind = 'import'
 LEFT JOIN modules m ON e.dst_kind = 'module' AND m.id = e.dst_id
 LEFT JOIN symbols s ON e.dst_kind = 'symbol' AND s.id = e.dst_id
 LEFT JOIN files tf ON tf.id = COALESCE(m.file_id, s.file_id)
 WHERE r.kind = 'use' AND f.lang = 'ts' AND r.scope <> '__type__'
 ORDER BY r.id";

impl crate::Store {
    /// Every TypeScript import or re-export that is not type-only, in row
    /// order. A store with none answers an empty list.
    ///
    /// # Errors
    ///
    /// A failed SQLite read.
    pub fn ts_module_uses(&self) -> Result<Vec<ModuleUse>, StoreError> {
        let mut statement = self.conn.prepare(MODULE_USES_SQL)?;
        let mut rows = statement.query([])?;
        collect_rows(&mut rows, |row| {
            Ok(ModuleUse {
                file: row.get(0)?,
                alias: row.get(1)?,
                scope: row.get(2)?,
                glob: row.get::<_, i64>(3)? != 0,
                target: row.get(4)?,
            })
        })
    }
}
