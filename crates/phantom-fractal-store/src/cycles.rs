//! Read-only edge and label reads for `cycles` (SPEC-w22 G1a).
//!
//! Two projections, both from `edges`:
//!
//! - **imports** is module to module. An edge whose destination is a symbol
//!   is projected to the module that symbol lives in (`symbols.module_id`),
//!   because the question is which module depends on which. Inline modules
//!   keep their own `modules.id`, so `crate::a` and `crate::a::b` stay two
//!   nodes even in one file. `impl` and `embeds` edges are a different
//!   `kind` and never enter it. A self-edge, where the projected source and
//!   destination are the same module, is dropped; nothing else is.
//! - **calls** is symbol to symbol, filtered by confidence and optionally
//!   to non-test symbols at both ends.
//!
//! Every query binds its values; none interpolates user text.

use crate::StoreError;

/// One import edge, already projected to modules.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModuleEdge {
    pub src_module: i64,
    pub dst_module: i64,
    pub confidence: f64,
}

/// One module and the path that names it (`crate::a::b`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleLabel {
    pub id: i64,
    pub path: String,
}

/// One call edge with both ends' display names, each `path::qual_name`
/// so two same-named symbols in different files stay two nodes.
#[derive(Debug, Clone, PartialEq)]
pub struct CallEdge {
    pub src_id: i64,
    pub dst_id: i64,
    pub confidence: f64,
    pub src_name: String,
    pub dst_name: String,
}

/// `path::qual_name`, the name `callers` prints.
fn qualified(path: String, name: String) -> String {
    format!("{path}::{name}")
}

impl crate::Store {
    /// Every `kind = 'import'` edge, source module to destination module,
    /// with self-edges and unresolvable destinations dropped.
    pub fn import_module_edges(&self) -> Result<Vec<ModuleEdge>, StoreError> {
        let mut statement = self.conn.prepare(
            "SELECT e.src_id,
                    CASE e.dst_kind WHEN 'module' THEN e.dst_id ELSE s.module_id END,
                    e.confidence
             FROM edges e
             LEFT JOIN symbols s ON e.dst_kind = 'symbol' AND s.id = e.dst_id
             WHERE e.kind = 'import' AND e.src_kind = 'module'",
        )?;
        let queried = statement.query([]);
        #[cfg(test)]
        let queried = crate::fault::tick(queried);
        let mut rows = queried?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let src: i64 = row.get(0)?;
            let Some(dst) = row.get::<_, Option<i64>>(1)? else {
                continue;
            };
            if dst == src {
                continue;
            }
            out.push(ModuleEdge {
                src_module: src,
                dst_module: dst,
                confidence: row.get(2)?,
            });
        }
        Ok(out)
    }

    /// Every module with the path that names it, ordered by path then id.
    pub fn module_labels(&self) -> Result<Vec<ModuleLabel>, StoreError> {
        let mut statement = self
            .conn
            .prepare("SELECT id, path FROM modules ORDER BY path, id")?;
        let queried = statement.query([]);
        #[cfg(test)]
        let queried = crate::fault::tick(queried);
        let mut rows = queried?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            out.push(ModuleLabel {
                id: row.get(0)?,
                path: row.get(1)?,
            });
        }
        Ok(out)
    }

    /// Every `kind = 'call'` edge at or above `min_confidence`, with both
    /// ends' names, ordered by source name then destination name.
    ///
    /// `exclude_tests` drops an edge when either end is a test symbol, so a
    /// cycle that only exists through a test does not appear.
    pub fn call_edges(
        &self,
        min_confidence: f64,
        exclude_tests: bool,
    ) -> Result<Vec<CallEdge>, StoreError> {
        let test_clause = if exclude_tests {
            " AND s1.is_test = 0 AND s2.is_test = 0"
        } else {
            ""
        };
        let sql = format!(
            "SELECT e.src_id, e.dst_id, e.confidence, f1.path, s1.qual_name, f2.path, s2.qual_name
             FROM edges e
             JOIN symbols s1 ON e.src_kind = 'symbol' AND s1.id = e.src_id
             JOIN files f1 ON f1.id = s1.file_id
             JOIN symbols s2 ON e.dst_kind = 'symbol' AND s2.id = e.dst_id
             JOIN files f2 ON f2.id = s2.file_id
             WHERE e.kind = 'call' AND e.confidence >= ?1{test_clause}
             ORDER BY f1.path, s1.qual_name, f2.path, s2.qual_name, e.src_id, e.dst_id"
        );
        let mut statement = self.conn.prepare(&sql)?;
        let queried = statement.query([min_confidence]);
        #[cfg(test)]
        let queried = crate::fault::tick(queried);
        let mut rows = queried?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            out.push(CallEdge {
                src_id: row.get(0)?,
                dst_id: row.get(1)?,
                confidence: row.get(2)?,
                src_name: qualified(row.get(3)?, row.get(4)?),
                dst_name: qualified(row.get(5)?, row.get(6)?),
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_rows_carry_their_ends() {
        let edge = ModuleEdge {
            src_module: 1,
            dst_module: 2,
            confidence: 0.5,
        };
        assert_eq!(edge.src_module, 1);
        let label = ModuleLabel {
            id: 1,
            path: "crate::a".to_owned(),
        };
        assert_eq!(label.path, "crate::a");
        let call = CallEdge {
            src_id: 1,
            dst_id: 2,
            confidence: 1.0,
            src_name: "a.rs::a".to_owned(),
            dst_name: "b.rs::b".to_owned(),
        };
        assert_eq!(call.src_name, "a.rs::a");
        assert_eq!(qualified("a.rs".to_owned(), "a".to_owned()), "a.rs::a");
        assert_eq!((call.src_id, call.dst_id), (1, 2));
    }
}
