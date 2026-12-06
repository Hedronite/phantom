//! SQL-capped reads for `fract facts` (SPEC-w19 G3a).

use crate::StoreError;
use crate::fetch::collect_rows;

/// Filters shared by every facts query.
#[derive(Debug, Clone, Default)]
pub struct FactsFilter {
    pub lang: Option<String>,
    pub path_prefix: Option<String>,
    /// Stored visibility strings (`public`, `crate`, `private`, …).
    pub visibility: Option<Vec<String>>,
}

/// One page of item rows.
#[derive(Debug, Clone)]
pub struct FactsItemRow {
    pub id: i64,
    pub kind: String,
    pub name: String,
    pub path: String,
    pub lang: String,
    pub line: Option<i64>,
    pub visibility: String,
    pub signature: Option<String>,
    pub doc_summary: Option<String>,
}

/// One page of import (`use`) rows.
#[derive(Debug, Clone)]
pub struct FactsImportRow {
    pub id: i64,
    pub path: String,
    pub lang: String,
    pub line: Option<i64>,
    pub text: String,
    pub alias: Option<String>,
    pub glob: bool,
    pub visibility: String,
    pub scope: String,
}

/// One resolved call edge.
#[derive(Debug, Clone)]
pub struct FactsCallRow {
    pub id: i64,
    pub src_id: i64,
    pub dst_id: i64,
    pub path: Option<String>,
    pub line: Option<i64>,
    pub confidence: f64,
    pub reason: String,
}

/// One resolved import edge.
#[derive(Debug, Clone)]
pub struct FactsImportEdgeRow {
    pub id: i64,
    pub src_kind: String,
    pub src_id: i64,
    pub dst_kind: String,
    pub dst_id: i64,
    pub path: Option<String>,
    pub confidence: f64,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FactsSummaryCounts {
    pub items: u64,
    pub imports: u64,
    pub calls: u64,
    pub import_edges: u64,
}

#[derive(Debug, Clone)]
pub struct FactsPage<T> {
    pub rows: Vec<T>,
    pub truncated: bool,
}

struct FilterSql {
    clause: String,
    params: Vec<rusqlite::types::Value>,
}

/// Escape `%`, `_`, and `\` for a SQLite `LIKE` pattern with `ESCAPE '\\'`.
fn escape_sql_like_literal(prefix: &str) -> String {
    let mut escaped = String::with_capacity(prefix.len() + 4);
    for ch in prefix.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

fn path_prefix_like_pattern(prefix: &str) -> String {
    format!("{}/%", escape_sql_like_literal(prefix))
}

impl FactsFilter {
    fn push_path_prefix(&self, alias: &str, out: &mut FilterSql) {
        let Some(prefix) = &self.path_prefix else {
            return;
        };
        out.clause.push_str(&format!(
            " AND ({alias}.path = ? OR {alias}.path LIKE ? ESCAPE '\\')"
        ));
        out.params.push(prefix.clone().into());
        out.params.push(path_prefix_like_pattern(prefix).into());
    }

    fn for_files(&self, alias: &str) -> FilterSql {
        let mut out = FilterSql {
            clause: String::new(),
            params: Vec::new(),
        };
        if let Some(lang) = &self.lang {
            out.clause.push_str(&format!(" AND {alias}.lang = ?"));
            out.params.push(lang.clone().into());
        }
        self.push_path_prefix(alias, &mut out);
        out
    }

    fn for_symbols(&self) -> FilterSql {
        let mut out = self.for_files("f");
        if let Some(vis) = &self.visibility
            && !vis.is_empty()
        {
            let marks = std::iter::repeat_n("?", vis.len())
                .collect::<Vec<_>>()
                .join(", ");
            out.clause
                .push_str(&format!(" AND s.visibility IN ({marks})"));
            for value in vis {
                out.params.push(value.clone().into());
            }
        }
        out
    }

    fn for_refs(&self) -> FilterSql {
        let mut out = self.for_files("f");
        if let Some(vis) = &self.visibility
            && !vis.is_empty()
        {
            let marks = std::iter::repeat_n("?", vis.len())
                .collect::<Vec<_>>()
                .join(", ");
            out.clause
                .push_str(&format!(" AND r.visibility IN ({marks})"));
            for value in vis {
                out.params.push(value.clone().into());
            }
        }
        out
    }

    fn for_call_edges(&self) -> FilterSql {
        self.for_files("f")
    }

    fn for_import_edges(&self) -> FilterSql {
        self.for_files("sf")
    }
}

fn count_row(
    store: &crate::Store,
    sql: &str,
    params: &[rusqlite::types::Value],
) -> Result<u64, StoreError> {
    let n: i64 = store
        .conn
        .query_row(sql, rusqlite::params_from_iter(params.iter()), |row| {
            row.get(0)
        })?;
    Ok(u64::try_from(n).unwrap_or(0))
}

impl crate::Store {
    /// Filtered counts for `--kind summary`.
    pub fn facts_summary(&self, filter: &FactsFilter) -> Result<FactsSummaryCounts, StoreError> {
        let sym = filter.for_symbols();
        let items_sql = format!(
            "SELECT COUNT(*) FROM symbols s JOIN files f ON f.id = s.file_id
             WHERE s.kind <> 'method'{}",
            sym.clause
        );
        let items = count_row(self, &items_sql, &sym.params)?;

        let imp = filter.for_refs();
        let imports_sql = format!(
            "SELECT COUNT(*) FROM refs r JOIN files f ON f.id = r.file_id
             WHERE r.kind = 'use'{}",
            imp.clause
        );
        let imports = count_row(self, &imports_sql, &imp.params)?;

        let call = filter.for_call_edges();
        let calls_sql = format!(
            "SELECT COUNT(*) FROM edges e
             LEFT JOIN refs r ON r.id = e.ref_id
             LEFT JOIN files f ON f.id = r.file_id
             WHERE e.kind = 'call' AND e.src_kind = 'symbol' AND e.dst_kind = 'symbol'{}",
            call.clause
        );
        let calls = count_row(self, &calls_sql, &call.params)?;

        let edge = filter.for_import_edges();
        let edges_sql = format!(
            "SELECT COUNT(*) FROM edges e
             JOIN modules m ON e.src_kind = 'module' AND m.id = e.src_id
             JOIN files sf ON sf.id = m.file_id
             WHERE e.kind = 'import'{}",
            edge.clause
        );
        let import_edges = count_row(self, &edges_sql, &edge.params)?;

        Ok(FactsSummaryCounts {
            items,
            imports,
            calls,
            import_edges,
        })
    }

    /// Items (`symbols` except methods), ordered by path, line, id.
    pub fn facts_items(
        &self,
        filter: &FactsFilter,
        fetch: u64,
    ) -> Result<FactsPage<FactsItemRow>, StoreError> {
        let f = filter.for_symbols();
        let sql = format!(
            "SELECT s.id, s.kind, s.name, f.path, f.lang, s.start_line, s.visibility,
                    s.signature, s.doc_summary
             FROM symbols s JOIN files f ON f.id = s.file_id
             WHERE s.kind <> 'method'{}
             ORDER BY f.path, s.start_line, s.id
             LIMIT ?",
            f.clause
        );
        let mut params = f.params;
        params.push(rusqlite::types::Value::from(
            i64::try_from(fetch).unwrap_or(i64::MAX),
        ));
        let mut statement = self.conn.prepare(&sql)?;
        let queried = statement.query(rusqlite::params_from_iter(params.iter()));
        #[cfg(test)]
        let queried = crate::fault::tick(queried);
        let mut rows = queried?;
        let raw = collect_rows(&mut rows, |row| {
            Ok(FactsItemRow {
                id: row.get(0)?,
                kind: row.get(1)?,
                name: row.get(2)?,
                path: row.get(3)?,
                lang: row.get(4)?,
                line: row.get(5)?,
                visibility: row.get(6)?,
                signature: row.get(7)?,
                doc_summary: row.get(8)?,
            })
        })?;
        Ok(page(raw, fetch))
    }

    /// Syntax-exact imports (`refs.kind = 'use'`).
    pub fn facts_imports(
        &self,
        filter: &FactsFilter,
        fetch: u64,
    ) -> Result<FactsPage<FactsImportRow>, StoreError> {
        let f = filter.for_refs();
        let sql = format!(
            "SELECT r.id, f.path, f.lang, r.line, r.text, r.alias, r.glob, r.visibility, r.scope
             FROM refs r JOIN files f ON f.id = r.file_id
             WHERE r.kind = 'use'{}
             ORDER BY f.path, r.line, r.id
             LIMIT ?",
            f.clause
        );
        let mut params = f.params;
        params.push(rusqlite::types::Value::from(
            i64::try_from(fetch).unwrap_or(i64::MAX),
        ));
        let mut statement = self.conn.prepare(&sql)?;
        let queried = statement.query(rusqlite::params_from_iter(params.iter()));
        #[cfg(test)]
        let queried = crate::fault::tick(queried);
        let mut rows = queried?;
        let raw = collect_rows(&mut rows, |row| {
            Ok(FactsImportRow {
                id: row.get(0)?,
                path: row.get(1)?,
                lang: row.get(2)?,
                line: row.get(3)?,
                text: row.get(4)?,
                alias: row.get(5)?,
                glob: row.get::<_, i64>(6)? != 0,
                visibility: row.get(7)?,
                scope: row.get(8)?,
            })
        })?;
        Ok(page(raw, fetch))
    }

    /// Resolved call edges (positive presence only).
    pub fn facts_calls(
        &self,
        filter: &FactsFilter,
        fetch: u64,
    ) -> Result<FactsPage<FactsCallRow>, StoreError> {
        let f = filter.for_call_edges();
        let sql = format!(
            "SELECT e.id, e.src_id, e.dst_id, f.path, r.line, e.confidence, e.reason
             FROM edges e
             LEFT JOIN refs r ON r.id = e.ref_id
             LEFT JOIN files f ON f.id = r.file_id
             WHERE e.kind = 'call' AND e.src_kind = 'symbol' AND e.dst_kind = 'symbol'{}
             ORDER BY f.path, r.line, e.id
             LIMIT ?",
            f.clause
        );
        let mut params = f.params;
        params.push(rusqlite::types::Value::from(
            i64::try_from(fetch).unwrap_or(i64::MAX),
        ));
        let mut statement = self.conn.prepare(&sql)?;
        let queried = statement.query(rusqlite::params_from_iter(params.iter()));
        #[cfg(test)]
        let queried = crate::fault::tick(queried);
        let mut rows = queried?;
        let raw = collect_rows(&mut rows, |row| {
            Ok(FactsCallRow {
                id: row.get(0)?,
                src_id: row.get(1)?,
                dst_id: row.get(2)?,
                path: row.get(3)?,
                line: row.get(4)?,
                confidence: row.get(5)?,
                reason: row.get(6)?,
            })
        })?;
        Ok(page(raw, fetch))
    }

    /// Resolved import edges (positive presence only).
    pub fn facts_import_edges(
        &self,
        filter: &FactsFilter,
        fetch: u64,
    ) -> Result<FactsPage<FactsImportEdgeRow>, StoreError> {
        let f = filter.for_import_edges();
        let sql = format!(
            "SELECT e.id, e.src_kind, e.src_id, e.dst_kind, e.dst_id, sf.path, e.confidence, e.reason
             FROM edges e
             JOIN modules m ON e.src_kind = 'module' AND m.id = e.src_id
             JOIN files sf ON sf.id = m.file_id
             WHERE e.kind = 'import'{}
             ORDER BY sf.path, e.src_kind, e.src_id, e.dst_kind, e.dst_id, e.id
             LIMIT ?",
            f.clause
        );
        let mut params = f.params;
        params.push(rusqlite::types::Value::from(
            i64::try_from(fetch).unwrap_or(i64::MAX),
        ));
        let mut statement = self.conn.prepare(&sql)?;
        let queried = statement.query(rusqlite::params_from_iter(params.iter()));
        #[cfg(test)]
        let queried = crate::fault::tick(queried);
        let mut rows = queried?;
        let raw = collect_rows(&mut rows, |row| {
            Ok(FactsImportEdgeRow {
                id: row.get(0)?,
                src_kind: row.get(1)?,
                src_id: row.get(2)?,
                dst_kind: row.get(3)?,
                dst_id: row.get(4)?,
                path: row.get(5)?,
                confidence: row.get(6)?,
                reason: row.get(7)?,
            })
        })?;
        Ok(page(raw, fetch))
    }
}

fn page<T>(mut rows: Vec<T>, fetch: u64) -> FactsPage<T> {
    let used = fetch.saturating_sub(1);
    let truncated = rows.len() as u64 > used;
    if truncated {
        rows.truncate(used as usize);
    }
    FactsPage { rows, truncated }
}

#[cfg(test)]
mod like_escape {
    use super::*;

    #[test]
    fn like_pattern_escapes_metacharacters() {
        assert_eq!(escape_sql_like_literal("src%"), "src\\%");
        assert_eq!(escape_sql_like_literal("a_b"), "a\\_b");
        assert_eq!(path_prefix_like_pattern("src%"), "src\\%/%");
    }
}
