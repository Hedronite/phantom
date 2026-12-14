//! JSON-RPC 2.0 messages and the MCP lifecycle methods.

use serde::Serialize;
use serde_json::{Map, Value, json};

use super::describe;
use super::frame::Line;
use super::prompts;
use super::roots::Roots;
use super::tools;

/// The supported protocol revisions, newest first: the `initialize`-based
/// revisions with structured tool results and without JSON-RPC batches.
pub(crate) const PROTOCOL_VERSIONS: [&str; 2] = ["2025-11-25", "2025-06-18"];

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;
const NOT_INITIALIZED: i64 = -32002;

/// One server's state across messages.
pub(crate) struct Server {
    allow: super::Allow,
    /// The trees the tools may use.
    roots: Roots,
    /// Set once an `initialize` request has been answered.
    initialized: bool,
}

impl Server {
    pub(crate) fn new(allow: super::Allow, roots: Roots) -> Self {
        Self {
            allow,
            roots,
            initialized: false,
        }
    }

    /// The reply line for one input line, or none for a notification, a
    /// client response, or a blank line.
    pub(crate) fn handle(&mut self, line: Line) -> Option<String> {
        match line {
            Line::Eof => None,
            Line::TooLong => Some(error(
                &Value::Null,
                INVALID_REQUEST,
                "message is over 1 MiB",
            )),
            Line::Text(bytes) => self.text(&bytes),
        }
    }

    /// The reply to one whole line of text: none for a blank one.
    fn text(&mut self, bytes: &[u8]) -> Option<String> {
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return None;
        }
        match serde_json::from_slice::<Value>(bytes) {
            Ok(message) => self.message(message),
            Err(_) => Some(error(&Value::Null, PARSE_ERROR, "parse error")),
        }
    }

    fn message(&mut self, message: Value) -> Option<String> {
        let Value::Object(message) = message else {
            return Some(not_an_object(&message));
        };
        let id = message.get("id");
        let method = message.get("method");
        // A client's response: this server sends no requests to answer.
        if is_response(&message) {
            return None;
        }
        let reply_id = id.filter(|id| valid_id(id)).unwrap_or(&Value::Null);
        if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Some(error(reply_id, INVALID_REQUEST, "jsonrpc must be \"2.0\""));
        }
        let Some(method) = method.and_then(Value::as_str) else {
            return Some(error(reply_id, INVALID_REQUEST, "method must be a string"));
        };
        self.reply_to(id, method, message.get("params"))
    }

    /// The reply to a well-formed message by its id: none for a
    /// notification, a refusal for an id that is not a string or a number,
    /// and the request's answer otherwise.
    fn reply_to(
        &mut self,
        id: Option<&Value>,
        method: &str,
        params: Option<&Value>,
    ) -> Option<String> {
        match id {
            // A notification gets no reply. `notifications/initialized`
            // changes nothing here, and the rest are ignored.
            None => None,
            Some(id) if !valid_id(id) => Some(error(
                &Value::Null,
                INVALID_REQUEST,
                "id must be a string or a number",
            )),
            Some(id) => Some(self.request(id, method, params)),
        }
    }

    fn request(&mut self, id: &Value, method: &str, params: Option<&Value>) -> String {
        if !self.initialized && !before_initialize(method) {
            return error(id, NOT_INITIALIZED, "server not initialized");
        }
        let empty = Map::new();
        let Some(params) = object(params, &empty) else {
            return error(id, INVALID_PARAMS, "params must be an object");
        };
        self.dispatch(id, method, params)
    }

    /// The answer to method `method`.
    fn dispatch(&mut self, id: &Value, method: &str, params: &Map<String, Value>) -> String {
        match method {
            "initialize" => {
                self.initialized = true;
                result(id, &initialize(params))
            }
            "ping" => result(id, &json!({})),
            "tools/list" | "tools/call" => self.tool_method(id, method, params),
            "prompts/list" => result(id, &prompts::list()),
            "prompts/get" => prompt_reply(id, prompts::get(params)),
            _ => error(id, METHOD_NOT_FOUND, "method not found"),
        }
    }

    /// `tools/list` or `tools/call`.
    fn tool_method(&self, id: &Value, method: &str, params: &Map<String, Value>) -> String {
        if method == "tools/call" {
            return self.call(id, params);
        }
        result(id, &json!({ "tools": tools::list(self.allow) }))
    }

    fn call(&self, id: &Value, params: &Map<String, Value>) -> String {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return error(id, INVALID_PARAMS, "tool name must be a string");
        };
        let empty = Map::new();
        let Some(arguments) = object(params.get("arguments"), &empty) else {
            return error(id, INVALID_PARAMS, "arguments must be an object");
        };
        tool_reply(id, tools::call(name, arguments, self.allow, &self.roots))
    }
}

/// The reply to a message that is not a JSON object.
fn not_an_object(message: &Value) -> String {
    let text = if message.is_array() {
        "batches are not supported"
    } else {
        "a message must be a JSON object"
    };
    error(&Value::Null, INVALID_REQUEST, text)
}

/// True for a client's response: no method, and a result or an error.
fn is_response(message: &Map<String, Value>) -> bool {
    !message.contains_key("method")
        && (message.contains_key("result") || message.contains_key("error"))
}

/// True for the methods a server answers before `initialize`.
fn before_initialize(method: &str) -> bool {
    method == "initialize" || method == "ping"
}

/// `value` as an object: `empty` when it is absent, none when it is
/// anything but an object.
fn object<'a>(
    value: Option<&'a Value>,
    empty: &'a Map<String, Value>,
) -> Option<&'a Map<String, Value>> {
    match value {
        None => Some(empty),
        Some(Value::Object(map)) => Some(map),
        Some(_) => None,
    }
}

/// The reply to a tool call: its result, the refusal of an unknown tool,
/// or the internal error of a result that could not be encoded.
fn tool_reply(id: &Value, outcome: Option<Result<tools::Outcome, ()>>) -> String {
    match outcome {
        Some(Ok(outcome)) => tool_result(id, &outcome),
        Some(Err(())) => error(id, INTERNAL_ERROR, "the result could not be encoded"),
        None => error(id, INVALID_PARAMS, "unknown tool"),
    }
}

/// The reply to `prompts/get`: its result, or the invalid-params error the
/// prompt module names.
fn prompt_reply(id: &Value, outcome: Result<Value, String>) -> String {
    match outcome {
        Ok(answer) => result(id, &answer),
        Err(message) => error(id, INVALID_PARAMS, &message),
    }
}

/// A request id must be a string or a number. Null is refused.
fn valid_id(id: &Value) -> bool {
    id.is_string() || id.is_number()
}

/// The `initialize` result: the requested revision when it is supported,
/// else the newest supported one.
fn initialize(params: &Map<String, Value>) -> Value {
    let requested = params.get("protocolVersion").and_then(Value::as_str);
    let version = PROTOCOL_VERSIONS
        .into_iter()
        .find(|version| Some(*version) == requested)
        .unwrap_or(PROTOCOL_VERSIONS[0]);
    json!({
        "protocolVersion": version,
        "capabilities": {
            "tools": { "listChanged": false },
            "prompts": { "listChanged": false },
        },
        "serverInfo": { "name": "phantom-fractal", "version": env!("CARGO_PKG_VERSION") },
        "instructions": describe::INSTRUCTIONS,
    })
}

fn result(id: &Value, result: &Value) -> String {
    compact(&json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

fn error(id: &Value, code: i64, message: &str) -> String {
    compact(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    }))
}

/// A `tools/call` result. The envelope is spliced in as the command line
/// printed it, so `structuredContent` keeps its bytes and key order, and
/// the one text item is that same line.
fn tool_result(id: &Value, outcome: &tools::Outcome) -> String {
    format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{\"content\":[{{\"type\":\"text\",\"text\":{}}}],\
         \"structuredContent\":{},\"isError\":{}}}}}",
        compact(id),
        compact(&outcome.envelope),
        outcome.envelope,
        outcome.is_error,
    )
}

/// One line of JSON. Encoding a JSON value or a string cannot fail.
fn compact(value: &impl Serialize) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "null".to_owned())
}
