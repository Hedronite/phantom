//! Read-only edge and label reads for `cycles` (SPEC-w22 G1a).
//!
//! Two projections, both from `edges`:
//!
//! - **imports** is module to module. A destination that is a symbol is
//!   projected to the module the symbol lives in (`symbols.module_id`),
//!   because the question is which module depends on which. Inline modules
//!   keep their own `modules.id`, so `crate::a` and `crate::a::b` stay two
//!   nodes even when one file holds both. `impl` and `embeds` are different
//!   `kind`s and never enter it. A self-edge, where the projected source and
//!   destination are the same module, is dropped; nothing else is.
//! - **calls** is symbol to symbol, filtered by confidence and optionally to
//!   non-test symbols at both ends.
//!
//! Every row carries the stored `id` of each end and callers key their graph
//! by that id. A display name is for the printed reply only: two crates in
//! one workspace both name a module `crate`, so a name is not an identity
//! and must never merge two nodes.
//!
//! Every query binds its values; none interpolates user text.

use crate::StoreError;

/// One import edge, already projected to modules and keyed by `modules.id`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModuleEdge {
    /// The source module's `modules.id`.
    pub src_module: i64,
    /// The destination module's `modules.id`.
    pub dst_module: i64,
    /// How sure the resolver was of the import.
    pub confidence: f64,
}

/// One module: the id that identifies it, the path that names it inside its
/// own target (`crate::a::b`), and the package and target that scope the
/// path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleLabel {
    /// The module's `modules.id`, the only identity a graph may key by.
    pub id: i64,
    /// The module path as the resolver wrote it, such as `crate::a::b`.
    pub path: String,
    /// The package name the module's target belongs to.
    pub package: String,
    /// The target's `targets.id`, which tells two targets of one package
    /// apart when both hold a module at the same path.
    pub target: i64,
}

/// One call edge with both ends' ids and display names. The names are
/// `path::qual_name`; the ids are what a graph keys by.
#[derive(Debug, Clone, PartialEq)]
pub struct CallEdge {
    /// The calling symbol's `symbols.id`.
    pub src_id: i64,
    /// The called symbol's `symbols.id`.
    pub dst_id: i64,
    /// The edge's resolved confidence.
    pub confidence: f64,
    /// The call site's `path::qual_name`.
    pub src_name: String,
    /// The callee's `path::qual_name`.
    pub dst_name: String,
}

/// Which symbols a call graph keeps.
///
/// Non-exhaustive so a later filter is a new variant, not a break.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestFilter {
    /// Keep an edge when either end is a test.
    KeepTests,
    /// Drop an edge when either end is a test.
    ExcludeTests,
}

impl TestFilter {
    /// The SQL fragment this filter adds to the call query.
    fn clause(self) -> &'static str {
        match self {
            Self::ExcludeTests => " AND s1.is_test = 0 AND s2.is_test = 0",
            Self::KeepTests => "",
        }
    }
}

/// `path::qual_name`, the name `callers` prints.
fn qualified(path: &str, name: &str) -> String {
    format!("{path}::{name}")
}

impl crate::Store {
    /// Every `kind = 'import'` edge, source module to destination module,
    /// with self-edges and destinations that are neither a module nor a
    /// symbol dropped.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] when the database is unreadable.
    pub fn import_module_edges(&self) -> Result<Vec<ModuleEdge>, StoreError> {
        let mut statement = self.conn.prepare(
            "SELECT e.src_id,
                    CASE e.dst_kind WHEN 'module' THEN e.dst_id ELSE s.module_id END,
                    e.confidence
             FROM edges e
             LEFT JOIN symbols s ON e.dst_kind = 'symbol' AND s.id = e.dst_id
             WHERE e.kind = 'import' AND e.src_kind = 'module'",
        )?;
        let queried = statement.query_map([], import_edge_from_row);
        #[cfg(test)]
        let queried = crate::fault::tick(queried);
        let mut out = Vec::new();
        for row in queried? {
            let Some(edge) = row? else {
                continue;
            };
            out.push(edge);
        }
        Ok(out)
    }

    /// Every module with its id, its path, and the package and target that
    /// scope the path, ordered by package, target, path, then id.
    ///
    /// A path is unique only inside its target, so a workspace of several
    /// crates has one `crate` module per crate. Callers key by id and use
    /// this context only to build a display name that tells two such
    /// modules apart.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] when the database is unreadable.
    pub fn module_labels(&self) -> Result<Vec<ModuleLabel>, StoreError> {
        let mut statement = self.conn.prepare(
            "SELECT m.id, m.path, p.name, m.target_id
             FROM modules m
             JOIN targets t ON t.id = m.target_id
             JOIN packages p ON p.id = t.package_id
             ORDER BY p.name, m.target_id, m.path, m.id",
        )?;
        let queried = statement.query_map([], |row| {
            Ok(ModuleLabel {
                id: row.get(0)?,
                path: row.get(1)?,
                package: row.get(2)?,
                target: row.get(3)?,
            })
        });
        #[cfg(test)]
        let queried = crate::fault::tick(queried);
        Ok(queried?.collect::<Result<Vec<_>, _>>()?)
    }

    /// Every `kind = 'call'` edge at or above `min_confidence`, with both
    /// ends' ids and names, ordered by source name then destination name.
    ///
    /// [`TestFilter::ExcludeTests`] drops an edge whose source or
    /// destination is a test symbol, so a cycle that only exists through a
    /// test does not appear.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] when the database is unreadable.
    pub fn call_edges(
        &self,
        min_confidence: f64,
        tests: TestFilter,
    ) -> Result<Vec<CallEdge>, StoreError> {
        let sql = format!(
            "SELECT e.src_id, e.dst_id, e.confidence, f1.path, s1.qual_name, f2.path, s2.qual_name
             FROM edges e
             JOIN symbols s1 ON e.src_kind = 'symbol' AND s1.id = e.src_id
             JOIN files f1 ON f1.id = s1.file_id
             JOIN symbols s2 ON e.dst_kind = 'symbol' AND s2.id = e.dst_id
             JOIN files f2 ON f2.id = s2.file_id
             WHERE e.kind = 'call' AND e.confidence >= ?1{}
             ORDER BY f1.path, s1.qual_name, f2.path, s2.qual_name, e.src_id, e.dst_id",
            tests.clause()
        );
        let mut statement = self.conn.prepare(&sql)?;
        let queried = statement.query_map([min_confidence], call_edge_from_row);
        #[cfg(test)]
        let queried = crate::fault::tick(queried);
        Ok(queried?.collect::<Result<Vec<_>, _>>()?)
    }
}

/// One import row, or nothing when its destination resolves to no module.
fn import_edge_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Option<ModuleEdge>> {
    let src_module: i64 = row.get(0)?;
    let destination: Option<i64> = row.get(1)?;
    let confidence: f64 = row.get(2)?;
    let Some(dst_module) = destination else {
        return Ok(None);
    };
    if dst_module == src_module {
        return Ok(None);
    }
    Ok(Some(ModuleEdge {
        src_module,
        dst_module,
        confidence,
    }))
}

/// One call row, named at both ends.
fn call_edge_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CallEdge> {
    let (src_id, dst_id, confidence) = call_edge_ends(row)?;
    let src: (String, String) = (row.get(3)?, row.get(4)?);
    let dst: (String, String) = (row.get(5)?, row.get(6)?);
    Ok(CallEdge {
        src_id,
        dst_id,
        confidence,
        src_name: qualified(&src.0, &src.1),
        dst_name: qualified(&dst.0, &dst.1),
    })
}

/// A call row's ids and confidence.
fn call_edge_ends(row: &rusqlite::Row<'_>) -> rusqlite::Result<(i64, i64, f64)> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
}
