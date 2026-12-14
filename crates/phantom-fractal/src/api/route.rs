//! The route table: one row per operation, matched by method and path.
//!
//! A row names the method, the path pattern, the `operationId` it answers
//! for, the flag it needs, the query names it accepts, the MCP tool that
//! shares the operation (when one does), and the handler. [`ROUTES`] is the
//! single list the OpenAPI document and the parity tests are checked
//! against, and the only place a route exists.
//!
//! Every handler calls a [`crate::ops`] function and returns its envelope.
//! A failure carries its [`phantom_fractal_proto::ErrorKind`], which the
//! status table turns into a status: never `2xx` on a failure, and `401`
//! and `403` are never an empty success.

use std::path::{Path, PathBuf};

use phantom_fractal_analyze::ImpactOptions;
use phantom_fractal_proto::ErrorKind;
use serde::Serialize;
use serde_json::{Map, Value};

use super::config::ServeOptions;
use super::http::{self, Method, Request, Response};
use super::openapi;
use super::url;
use crate::edit::{self, CheckpointAction, CheckpointRequest};
use crate::mcp::roots::Roots;
use crate::mcp::tools;
use crate::ops::{self, FactsRequest, Failure, IndexRequest, OrderRequest, Reply};

/// What a row may do beyond reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Gate {
    /// Always allowed: the route changes nothing.
    Read,
    /// `--allow-index`: writes the data directory only.
    Index,
    /// `--allow-edit`: writes the tree.
    Edit,
}

/// One step of a path pattern.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Seg {
    /// A fixed segment.
    Lit(&'static str),
    /// One decoded segment, passed to the handler under this name.
    Param(&'static str),
    /// Every remaining segment joined by `/`: a repo-relative path.
    Rest(&'static str),
}

/// The handler one row runs.
type Handler = fn(&Ctx) -> Result<String, Failure>;

/// One route.
pub(crate) struct Route {
    /// The method it answers.
    pub(crate) method: Method,
    /// Its path pattern, without the leading slash.
    pub(crate) path: &'static [Seg],
    /// Its `operationId`, the name three surfaces share.
    pub(crate) operation: &'static str,
    /// The flag it needs.
    pub(crate) gate: Gate,
    /// The query names it accepts, and no others.
    pub(crate) query: &'static [&'static str],
    /// The handler.
    handler: Handler,
}

impl Route {
    /// The token this row's method is written as.
    pub(crate) fn method_name(&self) -> &'static str {
        self.method.name()
    }

    /// True when the pattern carries a repo key.
    fn has_key(&self) -> bool {
        self.path.iter().any(|seg| matches!(seg, Seg::Param("key")))
    }

    /// The decoded parameters, when `segments` match this pattern.
    fn match_path(&self, segments: &[String]) -> Option<Vec<(&'static str, String)>> {
        let mut params = Vec::new();
        let taken = self.collect(segments, &mut params)?;
        (taken == segments.len()).then_some(params)
    }

    /// How many segments the pattern consumed.
    fn collect(
        &self,
        segments: &[String],
        params: &mut Vec<(&'static str, String)>,
    ) -> Option<usize> {
        let mut index = 0;
        for seg in self.path {
            index = match seg {
                Seg::Lit(text) => {
                    if segments.get(index)?.as_str() == *text {
                        index + 1
                    } else {
                        return None;
                    }
                }
                Seg::Param(name) => {
                    params.push((*name, segments.get(index)?.clone()));
                    index + 1
                }
                Seg::Rest(name) => {
                    if index == segments.len() {
                        return None;
                    }
                    let tail = segments.get(index..)?;
                    params.push((*name, tail.join("/")));
                    segments.len()
                }
            };
        }
        Some(index)
    }
}

/// The context one handler sees.
pub(crate) struct Ctx {
    /// The path parameters the pattern captured.
    params: Vec<(&'static str, String)>,
    /// The query, already known to be names this route accepts.
    query: Vec<(String, String)>,
    /// The body, already parsed and known to be an object.
    body: Map<String, Value>,
    /// The tree, when the route names a repo key.
    roots: Option<Roots>,
}

/// The integer query names.
const INTEGERS: &[&str] = &[
    "max_tokens",
    "limit",
    "depth",
    "max_nodes",
    "max_depth",
    "cochange_days",
    "cochange_commits",
    "max_count",
    "max_age_days",
];

/// The query names that carry a decimal.
const DECIMALS: &[&str] = &["min_confidence", "min_lift"];

/// The query names that carry a boolean.
const FLAGS: &[&str] = &[
    "source",
    "exclude_tests",
    "count",
    "allow_stale",
    "dry_run",
    "reindex",
    "force",
    "apply",
    "include_text",
    "allow_visibility_change",
];

/// The query names that carry a list; one value becomes a one-entry list.
const LISTS: &[&str] = &["focus"];

/// `v1`.
const V1: Seg = Seg::Lit("v1");
/// `repos`.
const REPOS: Seg = Seg::Lit("repos");
/// `{key}`.
const KEY: Seg = Seg::Param("key");
/// `{sym}`.
const SYM: Seg = Seg::Param("sym");

/// The whole API, in the order the document lists it, built once.
pub(crate) fn routes() -> &'static [Route] {
    static ROUTES: std::sync::OnceLock<Vec<Route>> = std::sync::OnceLock::new();
    ROUTES.get_or_init(table)
}

/// The table [`routes`] holds: the read rows first, then the writes.
fn table() -> Vec<Route> {
    let mut routes = system_rows();
    for more in [
        symbol_rows,
        walk_rows,
        graph_rows,
        file_rows,
        edit_rows,
        checkpoint_rows,
    ] {
        routes.extend(more());
    }
    routes.extend(checkpoint_rows_more());
    routes.extend(checkpoint_rows_last());
    routes
}

/// The process facts, the contract and the registry.
fn system_rows() -> Vec<Route> {
    vec![
        Route {
            method: Method::Get,
            path: &[V1, Seg::Lit("health")],
            operation: "system.doctor",
            gate: Gate::Read,
            query: &[],
            handler: health,
        },
        Route {
            method: Method::Get,
            path: &[V1, Seg::Lit("version")],
            operation: "system.version",
            gate: Gate::Read,
            query: &[],
            handler: version,
        },
        Route {
            method: Method::Get,
            path: &[V1, Seg::Lit("openapi")],
            operation: "system.openapi",
            gate: Gate::Read,
            query: &[],
            handler: openapi_document,
        },
    ]
}

/// The index reads by name.
fn symbol_rows() -> Vec<Route> {
    vec![
        Route {
            method: Method::Get,
            path: &[V1, REPOS],
            operation: "repos.list",
            gate: Gate::Read,
            query: &[],
            handler: repos_list,
        },
        Route {
            method: Method::Get,
            path: &[V1, REPOS, KEY, Seg::Lit("status")],
            operation: "repo.status",
            gate: Gate::Read,
            query: &[],
            handler: status,
        },
        Route {
            method: Method::Get,
            path: &[V1, REPOS, KEY, Seg::Lit("symbols")],
            operation: "symbols.find",
            gate: Gate::Read,
            query: &["q", "max_tokens"],
            handler: find,
        },
    ]
}

/// The walks: callees, impact, order and facts.
fn walk_rows() -> Vec<Route> {
    vec![
        Route {
            method: Method::Get,
            path: &[V1, REPOS, KEY, Seg::Lit("symbols"), SYM],
            operation: "symbols.show",
            gate: Gate::Read,
            query: &["source", "max_tokens"],
            handler: show,
        },
        Route {
            method: Method::Get,
            path: &[
                V1,
                REPOS,
                KEY,
                Seg::Lit("symbols"),
                SYM,
                Seg::Lit("callers"),
            ],
            operation: "symbols.callers",
            gate: Gate::Read,
            query: &["max_tokens"],
            handler: callers,
        },
        Route {
            method: Method::Get,
            path: &[
                V1,
                REPOS,
                KEY,
                Seg::Lit("symbols"),
                SYM,
                Seg::Lit("callees"),
            ],
            operation: "symbols.callees",
            gate: Gate::Read,
            query: &["max_tokens"],
            handler: callees,
        },
    ]
}

/// The graph views: cycles, rank, map and graph.
fn graph_rows() -> Vec<Route> {
    vec![
        Route {
            method: Method::Post,
            path: &[V1, REPOS, KEY, Seg::Lit("impact")],
            operation: "impact.symbol",
            gate: Gate::Read,
            query: &[],
            handler: impact,
        },
        Route {
            method: Method::Post,
            path: &[V1, REPOS, KEY, Seg::Lit("order")],
            operation: "order.diff",
            gate: Gate::Read,
            query: &[],
            handler: order,
        },
        Route {
            method: Method::Post,
            path: &[V1, REPOS, KEY, Seg::Lit("facts")],
            operation: "facts.query",
            gate: Gate::Read,
            query: &[],
            handler: facts,
        },
    ]
}

/// The file views and the writes to the data directory.
fn file_rows() -> Vec<Route> {
    vec![
        Route {
            method: Method::Get,
            path: &[V1, REPOS, KEY, Seg::Lit("cycles")],
            operation: "graph.cycles",
            gate: Gate::Read,
            query: &[
                "kind",
                "min_confidence",
                "exclude_tests",
                "limit",
                "max_tokens",
            ],
            handler: cycles,
        },
        Route {
            method: Method::Get,
            path: &[V1, REPOS, KEY, Seg::Lit("rank")],
            operation: "rank.top",
            gate: Gate::Read,
            query: &["kind", "focus", "limit", "max_tokens"],
            handler: rank,
        },
        Route {
            method: Method::Post,
            path: &[V1, REPOS, KEY, Seg::Lit("map")],
            operation: "map.render",
            gate: Gate::Read,
            query: &[],
            handler: map,
        },
    ]
}

/// The edits, as one route each.
fn edit_rows() -> Vec<Route> {
    vec![
        Route {
            method: Method::Get,
            path: &[V1, REPOS, KEY, Seg::Lit("graph")],
            operation: "graph.snapshot",
            gate: Gate::Read,
            query: &["kind", "focus", "depth", "max_nodes"],
            handler: graph,
        },
        Route {
            method: Method::Get,
            path: &[V1, REPOS, KEY, Seg::Lit("cochange"), Seg::Rest("path")],
            operation: "cochange.file",
            gate: Gate::Read,
            query: &["count", "mode", "min_lift", "limit", "max_tokens"],
            handler: cochange,
        },
        Route {
            method: Method::Get,
            path: &[V1, REPOS, KEY, Seg::Lit("path")],
            operation: "graph.path",
            gate: Gate::Read,
            query: &["from", "to", "max_depth", "max_tokens"],
            handler: path,
        },
    ]
}

/// The checkpoint reads and writes.
fn checkpoint_rows() -> Vec<Route> {
    vec![
        Route {
            method: Method::Post,
            path: &[V1, REPOS, KEY, Seg::Lit("index")],
            operation: "index.run",
            gate: Gate::Index,
            query: &[],
            handler: index,
        },
        Route {
            method: Method::Delete,
            path: &[V1, REPOS, KEY],
            operation: "repos.remove",
            gate: Gate::Index,
            query: &[],
            handler: repos_remove,
        },
        Route {
            method: Method::Post,
            path: &[V1, REPOS, KEY, Seg::Lit("edits")],
            operation: "edit.replace",
            gate: Gate::Edit,
            query: &[],
            handler: edit,
        },
    ]
}

/// The checkpoint reads and writes, continued.
fn checkpoint_rows_more() -> Vec<Route> {
    vec![
        Route {
            method: Method::Post,
            path: &[V1, REPOS, KEY, Seg::Lit("edits"), Seg::Lit("rename")],
            operation: "edit.rename",
            gate: Gate::Edit,
            query: &[],
            handler: edit_rename,
        },
        Route {
            method: Method::Post,
            path: &[V1, REPOS, KEY, Seg::Lit("edits"), Seg::Lit("batch")],
            operation: "edit.batch",
            gate: Gate::Edit,
            query: &[],
            handler: edit_batch,
        },
        Route {
            method: Method::Get,
            path: &[V1, REPOS, KEY, Seg::Lit("checkpoints")],
            operation: "checkpoint.list",
            gate: Gate::Edit,
            query: &[],
            handler: checkpoint_list,
        },
    ]
}

/// The checkpoint reads and writes, the last row.
fn checkpoint_rows_last() -> Vec<Route> {
    vec![
        Route {
            method: Method::Get,
            path: &[V1, REPOS, KEY, Seg::Lit("checkpoints"), Seg::Param("id")],
            operation: "checkpoint.show",
            gate: Gate::Edit,
            query: &[],
            handler: checkpoint_show,
        },
        Route {
            method: Method::Post,
            path: &[
                V1,
                REPOS,
                KEY,
                Seg::Lit("checkpoints"),
                Seg::Param("id"),
                Seg::Lit("rollback"),
            ],
            operation: "checkpoint.rollback",
            gate: Gate::Edit,
            query: &[],
            handler: checkpoint_rollback,
        },
        Route {
            method: Method::Delete,
            path: &[V1, REPOS, KEY, Seg::Lit("checkpoints")],
            operation: "checkpoint.prune",
            gate: Gate::Edit,
            query: &["max_count", "max_age_days"],
            handler: checkpoint_prune,
        },
    ]
}
/// The pattern `route` matches, as the document writes it.
#[cfg(test)]
pub(crate) fn pattern(route: &Route) -> String {
    let mut text = String::new();
    for seg in route.path {
        text.push('/');
        match seg {
            Seg::Lit(name) => text.push_str(name),
            Seg::Param(name) | Seg::Rest(name) => {
                text.push('{');
                text.push_str(name);
                text.push('}');
            }
        }
    }
    text
}

/// The pattern `METHOD /path` names, when a route answers it.
#[cfg(test)]
pub(crate) fn pattern_for(method_and_path: &str) -> Option<String> {
    let (method, path) = method_and_path.split_once(' ')?;
    let method = Method::parse(&method.to_uppercase());
    routes()
        .iter()
        .find(|route| route.method == method && pattern(route) == path)
        .map(pattern)
}

/// Reads and answers one request. `HEAD` takes the body away but not the
/// status.
pub(crate) fn answer(
    reader: &mut impl std::io::BufRead,
    options: &ServeOptions,
    token: Option<&str>,
) -> (Response, http::Body) {
    let request = match http::read(reader) {
        Ok(request) => request,
        Err(response) => return (response, http::Body::Full),
    };
    let body = if request.method == Method::Head {
        http::Body::Head
    } else {
        http::Body::Full
    };
    (respond(&request, options, token), body)
}

/// One request, from authentication to status.
fn respond(request: &Request, options: &ServeOptions, token: Option<&str>) -> Response {
    if let Some(token) = token
        && !authorized(request, token)
    {
        return unauthorized();
    }
    match url::parse(&request.target) {
        Ok(target) => route(request, &target, options),
        Err(failure) => Response::failure(failure),
    }
}

/// The route one parsed target names.
fn route(request: &Request, target: &url::Target, options: &ServeOptions) -> Response {
    match lookup(request.method, &target.segments) {
        Found::Route(route, params) => dispatch(route, params, &target.query, request, options),
        Found::Method(allow) => method_not_allowed(&allow),
        Found::None => not_found(),
    }
}

/// The bearer token, compared without an early exit.
fn authorized(request: &Request, token: &str) -> bool {
    let Some(value) = request.header("authorization") else {
        return false;
    };
    let Some(presented) = value.strip_prefix("Bearer ") else {
        return false;
    };
    constant_time_eq(presented.as_bytes(), token.as_bytes())
}

/// Compares every byte of both, whatever the first difference is, so a
/// timing cannot name the matching prefix. A length difference is folded
/// into the result.
fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    let mut difference = left.len() ^ right.len();
    for (index, byte) in right.iter().enumerate() {
        let presented = left.get(index).copied().unwrap_or(0);
        difference |= usize::from(presented ^ byte);
    }
    std::hint::black_box(difference) == 0
}

/// What a path matched.
enum Found {
    /// One route, with its parameters.
    Route(&'static Route, Vec<(&'static str, String)>),
    /// The path exists, but not for this method; the methods that answer.
    Method(Vec<&'static str>),
    /// No route names this path.
    None,
}

/// The route for `method` and `segments`.
fn lookup(method: Method, segments: &[String]) -> Found {
    let mut allow: Vec<&'static str> = Vec::new();
    for route in routes() {
        let Some(params) = route.match_path(segments) else {
            continue;
        };
        if !allow.contains(&route.method_name()) {
            allow.push(route.method_name());
        }
        if answers(route.method, method) {
            return Found::Route(route, params);
        }
    }
    if allow.is_empty() {
        Found::None
    } else {
        Found::Method(allow)
    }
}

/// True when a `HEAD` or the route's own method arrives.
fn answers(route: Method, asked: Method) -> bool {
    route == asked || (asked == Method::Head && route == Method::Get)
}

/// The gate, then the query names, then the body and the tree.
fn dispatch(
    route: &Route,
    params: Vec<(&'static str, String)>,
    query: &[(String, String)],
    request: &Request,
    options: &ServeOptions,
) -> Response {
    match prepare(route, params, query, request, options) {
        Ok(ctx) => execute(route, &ctx),
        Err(response) => response,
    }
}

/// The gate, the query names, the body and the tree, or the response that
/// stops the request.
fn prepare(
    route: &Route,
    params: Vec<(&'static str, String)>,
    query: &[(String, String)],
    request: &Request,
    options: &ServeOptions,
) -> Result<Ctx, Response> {
    if !allowed(route.gate, options) {
        return Err(forbidden(route.gate));
    }
    check_query(route, query).map_err(Response::failure)?;
    let body = body_object(route, request)?;
    check_tree(&body).map_err(Response::failure)?;
    let roots = roots(route, &params).map_err(Response::failure)?;
    Ok(Ctx {
        params,
        query: query.to_vec(),
        body,
        roots,
    })
}

/// The handler's envelope with the operation it answered.
fn execute(route: &Route, ctx: &Ctx) -> Response {
    let answer = match (route.handler)(ctx) {
        Ok(json) => Response::ok(json),
        Err(failure) => Response::failure(failure),
    };
    answer.with_header("x-operation-id", route.operation.to_owned())
}

/// Whether `gate` is open under `options`.
fn allowed(gate: Gate, options: &ServeOptions) -> bool {
    match gate {
        Gate::Read => true,
        Gate::Index => options.allow_index,
        Gate::Edit => options.allow_edit,
    }
}

/// Every query name is one the route declares.
fn check_query(route: &Route, query: &[(String, String)]) -> Result<(), Failure> {
    for (name, _) in query {
        if !route.query.contains(&name.as_str()) {
            return Err(unknown(&format!(
                "unknown query parameter; this route takes {}",
                list(route.query)
            )));
        }
    }
    Ok(())
}

/// The body is an object, and only a `POST` carries one.
fn body_object(route: &Route, request: &Request) -> Result<Map<String, Value>, Response> {
    if request.body.is_empty() {
        return Ok(Map::new());
    }
    if route.method != Method::Post {
        return Err(Response::failure(unknown("this route takes no body")));
    }
    let value: Value = serde_json::from_slice(&request.body)
        .map_err(|_| Response::failure(unknown("the body is not JSON")))?;
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(Response::failure(unknown(
            "the body must be one JSON object",
        ))),
    }
}

/// The tree comes from the key, never from a field.
fn check_tree(body: &Map<String, Value>) -> Result<(), Failure> {
    if body.contains_key("repo") {
        return Err(unknown(
            "the tree comes from the repo key, not a repo field",
        ));
    }
    Ok(())
}

/// The roots a route with a repo key names.
fn roots(route: &Route, params: &[(&'static str, String)]) -> Result<Option<Roots>, Failure> {
    if !route.has_key() {
        return Ok(None);
    }
    let key = param_value(params, "key").unwrap_or_default();
    let path = resolve(key)?;
    Roots::new(&[path])
        .map(Some)
        .map_err(|_| Failure::new(ErrorKind::NotFound, "no index for this key"))
}

/// The tree an index key names.
fn resolve(key: &str) -> Result<PathBuf, Failure> {
    if !ops::registry::is_key(key) {
        return Err(unknown("the repo key is not a registry key"));
    }
    ops::registry::root_of_key(Path::new(key))
        .ok_or_else(|| Failure::new(ErrorKind::NotFound, "no index for this key"))
}

/// The value of parameter `name`.
fn param_value<'a>(params: &'a [(&'static str, String)], name: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(seen, _)| *seen == name)
        .map(|(_, value)| value.as_str())
}

/// Joins names for a message.
fn list(names: &[&str]) -> String {
    if names.is_empty() {
        return "no query parameters".to_owned();
    }
    names.join(", ")
}

/// Runs `op` on `request`, or hands back the failure that stopped it.
fn run<R, T: Serialize>(
    request: Result<R, Failure>,
    op: impl FnOnce(&R) -> Result<Reply<T>, Failure>,
) -> Result<String, Failure> {
    let request = request?;
    envelope_of(op(&request))
}

/// The envelope line for `result`. A failure stays a failure, so the
/// router can answer with its kind's status rather than `200`.
fn envelope_of<T: Serialize>(result: Result<Reply<T>, Failure>) -> Result<String, Failure> {
    let (json, _exit) = ops::envelope(Ok(result?));
    json.map_err(|_| unknown("the reply could not be encoded"))
}

impl Ctx {
    /// The body object, already parsed.
    fn body(&self) -> &Map<String, Value> {
        &self.body
    }

    /// The tree, when the route names one.
    fn roots(&self) -> Result<&Roots, Failure> {
        self.roots
            .as_ref()
            .ok_or_else(|| unknown("this route names no tree"))
    }

    /// The tree's path.
    fn repo(&self) -> Result<PathBuf, Failure> {
        self.roots()?.root(None)
    }

    /// The path parameter `name`.
    fn param(&self, name: &str) -> &str {
        param_value(&self.params, name).unwrap_or_default()
    }

    /// The query as tool arguments, renaming the names in `rename`.
    fn query_arguments(&self, rename: &[(&str, &str)]) -> Result<Map<String, Value>, Failure> {
        let mut arguments = Map::new();
        for (name, value) in &self.query {
            let key = rename
                .iter()
                .find(|(from, _)| from == name)
                .map_or(name.as_str(), |(_, to)| to);
            arguments.insert(key.to_owned(), typed(name, value)?);
        }
        Ok(arguments)
    }

    /// The query as tool arguments, plus one path parameter.
    fn arguments(&self, param: &str, argument: &str) -> Result<Map<String, Value>, Failure> {
        let mut arguments = self.query_arguments(&[])?;
        arguments.insert(
            argument.to_owned(),
            Value::String(self.param(param).to_owned()),
        );
        Ok(arguments)
    }
}

/// One query value as the JSON type its name carries.
fn typed(name: &str, value: &str) -> Result<Value, Failure> {
    if INTEGERS.contains(&name) {
        let number: u64 = value
            .parse()
            .map_err(|_| unknown(&format!("{name} must be an integer")))?;
        return Ok(Value::from(number));
    }
    if DECIMALS.contains(&name) {
        let number: f64 = value
            .parse()
            .map_err(|_| unknown(&format!("{name} must be a number")))?;
        if !number.is_finite() {
            return Err(unknown(&format!("{name} must be finite")));
        }
        return Ok(Value::from(number));
    }
    if FLAGS.contains(&name) {
        return Ok(Value::from(flag(name, value)?));
    }
    if LISTS.contains(&name) {
        return Ok(Value::Array(vec![Value::String(value.to_owned())]));
    }
    Ok(Value::String(value.to_owned()))
}

/// A query flag: `true`/`1` or `false`/`0`.
fn flag(name: &str, value: &str) -> Result<bool, Failure> {
    match value {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => Err(unknown(&format!("{name} must be true or false"))),
    }
}

/// A body field as an integer.
fn number(body: &Map<String, Value>, name: &str) -> Result<Option<u64>, Failure> {
    match body.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| unknown(&format!("{name} must be an integer"))),
    }
}

/// A body field as a decimal.
fn decimal(body: &Map<String, Value>, name: &str) -> Result<Option<f64>, Failure> {
    match body.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_f64()
            .map(Some)
            .ok_or_else(|| unknown(&format!("{name} must be a number"))),
    }
}

/// A body field as a boolean.
fn boolean(body: &Map<String, Value>, name: &str) -> Result<Option<bool>, Failure> {
    match body.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_bool()
            .map(Some)
            .ok_or_else(|| unknown(&format!("{name} must be true or false"))),
    }
}

/// A body field as a string.
fn text(body: &Map<String, Value>, name: &str) -> Result<Option<String>, Failure> {
    match body.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_str()
            .map(|text| Some(text.to_owned()))
            .ok_or_else(|| unknown(&format!("{name} must be a string"))),
    }
}

/// A body field as a list of strings.
fn strings(body: &Map<String, Value>, name: &str) -> Result<Vec<String>, Failure> {
    match body.get(name) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| unknown(&format!("{name} must be a list of strings")))
            })
            .collect(),
        Some(_) => Err(unknown(&format!("{name} must be a list of strings"))),
    }
}

/// Every body field is one the operation takes.
fn check_keys(body: &Map<String, Value>, allowed: &[&str]) -> Result<(), Failure> {
    for key in body.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(unknown(&format!(
                "unknown field; this route takes {}",
                list(allowed)
            )));
        }
    }
    Ok(())
}

/// The body with `drop` removed, as a new object.
fn without(body: &Map<String, Value>, drop: &[&str]) -> Map<String, Value> {
    let mut copy = body.clone();
    for name in drop {
        copy.remove(*name);
    }
    copy
}

/// A usage failure for a bad request.
fn unknown(message: &str) -> Failure {
    Failure::new(ErrorKind::Usage, message)
}

/// The response for a route whose flag is off.
fn forbidden(gate: Gate) -> Response {
    let flag = match gate {
        Gate::Edit => "--allow-edit",
        Gate::Index => "--allow-index",
        Gate::Read => "nothing",
    };
    Response::failure(unknown(&format!("this route needs {flag}"))).with_status(403)
}

/// `401` with the challenge a bearer token needs.
fn unauthorized() -> Response {
    Response::failure(unknown("the request carries no valid bearer token"))
        .with_status(401)
        .with_header("www-authenticate", "Bearer".to_owned())
}

/// `405` with the methods that answer for the path.
fn method_not_allowed(allow: &[&str]) -> Response {
    Response::failure(unknown("this method does not answer this path"))
        .with_status(405)
        .with_header("allow", allow.join(", "))
}

/// `404` for a path no route names.
fn not_found() -> Response {
    Response::failure(unknown("no route names this path")).with_status(404)
}

fn health(_ctx: &Ctx) -> Result<String, Failure> {
    envelope_of(ops::doctor(&ops::DoctorRequest))
}

fn version(_ctx: &Ctx) -> Result<String, Failure> {
    envelope_of(ops::version(&ops::VersionRequest))
}

fn openapi_document(_ctx: &Ctx) -> Result<String, Failure> {
    Ok(openapi::document().to_owned())
}

fn repos_list(_ctx: &Ctx) -> Result<String, Failure> {
    envelope_of(ops::registry::list())
}

fn status(ctx: &Ctx) -> Result<String, Failure> {
    let arguments = ctx.query_arguments(&[])?;
    run(tools::status_request(&arguments, ctx.roots()?), ops::status)
}

fn find(ctx: &Ctx) -> Result<String, Failure> {
    let arguments = ctx.query_arguments(&[("q", "query")])?;
    run(tools::find_request(&arguments, ctx.roots()?), ops::find)
}

fn show(ctx: &Ctx) -> Result<String, Failure> {
    let arguments = ctx.arguments("sym", "symbol")?;
    run(tools::show_request(&arguments, ctx.roots()?), ops::show)
}

fn callers(ctx: &Ctx) -> Result<String, Failure> {
    let arguments = ctx.arguments("sym", "symbol")?;
    run(tools::calls_request(&arguments, ctx.roots()?), ops::callers)
}

fn callees(ctx: &Ctx) -> Result<String, Failure> {
    let arguments = ctx.arguments("sym", "symbol")?;
    run(tools::calls_request(&arguments, ctx.roots()?), ops::callees)
}

fn cycles(ctx: &Ctx) -> Result<String, Failure> {
    let arguments = ctx.query_arguments(&[])?;
    run(
        tools::cycles_request(&arguments, ctx.roots()?),
        ops::dispatch_cycles,
    )
}

fn rank(ctx: &Ctx) -> Result<String, Failure> {
    let arguments = ctx.query_arguments(&[])?;
    run(tools::rank_request(&arguments, ctx.roots()?), ops::rank)
}

fn graph(ctx: &Ctx) -> Result<String, Failure> {
    let arguments = ctx.query_arguments(&[])?;
    run(tools::graph_request(&arguments, ctx.roots()?), ops::graph)
}

fn path(ctx: &Ctx) -> Result<String, Failure> {
    let arguments = ctx.query_arguments(&[])?;
    run(
        tools::path_request(&arguments, ctx.roots()?),
        ops::symbol_path,
    )
}

fn cochange(ctx: &Ctx) -> Result<String, Failure> {
    let mut arguments = ctx.arguments("path", "file")?;
    // `count=true` is the CLI's `--count`, which is MCP's `mode: count`.
    if let Some(count) = arguments.remove("count")
        && count.as_bool().unwrap_or(false)
    {
        arguments.insert("mode".to_owned(), Value::String("count".to_owned()));
    }
    let roots = ctx.roots()?;
    match tools::cochange_request(&arguments, roots)? {
        (request, true) => run(Ok(tools::count_request(request)), ops::cochange_count),
        (request, false) => run(Ok(request), ops::cochange),
    }
}

fn impact(ctx: &Ctx) -> Result<String, Failure> {
    let roots = ctx.roots()?;
    let diff = ctx
        .body()
        .get("diff")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut arguments = without(ctx.body(), &["diff"]);
    if !diff {
        return run(tools::impact_request(&arguments, roots), ops::impact);
    }
    if let Some(summary) = arguments.remove("summary") {
        arguments.insert("summary_only".to_owned(), summary);
    }
    run(tools::diff_request(&arguments, roots), ops::impact_diff)
}

/// `POST /order`: the work-tree diff order, always with the diff walk.
fn order(ctx: &Ctx) -> Result<String, Failure> {
    let body = ctx.body();
    check_keys(
        body,
        &[
            "against",
            "depth",
            "min_confidence",
            "no_tests",
            "allow_stale",
            "limit",
            "max_tokens",
        ],
    )?;
    let options = order_options(body)?;
    let request = OrderRequest {
        against: text(body, "against")?,
        repo: ctx.repo()?,
        options,
        allow_stale: boolean(body, "allow_stale")?.unwrap_or(false),
        limit: number(body, "limit")?,
        max_tokens: number(body, "max_tokens")?,
    };
    envelope_of(ops::dispatch_order(true, request).reply)
}

/// The walk options an order body names.
fn order_options(body: &Map<String, Value>) -> Result<ImpactOptions, Failure> {
    Ok(ImpactOptions {
        max_depth: depth(body)?,
        min_confidence: decimal(body, "min_confidence")?
            .unwrap_or(ImpactOptions::default().min_confidence),
        include_tests: !boolean(body, "no_tests")?.unwrap_or(false),
    })
}

/// The `depth` of an impact walk, 1 to 5.
fn depth(body: &Map<String, Value>) -> Result<u8, Failure> {
    let default = ImpactOptions::default().max_depth;
    let Some(value) = number(body, "depth")? else {
        return Ok(default);
    };
    u8::try_from(value).map_err(|_| unknown("depth must be 1 to 5"))
}

fn facts(ctx: &Ctx) -> Result<String, Failure> {
    let body = ctx.body();
    check_keys(
        body,
        &["kind", "lang", "path", "visibility", "limit", "max_tokens"],
    )?;
    let kind = ops::parse_facts_kind(text(body, "kind")?.as_deref().unwrap_or("summary"))?;
    let request = FactsRequest {
        kind,
        lang: text(body, "lang")?,
        path_prefix: text(body, "path")?,
        visibility: strings(body, "visibility")?,
        repo: ctx.repo()?,
        limit: number(body, "limit")?,
        max_tokens: number(body, "max_tokens")?,
    };
    envelope_of(ops::dispatch_facts(request))
}

fn map(ctx: &Ctx) -> Result<String, Failure> {
    run(tools::map_request(ctx.body(), ctx.roots()?), ops::map)
}

fn index(ctx: &Ctx) -> Result<String, Failure> {
    let body = ctx.body();
    check_keys(body, &["cochange_days", "cochange_commits"])?;
    let request = IndexRequest {
        path: ctx.repo()?,
        window: window(body)?,
    };
    run(Ok(request), ops::index)
}

/// The co-change window, defaulted.
fn window(body: &Map<String, Value>) -> Result<phantom_fractal_git::Window, Failure> {
    let days = match number(body, "cochange_days")? {
        Some(value) => u32::try_from(value).map_err(|_| unknown("cochange_days is too large"))?,
        None => phantom_fractal_git::Window::DEFAULT_DAYS,
    };
    let max_commits = match number(body, "cochange_commits")? {
        Some(value) => {
            u32::try_from(value).map_err(|_| unknown("cochange_commits is too large"))?
        }
        None => phantom_fractal_git::Window::DEFAULT_COMMITS,
    };
    Ok(phantom_fractal_git::Window { days, max_commits })
}

fn repos_remove(ctx: &Ctx) -> Result<String, Failure> {
    let key = ctx.param("key").to_owned();
    envelope_of(ops::registry::remove(&key))
}

fn edit(ctx: &Ctx) -> Result<String, Failure> {
    let body = without(ctx.body(), &["op"]);
    check_keys(&body, &["symbol", "body", "dry_run", "reindex"])?;
    let operation = text(ctx.body(), "op")?
        .ok_or_else(|| unknown("op is required: replace, insert-after or delete"))?;
    let kind = edit_kind(&operation)?;
    run(
        tools::edit_request(&body, ctx.roots()?, kind),
        edit::dispatch_edit,
    )
}

/// The single edit `op` names.
fn edit_kind(op: &str) -> Result<tools::EditKind, Failure> {
    match op {
        "replace" => Ok(tools::EditKind::Replace),
        "insert-after" => Ok(tools::EditKind::InsertAfter),
        "delete" => Ok(tools::EditKind::Delete),
        _ => Err(unknown("op must be replace, insert-after or delete")),
    }
}

fn edit_rename(ctx: &Ctx) -> Result<String, Failure> {
    run(
        tools::rename_request(ctx.body(), ctx.roots()?),
        edit::rename::dispatch_rename,
    )
}

fn edit_batch(ctx: &Ctx) -> Result<String, Failure> {
    run(
        tools::batch_request(ctx.body(), ctx.roots()?),
        edit::dispatch_edit,
    )
}

fn checkpoint_list(ctx: &Ctx) -> Result<String, Failure> {
    checkpoint(ctx, CheckpointAction::List)
}

fn checkpoint_show(ctx: &Ctx) -> Result<String, Failure> {
    checkpoint(
        ctx,
        CheckpointAction::Show {
            id: ctx.param("id").to_owned(),
        },
    )
}

fn checkpoint_rollback(ctx: &Ctx) -> Result<String, Failure> {
    let body = ctx.body();
    check_keys(body, &["force", "reindex"])?;
    checkpoint(
        ctx,
        CheckpointAction::Rollback {
            id: ctx.param("id").to_owned(),
            force: boolean(body, "force")?.unwrap_or(false),
            reindex: boolean(body, "reindex")?.unwrap_or(false),
        },
    )
}

fn checkpoint_prune(ctx: &Ctx) -> Result<String, Failure> {
    // A DELETE carries no body, so its limits are query parameters.
    let arguments = ctx.query_arguments(&[])?;
    checkpoint(
        ctx,
        CheckpointAction::Prune {
            max_count: arguments.get("max_count").and_then(Value::as_u64),
            max_age_days: arguments.get("max_age_days").and_then(Value::as_u64),
        },
    )
}

/// One checkpoint request on the route's tree.
fn checkpoint(ctx: &Ctx, action: CheckpointAction) -> Result<String, Failure> {
    run(
        Ok(CheckpointRequest {
            action,
            repo: ctx.repo()?,
        }),
        edit::dispatch_checkpoint,
    )
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::path::{Path, PathBuf};

    use serde_json::json;

    use super::*;
    use crate::ops::{self, IndexRequest};

    const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/impact");

    /// A short scratch root: a data directory under a long temp path can
    /// push a socket path past the platform's `sun_path`.
    fn scratch_root() -> PathBuf {
        PathBuf::from("/tmp")
    }

    /// A copied fixture, indexed in-process, and its key.
    struct Fixture {
        dir: PathBuf,
        key: String,
    }

    impl Fixture {
        fn new(label: &str) -> Self {
            let dir = scratch_root().join(format!(
                "phantom-route-{label}-{}-{}",
                std::process::id(),
                label.len()
            ));
            drop(std::fs::remove_dir_all(&dir));
            let repo = dir.join("repo");
            copy(Path::new(FIXTURE), &repo);
            let request = IndexRequest {
                path: repo.clone(),
                window: phantom_fractal_git::Window {
                    days: phantom_fractal_git::Window::DEFAULT_DAYS,
                    max_commits: phantom_fractal_git::Window::DEFAULT_COMMITS,
                },
            };
            ops::index(&request).expect("the fixture indexes");
            let database = phantom_fractal_store::index_database_path(&repo);
            let key = database
                .parent()
                .and_then(Path::file_name)
                .and_then(std::ffi::OsStr::to_str)
                .expect("a key")
                .to_owned();
            Self { dir, key }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            drop(ops::registry::remove_with(
                &self.key,
                ops::registry::Removal::Force,
            ));
            drop(std::fs::remove_dir_all(&self.dir));
        }
    }

    /// Copies `from` to `to`.
    fn copy(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).expect("dir");
        for entry in std::fs::read_dir(from).expect("read") {
            let entry = entry.expect("entry");
            let target = to.join(entry.file_name());
            if entry.file_type().expect("type").is_dir() {
                copy(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).expect("copy");
            }
        }
    }

    /// One request through the router, in process.
    fn ask(options: &ServeOptions, method: &str, target: &str, body: &str) -> Response {
        let request = format!(
            "{method} {target} HTTP/1.1\r\nhost: localhost\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        );
        let mut reader = Cursor::new(request.into_bytes());
        answer(&mut reader, options, None).0
    }

    impl Response {
        fn header(&self, name: &str) -> Option<&str> {
            self.extra
                .iter()
                .find(|(seen, _)| *seen == name)
                .map(|(_, value)| value.as_str())
        }

        fn kind(&self) -> Option<String> {
            let envelope: Value = serde_json::from_str(&self.body).ok()?;
            envelope
                .pointer("/error/kind")
                .and_then(Value::as_str)
                .map(str::to_owned)
        }
    }

    fn opened() -> ServeOptions {
        ServeOptions {
            allow_index: true,
            allow_edit: true,
            ..ServeOptions::default()
        }
    }

    fn closed() -> ServeOptions {
        ServeOptions::default()
    }

    /// The body a route needs to dispatch.
    fn body(operation: &str) -> String {
        match operation {
            "impact.symbol" => json!({ "symbol": "one" }).to_string(),
            "facts.query" => json!({}).to_string(),
            "order.diff" => json!({}).to_string(),
            "map.render" => json!({ "budget": 300 }).to_string(),
            "index.run" => json!({}).to_string(),
            "edit.replace" => {
                json!({ "op": "replace", "symbol": "one", "body": "x", "dry_run": true })
                    .to_string()
            }
            "edit.rename" => {
                json!({ "symbol": "one", "new_name": "uno", "apply": false }).to_string()
            }
            "edit.batch" => json!({ "edits": [], "dry_run": true }).to_string(),
            "checkpoint.rollback" => json!({ "force": false }).to_string(),
            _ => String::new(),
        }
    }

    /// The target a route needs to dispatch.
    fn target(route: &Route, key: &str) -> String {
        let mut text = String::new();
        for seg in route.path {
            text.push('/');
            match seg {
                Seg::Lit(name) => text.push_str(name),
                Seg::Param("key") => text.push_str(key),
                Seg::Param("sym") => text.push_str("one"),
                Seg::Param("id") => text.push_str("absent"),
                Seg::Param(_) | Seg::Rest(_) => {
                    text.push_str("engine/src/lib.rs");
                }
            }
        }
        if route.operation == "symbols.find" {
            text.push_str("?q=one");
        }
        if route.operation == "graph.path" {
            text.push_str("?from=one&to=three");
        }
        if route.operation == "checkpoint.prune" {
            text.push_str("?max_count=10");
        }
        text
    }

    #[test]
    fn a_route_says_which_query_names_it_takes() {
        let options = closed();
        let bare = ask(&options, "GET", "/v1/health?bogus=1", "");
        assert!(bare.body.contains("no query parameters"), "{}", bare.body);
        let fixture = Fixture::new("names");
        let named = ask(
            &opened(),
            "GET",
            &format!("/v1/repos/{}/symbols?bogus=1", fixture.key),
            "",
        );
        assert!(named.body.contains("q, max_tokens"), "{}", named.body);
    }

    #[test]
    fn an_order_body_names_the_walk_options() {
        let default = order_options(&Map::new()).expect("the defaults");
        assert!(default.include_tests, "tests count unless left out");
        let body = json!({ "no_tests": true, "depth": 2, "min_confidence": 0.5 });
        let options = order_options(body.as_object().expect("an object")).expect("the body");
        assert!(!options.include_tests, "no_tests leaves them out");
        assert_eq!(options.max_depth, 2);
        assert!((options.min_confidence - 0.5).abs() < f64::EPSILON);
    }

    #[test]
    fn a_depth_and_a_window_keep_what_they_are_given() {
        let body = json!({ "depth": 3, "cochange_days": 7, "cochange_commits": 9 });
        let body = body.as_object().expect("an object").clone();
        assert_eq!(depth(&body).expect("a depth"), 3);
        assert_eq!(
            depth(&Map::new()).expect("the default"),
            ImpactOptions::default().max_depth
        );
        assert!(
            depth(
                &json!({ "depth": 300 })
                    .as_object()
                    .expect("an object")
                    .clone()
            )
            .is_err()
        );
        let windowed = window(&body).expect("a window");
        assert_eq!(windowed.days, 7);
        assert_eq!(windowed.max_commits, 9);
        let default = window(&Map::new()).expect("the default window");
        assert_eq!(default.days, phantom_fractal_git::Window::DEFAULT_DAYS);
    }

    /// One route's answer: it matched, it is not a server error, and its
    /// body is a real document rather than a constant.
    fn check_route(route: &Route, fixture: &Fixture, options: &ServeOptions) {
        let path = target(route, &fixture.key);
        let answer = ask(options, route.method_name(), &path, &body(route.operation));
        assert_eq!(
            answer.header("x-operation-id"),
            Some(route.operation),
            "{} {path}: {}",
            route.method_name(),
            answer.body
        );
        assert!(
            answer.status < 500,
            "{} {path}: {}",
            route.method_name(),
            answer.body
        );
        let document: Value = serde_json::from_str(&answer.body).unwrap_or(Value::Null);
        assert!(
            !document.is_null(),
            "{} {path} is not JSON: {}",
            route.method_name(),
            answer.body
        );
        if route.operation == "system.openapi" {
            assert_eq!(
                document.pointer("/openapi").and_then(Value::as_str),
                Some("3.1.0"),
                "{path}"
            );
        } else {
            assert_eq!(
                document.pointer("/schema").and_then(Value::as_u64),
                Some(1),
                "{} {path}: {}",
                route.method_name(),
                answer.body
            );
        }
    }

    #[test]
    fn every_route_dispatches_in_process() {
        let fixture = Fixture::new("every");
        let options = opened();
        for route in routes() {
            // The delete route is covered by its own test: it removes the
            // index every later row needs.
            if route.operation == "repos.remove" {
                continue;
            }
            check_route(route, &fixture, &options);
        }
    }

    #[test]
    fn every_read_route_answers_a_get_with_a_name() {
        let fixture = Fixture::new("reads");
        let options = opened();
        for (operation, rest, expected) in [
            ("symbols.find", "symbols?q=one", 200),
            ("symbols.show", "symbols/one", 200),
            ("symbols.callers", "symbols/one/callers", 200),
            ("symbols.callees", "symbols/one/callees", 200),
            ("repo.status", "status", 200),
            ("graph.cycles", "cycles", 200),
            ("rank.top", "rank", 200),
            ("graph.snapshot", "graph", 200),
            ("cochange.file", "cochange/engine/src/lib.rs", 200),
            ("graph.path", "path?from=one&to=three", 200),
        ] {
            let path = format!("/v1/repos/{}/{rest}", fixture.key);
            let answer = ask(&options, "GET", &path, "");
            assert_eq!(answer.status, expected, "{operation}: {}", answer.body);
            assert_eq!(answer.header("x-operation-id"), Some(operation));
        }
    }

    #[test]
    fn a_post_body_reaches_its_operation() {
        let fixture = Fixture::new("posts");
        let options = opened();
        let prefix = format!("/v1/repos/{}", fixture.key);
        for (rest, body, operation) in [
            ("impact", r#"{"symbol":"one"}"#, "impact.symbol"),
            ("impact", r#"{"diff":true}"#, "impact.symbol"),
            ("facts", r#"{"kind":"summary"}"#, "facts.query"),
            (
                "facts",
                r#"{"kind":"items","visibility":["pub"]}"#,
                "facts.query",
            ),
            ("order", "{}", "order.diff"),
            ("map", r#"{"budget":300,"detail":"files"}"#, "map.render"),
        ] {
            let answer = ask(&options, "POST", &format!("{prefix}/{rest}"), body);
            assert_eq!(
                answer.header("x-operation-id"),
                Some(operation),
                "{rest} {body}"
            );
            assert!(answer.status < 500, "{rest} {body}: {}", answer.body);
        }
    }

    #[test]
    fn a_closed_gate_is_403_for_its_own_routes() {
        let fixture = Fixture::new("gate");
        let options = closed();
        let prefix = format!("/v1/repos/{}", fixture.key);
        for (method, rest) in [
            ("POST", "index"),
            ("POST", "edits"),
            ("POST", "edits/rename"),
            ("POST", "edits/batch"),
            ("GET", "checkpoints"),
            ("GET", "checkpoints/absent"),
            ("POST", "checkpoints/absent/rollback"),
            ("DELETE", "checkpoints"),
            ("DELETE", ""),
        ] {
            let target = if rest.is_empty() {
                prefix.clone()
            } else {
                format!("{prefix}/{rest}")
            };
            let answer = ask(&options, method, &target, "");
            assert_eq!(answer.status, 403, "{method} {target}: {}", answer.body);
            assert_eq!(answer.kind(), Some("usage".to_owned()));
        }
    }

    #[test]
    fn a_key_is_a_registry_key_and_a_missing_one_is_404() {
        let options = closed();
        let not_a_key = ask(&options, "GET", "/v1/repos/nope/status", "");
        assert_eq!(not_a_key.status, 400, "{}", not_a_key.body);
        let absent = ask(&options, "GET", "/v1/repos/absent-00000000/status", "");
        assert_eq!(absent.status, 404, "{}", absent.body);
        assert_eq!(absent.kind(), Some("not_found".to_owned()));
    }

    #[test]
    fn a_malformed_request_is_a_usage_failure() {
        let options = closed();
        let unknown = ask(&options, "GET", "/v1/health?bogus=1", "");
        assert_eq!(unknown.status, 400, "{}", unknown.body);
        let repeated = ask(&options, "GET", "/v1/health?bogus=1&bogus=2", "");
        assert_eq!(repeated.status, 400, "{}", repeated.body);
        let nameless = ask(&options, "GET", "/v1/health?=1", "");
        assert_eq!(nameless.status, 400, "{}", nameless.body);
        let cut = ask(&options, "GET", "/v1/health?bogus", "");
        assert_eq!(cut.status, 400, "{}", cut.body);
    }

    #[test]
    fn a_body_must_be_one_json_object_on_a_post() {
        let fixture = Fixture::new("body");
        let options = opened();
        let target = format!("/v1/repos/{}/map", fixture.key);
        let not_json = ask(&options, "POST", &target, "nope");
        assert_eq!(not_json.status, 400, "{}", not_json.body);
        let not_object = ask(&options, "POST", &target, "[]");
        assert_eq!(not_object.status, 400, "{}", not_object.body);
        let unknown = ask(&options, "POST", &target, r#"{"budget":10,"bogus":1}"#);
        assert_eq!(unknown.status, 400, "{}", unknown.body);
        let tree = ask(&options, "POST", &target, r#"{"budget":10,"repo":"/etc"}"#);
        assert_eq!(tree.status, 400, "{}", tree.body);
        let on_get = ask(&options, "GET", "/v1/health", "{}");
        assert_eq!(on_get.status, 400, "{}", on_get.body);
    }

    #[test]
    fn a_query_value_is_typed_by_its_name() {
        assert_eq!(typed("limit", "5").expect("integer"), json!(5));
        assert!(typed("limit", "x").is_err());
        assert_eq!(typed("min_lift", "1.5").expect("decimal"), json!(1.5));
        assert!(typed("min_lift", "x").is_err());
        assert!(typed("min_lift", "inf").is_err());
        assert_eq!(typed("source", "true").expect("flag"), json!(true));
        assert_eq!(typed("source", "1").expect("flag"), json!(true));
        assert_eq!(typed("source", "false").expect("flag"), json!(false));
        assert_eq!(typed("source", "0").expect("flag"), json!(false));
        assert!(typed("source", "yes").is_err());
        assert_eq!(typed("focus", "src").expect("list"), json!(["src"]));
        assert_eq!(typed("kind", "calls").expect("string"), json!("calls"));
    }

    #[test]
    fn a_body_field_is_read_or_refused() {
        let body = json!({
            "number": 3,
            "text": "value",
            "flag": true,
            "list": ["a", "b"],
            "wrong_number": "x",
            "wrong_text": 1,
            "wrong_flag": "yes",
            "wrong_list": [1]
        });
        let body = body.as_object().expect("an object").clone();
        assert_eq!(number(&body, "number").expect("reads"), Some(3));
        assert_eq!(number(&body, "absent").expect("absent"), None);
        assert!(number(&body, "wrong_number").is_err());
        assert_eq!(
            text(&body, "text").expect("reads"),
            Some("value".to_owned())
        );
        assert!(text(&body, "wrong_text").is_err());
        assert_eq!(boolean(&body, "flag").expect("reads"), Some(true));
        assert!(boolean(&body, "wrong_flag").is_err());
        assert_eq!(strings(&body, "list").expect("reads"), ["a", "b"]);
        assert_eq!(
            strings(&body, "absent").expect("absent"),
            Vec::<String>::new()
        );
        assert!(strings(&body, "wrong_list").is_err());
    }

    #[test]
    fn a_body_key_or_a_decimal_is_refused() {
        let body = json!({
            "number": 3,
            "text": "value",
            "flag": true,
            "list": ["a", "b"],
            "wrong_number": "x",
            "wrong_text": 1,
            "wrong_flag": "yes",
            "wrong_list": [1]
        });
        let body = body.as_object().expect("an object").clone();
        assert!(check_keys(&body, &["number"]).is_err());
        assert!(
            check_keys(
                &body,
                &[
                    "number",
                    "text",
                    "flag",
                    "list",
                    "wrong_number",
                    "wrong_text",
                    "wrong_flag",
                    "wrong_list"
                ]
            )
            .is_ok()
        );
        assert_eq!(decimal(&body, "wrong_number").ok().flatten(), None);
        let decimal_body = json!({ "min_confidence": 0.5, "min_lift": 2.5 });
        let decimal_body = decimal_body.as_object().expect("an object").clone();
        assert_eq!(
            decimal(&decimal_body, "min_confidence").expect("reads"),
            Some(0.5)
        );
        assert_eq!(
            decimal(&decimal_body, "min_lift").expect("reads"),
            Some(2.5)
        );
        assert_eq!(decimal(&Map::new(), "min_lift").expect("absent"), None);
    }

    #[test]
    fn a_pattern_is_rendered_and_matched() {
        for route in routes() {
            let text = pattern(route);
            assert!(text.starts_with("/v1/"), "{text}");
            let method = route.method_name();
            assert_eq!(
                pattern_for(&format!("{method} {text}")).as_deref(),
                Some(text.as_str()),
                "{method} {text}"
            );
        }
        assert!(pattern_for("GET /v1/nothing").is_none());
        assert!(pattern_for("no-space").is_none());
    }

    #[test]
    fn a_rest_segment_takes_the_whole_tail_and_needs_one() {
        let fixture = Fixture::new("rest");
        let options = opened();
        let nested = ask(
            &options,
            "GET",
            &format!("/v1/repos/{}/cochange/engine/src/lib.rs", fixture.key),
            "",
        );
        assert_eq!(nested.status, 200, "{}", nested.body);
        let empty = ask(
            &options,
            "GET",
            &format!("/v1/repos/{}/cochange", fixture.key),
            "",
        );
        assert_eq!(empty.status, 404, "no tail is no route");
    }

    #[test]
    fn a_head_is_answered_without_a_body() {
        let options = closed();
        let request = "HEAD /v1/version HTTP/1.1\r\nhost: x\r\n\r\n";
        let mut reader = Cursor::new(request.as_bytes().to_vec());
        let (response, body) = answer(&mut reader, &options, None);
        assert_eq!(body, http::Body::Head);
        assert_eq!(response.status, 200);
        assert!(response.body.contains("\"schema\":1"));
    }

    #[test]
    fn a_token_is_required_only_when_one_is_given() {
        let options = closed();
        let request = "GET /v1/version HTTP/1.1\r\nhost: x\r\n\r\n";
        let mut reader = Cursor::new(request.as_bytes().to_vec());
        let (response, _body) = answer(&mut reader, &options, Some("abc"));
        assert_eq!(response.status, 401);
        assert_eq!(response.header("www-authenticate"), Some("Bearer"));
        let with = "GET /v1/version HTTP/1.1\r\nhost: x\r\nauthorization: Bearer abc\r\n\r\n";
        let mut reader = Cursor::new(with.as_bytes().to_vec());
        let (response, _body) = answer(&mut reader, &options, Some("abc"));
        assert_eq!(response.status, 200);
        assert!(constant_time_eq(b"abcdef", b"abcdef"));
        assert!(!constant_time_eq(b"abcdef", b"abcdeF"));
        assert!(!constant_time_eq(b"abc", b"abcdef"));
        assert!(!constant_time_eq(b"abcdef", b"abc"));
    }

    #[test]
    fn a_remove_deletes_only_its_own_key() {
        let fixture = Fixture::new("remove");
        let options = opened();
        let removed = ask(
            &options,
            "DELETE",
            &format!("/v1/repos/{}", fixture.key),
            "",
        );
        assert_eq!(removed.status, 200, "{}", removed.body);
        let absent = ask(
            &options,
            "GET",
            &format!("/v1/repos/{}/status", fixture.key),
            "",
        );
        assert_eq!(absent.status, 404, "{}", absent.body);
    }

    #[test]
    fn an_edit_names_its_operation() {
        let fixture = Fixture::new("edit");
        let options = opened();
        let target = format!("/v1/repos/{}/edits", fixture.key);
        for op in ["replace", "insert-after", "delete"] {
            let body = if op == "delete" {
                json!({ "op": op, "symbol": "one", "dry_run": true }).to_string()
            } else {
                json!({ "op": op, "symbol": "one", "body": "x", "dry_run": true }).to_string()
            };
            let answer = ask(&options, "POST", &target, &body);
            assert_eq!(answer.status, 200, "{op}: {}", answer.body);
        }
        let unknown = ask(
            &options,
            "POST",
            &target,
            r#"{"op":"explode","symbol":"one"}"#,
        );
        assert_eq!(unknown.status, 400, "{}", unknown.body);
        let missing = ask(&options, "POST", &target, r#"{"symbol":"one"}"#);
        assert_eq!(missing.status, 400, "{}", missing.body);
    }
}
