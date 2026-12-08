//! Whether a computed member call `obj[k]()` can reach a free function
//! through a module object: an `import * as ns`, a side-effect or literal
//! `import()` / `require()`, or an `export *`. The object of a file holds
//! what the file declares and what it re-exports, so the walk follows the
//! file's imports that are module objects themselves or that bind the
//! function's name. An import that resolved to no indexed file cannot be
//! ruled out, so it reaches every function.

use std::collections::BTreeSet;

use phantom_fractal_store::ModuleUse;

/// The `use` scope of `import * as ns`.
const NAMESPACE: &str = "__namespace__";

/// An import whose binding is a whole module object.
fn binds_module_object(module_use: &ModuleUse) -> bool {
    module_use.scope == NAMESPACE
        || module_use.glob
        || (module_use.alias.is_none() && module_use.scope.is_empty())
}

/// An import through which a module object of its file can hold `name`:
/// a module object itself, or a binding of `name` by its exported or local
/// name.
fn carries(module_use: &ModuleUse, name: &str) -> bool {
    binds_module_object(module_use)
        || module_use.scope == name
        || module_use.alias.as_deref() == Some(name)
}

/// True when the function `name` declared in `file` may be a member of a
/// module object some file of the tree binds.
pub(crate) fn reachable(uses: &[ModuleUse], name: &str, file: &str) -> bool {
    uses.iter()
        .filter(|module_use| binds_module_object(module_use))
        .any(|root| match root.target.as_deref() {
            None => true,
            Some(start) => walk(uses, name, file, start),
        })
}

/// Breadth-first from the module object of `start` over the imports that
/// carry `name`, true on reaching `file` or an unresolved import.
fn walk<'a>(uses: &'a [ModuleUse], name: &str, file: &str, start: &'a str) -> bool {
    let mut seen = BTreeSet::from([start]);
    let mut queue = vec![start];
    while let Some(at) = queue.pop() {
        if at == file {
            return true;
        }
        let Some(next) = hop(uses, at, name) else {
            return true;
        };
        for target in next {
            if seen.insert(target) {
                queue.push(target);
            }
        }
    }
    false
}

/// The files the imports of `at` carry `name` on to, or none when one of
/// them resolved to no indexed file.
fn hop<'a>(uses: &'a [ModuleUse], at: &str, name: &str) -> Option<Vec<&'a str>> {
    uses.iter()
        .filter(|module_use| module_use.file == at && carries(module_use, name))
        .map(|module_use| module_use.target.as_deref())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn import(file: &str, target: Option<&str>, alias: Option<&str>, scope: &str) -> ModuleUse {
        ModuleUse {
            file: file.to_owned(),
            target: target.map(str::to_owned),
            alias: alias.map(str::to_owned),
            scope: scope.to_owned(),
            glob: false,
        }
    }

    fn star(file: &str, target: Option<&str>) -> ModuleUse {
        ModuleUse {
            glob: true,
            ..import(file, target, None, "")
        }
    }

    #[test]
    fn module_object_bindings() {
        let cases = [
            (import("a.ts", None, Some("ns"), NAMESPACE), true),
            (star("a.ts", None), true),
            (import("a.ts", None, None, ""), true),
            (import("a.ts", None, None, "run"), false),
            (import("a.ts", None, Some("run"), ""), false),
            (import("a.ts", None, Some("run"), "run"), false),
            (import("a.ts", None, Some("d"), "__default__"), false),
        ];
        for (module_use, want) in cases {
            assert_eq!(binds_module_object(&module_use), want, "{module_use:?}");
        }
    }

    #[test]
    fn carried_names() {
        assert!(carries(&import("a.ts", None, Some("x"), "run"), "run"));
        assert!(carries(&import("a.ts", None, Some("run"), "x"), "run"));
        assert!(carries(&star("a.ts", None), "run"));
        assert!(!carries(&import("a.ts", None, Some("x"), "y"), "run"));
    }

    #[test]
    fn a_namespace_reaches_its_own_file_only() {
        let uses = [import("a.ts", Some("u.ts"), Some("ns"), NAMESPACE)];
        assert!(reachable(&uses, "run", "u.ts"));
        assert!(!reachable(&uses, "run", "v.ts"));
    }

    #[test]
    fn named_imports_are_not_roots() {
        let uses = [import("a.ts", Some("u.ts"), Some("run"), "run")];
        assert!(!reachable(&uses, "run", "u.ts"));
        assert!(!reachable(&[], "run", "u.ts"));
    }

    #[test]
    fn an_unresolved_root_reaches_everything() {
        let uses = [import("a.ts", None, Some("ns"), NAMESPACE)];
        assert!(reachable(&uses, "run", "u.ts"));
    }

    #[test]
    fn re_exports_carry_only_the_name_they_bind() {
        let uses = [
            import("a.ts", Some("index.ts"), None, ""),
            import("index.ts", Some("u.ts"), Some("other"), "other"),
            import("index.ts", Some("w.ts"), Some("renamed"), "run"),
        ];
        assert!(!reachable(&uses, "run", "u.ts"));
        assert!(reachable(&uses, "run", "w.ts"));
        assert!(reachable(&uses, "other", "u.ts"));
    }

    #[test]
    fn star_chains_and_cycles_end() {
        let uses = [
            import("a.ts", Some("b.ts"), Some("ns"), NAMESPACE),
            star("b.ts", Some("c.ts")),
            star("c.ts", Some("b.ts")),
        ];
        assert!(reachable(&uses, "run", "c.ts"));
        assert!(!reachable(&uses, "run", "d.ts"));
    }

    #[test]
    fn an_unresolved_carrier_reaches_everything() {
        let uses = [
            import("a.ts", Some("b.ts"), Some("ns"), NAMESPACE),
            import("b.ts", None, Some("run"), "run"),
        ];
        assert!(reachable(&uses, "run", "u.ts"));
        assert!(!reachable(&uses, "other", "u.ts"));
    }
}
