//! The contract: the OpenAPI 3.1 document, checked in twice on purpose.
//!
//! `openapi/openapi.json` at the workspace root is the contract a reviewer
//! reads. The copy under this crate is the one `include_str!` embeds,
//! because a published crate only packs its own directory. The unit tests
//! here fail when the two differ, and when the document and the router
//! disagree about an operation.

/// The document `fract openapi` prints and `GET /v1/openapi` serves.
const DOCUMENT: &str = include_str!("../../openapi/openapi.json");

/// The workspace copy, for the equality test only.
#[cfg(test)]
const WORKSPACE: &str = include_str!("../../../../openapi/openapi.json");

/// The contract, verbatim.
pub(crate) fn document() -> &'static str {
    DOCUMENT
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::{DOCUMENT, WORKSPACE};
    use crate::api::route::{self, routes};
    use crate::mcp::Allow;

    /// The MCP tool that shares each operation, where one does.
    const TOOLS: &[(&str, &str)] = &[
        ("repos.list", "repos"),
        ("repo.status", "repo_status"),
        ("symbols.find", "find_symbols"),
        ("symbols.show", "show_symbol"),
        ("symbols.callers", "callers"),
        ("symbols.callees", "callees"),
        ("impact.symbol", "impact"),
        ("graph.cycles", "cycles"),
        ("rank.top", "top_ranked"),
        ("map.render", "repo_map"),
        ("graph.snapshot", "repo_graph"),
        ("cochange.file", "cochange"),
        ("graph.path", "symbol_path"),
        ("index.run", "index_repo"),
        ("edit.replace", "replace_symbol"),
        ("edit.rename", "rename_symbol"),
        ("edit.batch", "batch_edit"),
        ("checkpoint.rollback", "rollback_checkpoint"),
    ];

    #[test]
    fn the_two_copies_are_one_document() {
        assert_eq!(DOCUMENT, WORKSPACE, "openapi/openapi.json has drifted");
    }

    /// One field of the document, by JSON pointer.
    fn at<'a>(document: &'a Value, pointer: &str) -> Option<&'a Value> {
        document.pointer(pointer)
    }

    #[test]
    fn the_document_is_openapi_31_and_parses() {
        let document: Value = serde_json::from_str(DOCUMENT).expect("the document is JSON");
        assert_eq!(
            at(&document, "/openapi").and_then(Value::as_str),
            Some("3.1.0")
        );
        assert!(
            at(&document, "/paths").is_some_and(Value::is_object),
            "paths"
        );
        assert!(
            at(&document, "/x-surface-exceptions").is_some_and(Value::is_object),
            "the exceptions are declared"
        );
    }

    #[test]
    fn every_documented_operation_is_a_route_and_nothing_else() {
        let document: Value = serde_json::from_str(DOCUMENT).expect("the document is JSON");
        let mut documented: Vec<String> = Vec::new();
        let paths = at(&document, "/paths")
            .and_then(Value::as_object)
            .expect("paths");
        for (path, item) in paths {
            for (method, operation) in item.as_object().expect("a path item") {
                let Some(id) = at(operation, "/operationId").and_then(Value::as_str) else {
                    continue;
                };
                documented.push(id.to_owned());
                let pattern = route::pattern_for(&format!("{} {path}", method.to_uppercase()));
                assert!(pattern.is_some(), "{method} {path} has no route");
            }
        }
        documented.sort();
        let mut routed: Vec<String> = routes()
            .iter()
            .map(|route| route.operation.to_owned())
            .collect();
        routed.sort();
        assert_eq!(documented, routed, "the document and the router disagree");
    }

    #[test]
    fn every_route_is_documented() {
        let document: Value = serde_json::from_str(DOCUMENT).expect("the document is JSON");
        for route in routes() {
            let path = route::pattern(route);
            let method = route.method_name().to_lowercase();
            let item = document
                .pointer(&format!(
                    "/paths/{}",
                    path.replace('~', "~0").replace('/', "~1")
                ))
                .unwrap_or(&Value::Null);
            assert!(item.is_object(), "{path} is missing");
            let operation = item.get(&method).unwrap_or(&Value::Null);
            assert!(
                operation.is_object(),
                "{method} {path} is missing from the document"
            );
            assert_eq!(
                at(operation, "/operationId").and_then(Value::as_str),
                Some(route.operation),
                "{method} {path}"
            );
        }
    }

    #[test]
    fn every_tool_a_route_names_is_a_tool_the_server_lists() {
        let listed = crate::mcp::tools::list(Allow {
            index: true,
            edit: true,
        });
        let names: Vec<&str> = listed
            .iter()
            .filter_map(|tool| at(tool, "/name").and_then(Value::as_str))
            .collect();
        for route in routes() {
            if let Some((_, tool)) = TOOLS.iter().find(|(op, _)| *op == route.operation) {
                assert!(names.contains(tool), "{tool} is not an MCP tool");
            }
        }
    }
}
