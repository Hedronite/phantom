//! Read-only facts about stored symbols and refs, for the impact engine
//! (SPEC-w5 G1b). Every query binds its values; none interpolates user
//! text.

use rusqlite::OptionalExtension;

use crate::StoreError;

/// What the impact engine reads about one stored symbol.
#[derive(Debug, Clone, PartialEq)]
pub struct SymbolFacts {
    pub id: i64,
    pub name: String,
    /// Lowercase stored text: `function`, `struct`, or `method`, among
    /// others.
    pub kind: String,
    pub file: String,
    /// The symbol's start line, or nothing when the row predates it.
    pub line: Option<i64>,
    pub visibility: String,
    /// The trait as written, for a method of a trait impl.
    pub trait_name: Option<String>,
    pub is_test: bool,
    /// The package the symbol's module belongs to, through
    /// `modules.target_id`; `None` for an orphan.
    pub package: Option<String>,
    /// `lib` or `bin` for the symbol's target; `None` for an orphan.
    pub target_kind: Option<String>,
    /// `Some(true)` when the symbol's package is a private workspace package.
    pub package_workspace_private: Option<bool>,
}

/// Package, target, and module paths for one symbol (SPEC-w19 G2a).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolScope {
    pub package_name: Option<String>,
    pub manifest_path: Option<String>,
    pub target_name: Option<String>,
    pub target_kind: Option<String>,
    pub root_file: Option<String>,
    pub module_path: Option<String>,
    pub file_lang: Option<String>,
}

/// The name counts of `refs`, for the names in `names`, given the refs an
/// edge places.
fn tally(
    refs: &[(i64, String, String)],
    placed: &std::collections::BTreeSet<i64>,
    names: &std::collections::BTreeSet<&str>,
) -> (i64, i64, i64) {
    let mut out = (0, 0, 0);
    for (id, name, kind) in refs {
        if names.contains(name.as_str()) {
            add_count(&mut out, placed.contains(id), kind);
        }
    }
    out
}

/// One ref as the origin counts read it.
struct RefOrigin {
    id: i64,
    file: i64,
    from: Option<i64>,
    kind: String,
    name: String,
}

/// The `(calls, macro_args)` an unplaced ref adds to a region.
fn tally_origins(
    refs: &[RefOrigin],
    placed: &std::collections::BTreeSet<i64>,
    symbols: &std::collections::BTreeSet<i64>,
    files: &std::collections::BTreeSet<i64>,
    names: &std::collections::BTreeSet<&str>,
) -> (i64, i64) {
    let mut out = (0, 0);
    for origin in refs {
        if counts_for(origin, placed, symbols, files, names) {
            add_origin(&mut out, &origin.kind);
        }
    }
    out
}

/// True when an unplaced ref belongs to the region and no name read counted
/// it.
fn counts_for(
    origin: &RefOrigin,
    placed: &std::collections::BTreeSet<i64>,
    symbols: &std::collections::BTreeSet<i64>,
    files: &std::collections::BTreeSet<i64>,
    names: &std::collections::BTreeSet<&str>,
) -> bool {
    !placed.contains(&origin.id)
        && !names.contains(origin.name.as_str())
        && in_region(origin, symbols, files)
}

/// True when the ref is made from the region: by one of its symbols, or, with
/// no enclosing symbol, from one of its files.
fn in_region(
    origin: &RefOrigin,
    symbols: &std::collections::BTreeSet<i64>,
    files: &std::collections::BTreeSet<i64>,
) -> bool {
    match origin.from {
        Some(symbol) => symbols.contains(&symbol),
        None => files.contains(&origin.file),
    }
}

/// Add one unplaced ref of `kind` to the `(calls, macro_args)` counts.
fn add_origin(out: &mut (i64, i64), kind: &str) {
    match kind {
        "call" | "method_call" | "value_ref" => out.0 += 1,
        "macro_arg" => out.1 += 1,
        _ => {}
    }
}

/// Add one ref to the `(unresolved, macro_args, value_refs)` counts.
fn add_count(out: &mut (i64, i64, i64), placed: bool, kind: &str) {
    match kind {
        "call" | "method_call" | "value_ref" if !placed => out.0 += 1,
        "macro_arg" if !placed => out.1 += 1,
        _ => {}
    }
    if kind == "value_ref" {
        out.2 += 1;
    }
}

impl crate::Store {
    /// The facts of symbol `id`, or nothing when there is no row.
    pub fn symbol_facts(&self, id: i64) -> Result<Option<SymbolFacts>, StoreError> {
        let mut statement = self.conn.prepare(
            "SELECT s.id, s.name, s.kind, f.path, s.start_line, s.visibility,
                    s.trait_name, s.is_test, p.name, t.kind, p.workspace_private
             FROM symbols s
             JOIN files f ON f.id = s.file_id
             LEFT JOIN modules m ON m.id = s.module_id
             LEFT JOIN targets t ON t.id = m.target_id
             LEFT JOIN packages p ON p.id = t.package_id
             WHERE s.id = ?1",
        )?;
        let queried = statement.query([id]);
        #[cfg(test)]
        let queried = crate::fault::tick(queried);
        let mut rows = queried?;
        match rows.next()? {
            None => Ok(None),
            Some(row) => Ok(Some(SymbolFacts {
                id: row.get(0)?,
                name: row.get(1)?,
                kind: row.get(2)?,
                file: row.get(3)?,
                line: row.get(4)?,
                visibility: row.get(5)?,
                trait_name: row.get(6)?,
                is_test: row.get::<_, i64>(7)? != 0,
                package: row.get(8)?,
                target_kind: row.get(9)?,
                package_workspace_private: row.get::<_, Option<i64>>(10)?.map(|v| v != 0),
            })),
        }
    }

    /// Every symbol's facts, ordered by id, in one read. A graph export
    /// asks for the whole region at once, where [`Self::symbol_facts`] per
    /// id would prepare and join the same query thousands of times.
    pub fn symbol_facts_all(&self) -> Result<Vec<SymbolFacts>, StoreError> {
        let mut statement = self.conn.prepare(
            "SELECT s.id, s.name, s.kind, f.path, s.start_line, s.visibility,
                    s.trait_name, s.is_test, p.name, t.kind, p.workspace_private
             FROM symbols s
             JOIN files f ON f.id = s.file_id
             LEFT JOIN modules m ON m.id = s.module_id
             LEFT JOIN targets t ON t.id = m.target_id
             LEFT JOIN packages p ON p.id = t.package_id
             ORDER BY s.id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(SymbolFacts {
                id: row.get(0)?,
                name: row.get(1)?,
                kind: row.get(2)?,
                file: row.get(3)?,
                line: row.get(4)?,
                visibility: row.get(5)?,
                trait_name: row.get(6)?,
                is_test: row.get::<_, i64>(7)? != 0,
                package: row.get(8)?,
                target_kind: row.get(9)?,
                package_workspace_private: row.get::<_, Option<i64>>(10)?.map(|v| v != 0),
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }
    /// The unplaced refs made from the region `symbols`, plus those a file
    /// in `files` makes outside any symbol (a const initialiser, say), as
    /// `(calls, macro_args)`. A ref whose last segment is in `names` is left
    /// out, because the name reads already counted it, so the two halves
    /// never double count. A ref counts once when both its symbol and its
    /// file are in the region. `calls` covers `call`, `method_call` and
    /// `value_ref`; `macro_args` covers `macro_arg`.
    pub fn unplaced_refs_from(
        &self,
        symbols: &std::collections::BTreeSet<i64>,
        files: &std::collections::BTreeSet<i64>,
        names: &std::collections::BTreeSet<&str>,
    ) -> Result<(i64, i64), StoreError> {
        let placed = self.placed_ref_ids()?;
        let refs = self.ref_origins()?;
        Ok(tally_origins(&refs, &placed, symbols, files, names))
    }
    /// Every ref as [`RefOrigin`], in row order.
    fn ref_origins(&self) -> Result<Vec<RefOrigin>, StoreError> {
        let mut statement = self
            .conn
            .prepare("SELECT id, file_id, from_symbol, kind, last_segment FROM refs")?;
        let rows = statement.query_map([], |row| {
            Ok(RefOrigin {
                id: row.get(0)?,
                file: row.get(1)?,
                from: row.get(2)?,
                kind: row.get(3)?,
                name: row.get(4)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }
    /// The `(unresolved, macro_args, value_refs)` counts summed over
    /// `names`, in two scans of `refs` and `edges` instead of three
    /// queries per name. The counts are the ones [`Self::unresolved_named`],
    /// [`Self::macro_args_named`] and [`Self::value_refs_named`] give.
    /// `edges.ref_id` has no index, so a correlated `NOT EXISTS` per row
    /// would scan every edge; the placed ids are read once instead.
    pub fn name_counts(
        &self,
        names: &std::collections::BTreeSet<&str>,
    ) -> Result<(i64, i64, i64), StoreError> {
        let placed = self.placed_ref_ids()?;
        let refs = self.ref_kinds()?;
        Ok(tally(&refs, &placed, names))
    }
    /// Every `refs.ref_id` an edge places.
    fn placed_ref_ids(&self) -> Result<std::collections::BTreeSet<i64>, StoreError> {
        let mut statement = self
            .conn
            .prepare("SELECT DISTINCT ref_id FROM edges WHERE ref_id IS NOT NULL")?;
        let rows = statement.query_map([], |row| row.get::<_, i64>(0))?;
        rows.collect::<Result<std::collections::BTreeSet<_>, _>>()
            .map_err(StoreError::from)
    }
    /// Every ref as `(id, last_segment, kind)`, in row order.
    fn ref_kinds(&self) -> Result<Vec<(i64, String, String)>, StoreError> {
        let mut statement = self
            .conn
            .prepare("SELECT id, last_segment, kind FROM refs")?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }
    /// How many `call` or `method_call` refs end in `name` and carry no
    /// edge.
    pub fn unresolved_named(&self, name: &str) -> Result<i64, StoreError> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM refs r
             WHERE r.kind IN ('call', 'method_call', 'value_ref')
               AND r.last_segment = ?1
               AND NOT EXISTS (SELECT 1 FROM edges e WHERE e.ref_id = r.id)",
            [name],
            |row| row.get(0),
        )?)
    }

    /// How many `macro_arg` refs end in `name` and carry no edge.
    pub fn macro_args_named(&self, name: &str) -> Result<i64, StoreError> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM refs r
             WHERE r.kind = 'macro_arg' AND r.last_segment = ?1
               AND NOT EXISTS (SELECT 1 FROM edges e WHERE e.ref_id = r.id)",
            [name],
            |row| row.get(0),
        )?)
    }

    /// How many `value_ref` refs end in `name`.
    pub fn value_refs_named(&self, name: &str) -> Result<i64, StoreError> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM refs r
             WHERE r.kind = 'value_ref' AND r.last_segment = ?1",
            [name],
            |row| row.get(0),
        )?)
    }
}

/// The spans the scorer matches against (SPEC-w10 G1): every stored
/// symbol's identity, file, kind, name, inclusive 1-based line span,
/// and test mark. Read-only; no write path touches it.
#[derive(Debug, Clone, PartialEq)]
pub struct SymbolSpan {
    pub id: i64,
    /// The file's row id, what `file_has_module` and the scorer use.
    pub file_id: i64,
    /// The file's path, repo-relative.
    pub path: String,
    /// Lowercase stored kind: `function` for a `fn`, `method` for a
    /// method, and the other kinds the extract writes.
    pub kind: String,
    pub name: String,
    /// Inclusive 1-based span the matcher contains against.
    pub start_line: i64,
    pub end_line: i64,
    /// The test-module or `#[test]` mark, as stored.
    pub is_test: bool,
}

/// One call-shaped ref stored under a symbol, for the scorer's miss
/// buckets. Read-only; no user text or author data.
#[derive(Debug, Clone, PartialEq)]
pub struct SymbolCallRef {
    /// The ref kind text: `call`, `method_call`, `macro`, or
    /// `macro_arg`.
    pub kind: String,
    /// The ref text as written.
    pub text: String,
    /// The receiver text the extractor kept, or none.
    pub receiver: Option<String>,
    /// True when an edge named this ref: the call was placed.
    pub placed: bool,
}

impl crate::Store {
    /// Every symbol's span, for the scorer's innermost-span matching.
    pub fn symbol_spans(&self) -> Result<Vec<SymbolSpan>, StoreError> {
        let mut statement = self.conn.prepare(
            "SELECT s.id, s.file_id, f.path, s.kind, s.name, s.start_line, s.end_line,
                    s.is_test
             FROM symbols s
             JOIN files f ON f.id = s.file_id
             ORDER BY s.id",
        )?;
        let queried = statement.query([]);
        #[cfg(test)]
        let queried = crate::fault::tick(queried);
        let mut rows = queried?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            out.push(SymbolSpan {
                id: row.get(0)?,
                file_id: row.get(1)?,
                path: row.get(2)?,
                kind: row.get(3)?,
                name: row.get(4)?,
                start_line: row.get(5)?,
                end_line: row.get(6)?,
                is_test: row.get::<_, i64>(7)? != 0,
            });
        }
        Ok(out)
    }

    /// Package, target, and module join for symbol `id`, or none when the
    /// symbol row is missing. Orphans keep `module_id` null and answer null
    /// target and package fields.
    pub fn symbol_scope(&self, id: i64) -> Result<Option<SymbolScope>, StoreError> {
        let mut statement = self.conn.prepare(
            "SELECT p.name, p.manifest_path, t.name, t.kind, t.root_file,
                    m.path, f.lang
             FROM symbols s
             JOIN files f ON f.id = s.file_id
             LEFT JOIN modules m ON m.id = s.module_id
             LEFT JOIN targets t ON t.id = m.target_id
             LEFT JOIN packages p ON p.id = t.package_id
             WHERE s.id = ?1",
        )?;
        let queried = statement.query_row([id], |row| {
            Ok(SymbolScope {
                package_name: row.get(0)?,
                manifest_path: row.get(1)?,
                target_name: row.get(2)?,
                target_kind: row.get(3)?,
                root_file: row.get(4)?,
                module_path: row.get(5)?,
                file_lang: row.get(6)?,
            })
        });
        #[cfg(not(test))]
        let queried = queried.optional().map_err(StoreError::from);
        #[cfg(test)]
        let queried = crate::fault::tick(queried.optional());
        queried
    }

    /// True when the `modules` table carries a row for `file_id` —
    /// the file is claimed by some target. A file that answers false
    /// is an orphan at the store level (SPEC-w11 G1a).
    /// Target name (`targets.name`) owning symbol `id`, or none when unmapped.
    pub fn target_name(&self, id: i64) -> Result<Option<String>, StoreError> {
        let mut statement = self.conn.prepare(
            "SELECT t.name
             FROM symbols s
             JOIN modules m ON m.id = s.module_id
             JOIN targets t ON t.id = m.target_id
             WHERE s.id = ?1",
        )?;
        let queried = statement.query_row([id], |row| row.get(0)).optional();
        #[cfg(not(test))]
        let queried = queried.map_err(StoreError::from);
        #[cfg(test)]
        let queried = crate::fault::tick(queried);
        queried
    }

    pub fn file_has_module(&self, file_id: i64) -> Result<bool, StoreError> {
        let claimed: i64 = self.conn.query_row(
            "SELECT EXISTS (
                 SELECT 1 FROM files WHERE id = ?1 AND module_id IS NOT NULL
                 UNION ALL
                 SELECT 1 FROM modules WHERE file_id = ?1
             )",
            [file_id],
            |row| row.get(0),
        )?;
        Ok(claimed != 0)
    }

    /// Every call-shaped ref named under `id`, oldest first, with
    /// whether an edge carried it. A symbol with no refs answers an
    /// empty vector.
    pub fn symbol_call_refs(&self, id: i64) -> Result<Vec<SymbolCallRef>, StoreError> {
        let mut statement = self.conn.prepare(
            "SELECT r.kind, r.text, r.receiver,
                    EXISTS (SELECT 1 FROM edges e WHERE e.ref_id = r.id)
             FROM refs r
             WHERE r.from_symbol = ?1
               AND r.kind IN ('call', 'method_call', 'macro', 'macro_arg', 'value_ref')
             ORDER BY r.id",
        )?;
        let queried = statement.query([id]);
        #[cfg(test)]
        let queried = crate::fault::tick(queried);
        let mut rows = queried?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            out.push(SymbolCallRef {
                kind: row.get(0)?,
                text: row.get(1)?,
                receiver: row.get(2)?,
                placed: row.get::<_, i64>(3)? != 0,
            });
        }
        Ok(out)
    }
}
