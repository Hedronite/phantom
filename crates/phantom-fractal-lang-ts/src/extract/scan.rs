//! Iterative reference scan with visit and stack depth caps.

use std::collections::HashMap;

use phantom_fractal_lang::{Caller, Extract, Import, RefKind, Reference, Visibility};
use tree_sitter::Node;

use super::detail::{callable_value_node, node_text, start_col, start_line};
use crate::ban_match::is_eval_or_function_callee;

#[derive(Clone, Copy)]
pub(crate) struct ScanLimits {
    max_visits: usize,
    max_stack_depth: usize,
}

std::thread_local! {
    static TEST_SCAN_LIMITS: std::cell::Cell<Option<ScanLimits>> = const { std::cell::Cell::new(None) };
}

const MAX_VISITS: usize = 8_388_608;
const MAX_STACK_DEPTH: usize = 131_072;

#[allow(dead_code)]
#[doc(hidden)]
pub fn with_test_scan_limits<R>(
    max_visits: usize,
    max_stack_depth: usize,
    run: impl FnOnce() -> R,
) -> R {
    struct Restore(Option<ScanLimits>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_SCAN_LIMITS.with(|cell| cell.set(self.0));
        }
    }
    let previous = TEST_SCAN_LIMITS.with(|cell| {
        cell.replace(Some(ScanLimits {
            max_visits,
            max_stack_depth,
        }))
    });
    let _restore = Restore(previous);
    run()
}

fn default_limits() -> ScanLimits {
    TEST_SCAN_LIMITS
        .with(|cell| cell.get())
        .unwrap_or(ScanLimits {
            max_visits: MAX_VISITS,
            max_stack_depth: MAX_STACK_DEPTH,
        })
}

struct Runner {
    visits: usize,
    limits: ScanLimits,
}

impl Runner {
    /// Counts the visit and reports whether a visit or stack-depth cap is hit.
    fn over_budget(&mut self, stack_depth: usize) -> bool {
        if stack_depth > self.limits.max_stack_depth {
            return true;
        }
        self.visits = self.visits.saturating_add(1);
        self.visits > self.limits.max_visits
    }
}

fn decl_name(node: Node<'_>, src: &[u8]) -> Option<String> {
    let name = node.child_by_field_name("name")?;
    let text = node_text(name, src).trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn is_identifier_binding(node: Node<'_>) -> bool {
    node.kind() == "identifier"
}

fn field_identifier_name(member: Node<'_>, src: &[u8]) -> Option<String> {
    let name = member.child_by_field_name("name")?;
    if !matches!(
        name.kind(),
        "property_identifier" | "private_property_identifier"
    ) {
        return None;
    }
    let text = node_text(name, src).trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn caller_from_variable_declarator(declarator: Node<'_>, src: &[u8]) -> Option<Caller> {
    let name_node = declarator.child_by_field_name("name")?;
    if !is_identifier_binding(name_node) {
        return None;
    }
    let value = declarator.child_by_field_name("value")?;
    let callable = callable_value_node(value)?;
    Some(Caller {
        name: node_text(name_node, src).to_owned(),
        owner: None,
        start_line: start_line(callable),
    })
}

fn caller_from_field_callable(member: Node<'_>, src: &[u8], class_name: &str) -> Option<Caller> {
    let name = field_identifier_name(member, src)?;
    let value = member.child_by_field_name("value")?;
    let callable = callable_value_node(value)?;
    Some(Caller {
        name,
        owner: Some(class_name.to_owned()),
        start_line: start_line(callable),
    })
}

fn function_declaration_name(parent: Node<'_>, src: &[u8]) -> Option<String> {
    decl_name(parent, src).or_else(|| {
        matches!(
            parent.kind(),
            "function_declaration" | "generator_function_declaration"
        )
        .then(|| "default".to_owned())
    })
}

fn class_declaration_name(parent: Node<'_>, src: &[u8]) -> Option<String> {
    decl_name(parent, src).or_else(|| {
        matches!(
            parent.kind(),
            "class_declaration" | "abstract_class_declaration" | "class"
        )
        .then(|| "default".to_owned())
    })
}

fn callable_body_child(parent: Node<'_>, child: Node<'_>) -> bool {
    if parent.child_by_field_name("body") == Some(child) {
        return true;
    }
    child.kind() == "class_body"
}

fn method_definition_caller(
    parent: Node<'_>,
    src: &[u8],
    class_name: Option<&str>,
) -> Option<Caller> {
    let name = parent
        .child_by_field_name("name")
        .map(|n| node_text(n, src).to_owned())
        .unwrap_or_else(|| "ctor".to_owned());
    Some(Caller {
        name,
        owner: class_name.map(|s| s.to_owned()),
        start_line: start_line(parent),
    })
}

fn named_function_body_caller(parent: Node<'_>, src: &[u8]) -> Option<Caller> {
    let name = function_declaration_name(parent, src)?;
    Some(Caller {
        name,
        owner: None,
        start_line: start_line(parent),
    })
}

/// A function expression nested in another symbol's body has no item of its
/// own, so its calls stay with the enclosing caller, as an arrow's do; only
/// a named expression with no enclosing caller names itself.
fn expression_body_caller(
    parent: Node<'_>,
    src: &[u8],
    enclosing: Option<&Caller>,
) -> Option<Caller> {
    if let Some(outer) = enclosing {
        return Some(outer.clone());
    }
    let name = decl_name(parent, src)?;
    Some(Caller {
        name,
        owner: None,
        start_line: start_line(parent),
    })
}

fn caller_for_body(
    parent: Node<'_>,
    child: Node<'_>,
    src: &[u8],
    class_name: Option<&str>,
    enclosing: Option<&Caller>,
) -> Option<Caller> {
    if !callable_body_child(parent, child) {
        return None;
    }
    match parent.kind() {
        "method_definition" => method_definition_caller(parent, src, class_name),
        "function_declaration" | "generator_function_declaration" => {
            named_function_body_caller(parent, src)
        }
        "function_expression" | "generator_function" => {
            expression_body_caller(parent, src, enclosing)
        }
        _ => None,
    }
}

fn export_default_fn_scan_caller(parent: Node<'_>, child: Node<'_>, src: &[u8]) -> Option<Caller> {
    if parent.kind() != "export_statement" {
        return None;
    }
    if !matches!(child.kind(), "function_expression" | "generator_function") {
        return None;
    }
    let name = decl_name(child, src).unwrap_or_else(|| "default".to_owned());
    Some(Caller {
        name,
        owner: None,
        start_line: start_line(child),
    })
}

fn scan_class_context(parent: Node<'_>, src: &[u8], class_name: Option<String>) -> Option<String> {
    if !matches!(
        parent.kind(),
        "class_declaration" | "abstract_class_declaration" | "class"
    ) {
        return class_name;
    }
    Some(
        class_declaration_name(parent, src)
            .unwrap_or_else(|| class_name.unwrap_or_else(|| "default".to_owned())),
    )
}

/// A declarator only binds a caller where items emit one: outside any other
/// symbol's body. A local `const f = () => ...` keeps the enclosing caller.
fn declarator_value_scan_caller(
    parent: Node<'_>,
    child: Node<'_>,
    src: &[u8],
    enclosing: Option<&Caller>,
) -> Option<Caller> {
    if enclosing.is_some() || parent.kind() != "variable_declarator" {
        return None;
    }
    if parent.child_by_field_name("value") != Some(child) {
        return None;
    }
    caller_from_variable_declarator(parent, src)
}

fn field_value_scan_caller(
    parent: Node<'_>,
    child: Node<'_>,
    src: &[u8],
    class_name: &Option<String>,
) -> Option<Caller> {
    let owner = class_name.as_deref()?;
    if parent.kind() != "public_field_definition" {
        return None;
    }
    if parent.child_by_field_name("value") != Some(child) {
        return None;
    }
    caller_from_field_callable(parent, src, owner)
}

fn next_scan_context(
    parent: Node<'_>,
    child: Node<'_>,
    src: &[u8],
    caller: &Option<Caller>,
    class_name: &Option<String>,
) -> (Option<Caller>, Option<String>) {
    if let Some(next_caller) = export_default_fn_scan_caller(parent, child, src) {
        return (Some(next_caller), class_name.clone());
    }
    let next_class = scan_class_context(parent, src, class_name.clone());
    if let Some(next_caller) = declarator_value_scan_caller(parent, child, src, caller.as_ref()) {
        return (Some(next_caller), next_class);
    }
    if let Some(next_caller) = field_value_scan_caller(parent, child, src, &next_class) {
        return (Some(next_caller), next_class);
    }
    if let Some(body_caller) =
        caller_for_body(parent, child, src, next_class.as_deref(), caller.as_ref())
    {
        return (Some(body_caller), next_class);
    }
    (caller.clone(), next_class)
}

/// One entry of the scan's work stack. `PopScope` closes the lexical
/// scope its `Visit` opened, so it is pushed before that node's children
/// and popped after them.
enum Work<'tree> {
    Visit {
        node: Node<'tree>,
        caller: Option<Caller>,
        class_name: Option<String>,
        depth: usize,
    },
    PopScope,
}

/// The lexical bindings a call's receiver can be read against: one frame
/// per enclosing scope, innermost last. A name bound to `None` shadows an
/// outer binding with the same name, which is how an untyped declaration
/// or a reassignment clears a hint instead of losing the name.
pub(crate) struct ScopeTypes {
    frames: Vec<HashMap<String, Option<String>>>,
    max_frames: usize,
}

impl ScopeTypes {
    fn new(max_frames: usize) -> Self {
        Self {
            frames: Vec::new(),
            max_frames,
        }
    }

    fn open(&mut self) {
        if self.frames.len() < self.max_frames {
            self.frames.push(HashMap::new());
        }
    }

    fn close(&mut self) {
        self.frames.pop();
    }

    fn bind(&mut self, name: &str, hint: Option<String>) {
        if let Some(frame) = self.frames.last_mut() {
            frame.insert(name.to_owned(), hint);
        }
    }

    /// True when a frame inside the module frame binds `name`: a parameter
    /// or a local, which no module-level symbol can be.
    fn is_local(&self, name: &str) -> bool {
        self.frames
            .iter()
            .skip(1)
            .any(|frame| frame.contains_key(name))
    }

    /// The innermost binding of `name`, an outer frame's when the inner
    /// frames do not name it, and `None` when it is shadowed or unbound.
    pub(crate) fn lookup(&self, name: &str) -> Option<&str> {
        for frame in self.frames.iter().rev() {
            if let Some(bound) = frame.get(name) {
                return bound.as_deref();
            }
        }
        None
    }
}

fn opens_scope(kind: &str) -> bool {
    matches!(
        kind,
        "function_declaration"
            | "generator_function_declaration"
            | "function_expression"
            | "generator_function"
            | "arrow_function"
            | "method_definition"
            | "abstract_method_signature"
            | "statement_block"
            | "catch_clause"
            | "class_body"
            | "class_declaration"
            | "abstract_class_declaration"
    )
}

pub(crate) fn scan_tree(root: Node<'_>, src: &[u8], path: &str, out: &mut Extract) -> bool {
    let is_tsx = path.ends_with(".tsx");
    let limits = default_limits();
    let mut runner = Runner { visits: 0, limits };
    let mut scopes = ScopeTypes::new(limits.max_stack_depth);
    scopes.open();
    let mut stack = vec![Work::Visit {
        node: root,
        caller: None,
        class_name: None,
        depth: 0,
    }];
    while let Some(work) = stack.pop() {
        let Work::Visit {
            node,
            caller,
            class_name,
            depth,
        } = work
        else {
            scopes.close();
            continue;
        };
        if runner.over_budget(depth) {
            return true;
        }
        record_node(node, src, is_tsx, caller.as_ref(), &scopes, out);
        bind_node(node, src, &mut scopes);
        let opening = opens_scope(node.kind());
        if opening {
            scopes.open();
            stack.push(Work::PopScope);
        }
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
        for child in children.into_iter().rev() {
            let (next_caller, next_class) =
                next_scan_context(node, child, src, &caller, &class_name);
            stack.push(Work::Visit {
                node: child,
                caller: next_caller,
                class_name: next_class,
                depth: depth.saturating_add(1),
            });
        }
    }
    false
}

/// Type names that name no single class: a utility wrapper, a primitive,
/// the empty or bottom types, and the dynamic ones.
const TYPE_WRAPPERS: &[&str] = &[
    "Partial",
    "Required",
    "Readonly",
    "Pick",
    "Omit",
    "Record",
    "Promise",
    "Array",
    "Map",
    "Set",
    "ReturnType",
    "Awaited",
];

const TYPE_RESERVED: &[&str] = &[
    "any",
    "unknown",
    "object",
    "never",
    "void",
    "null",
    "undefined",
    "this",
    "string",
    "number",
    "boolean",
    "symbol",
    "bigint",
    "unknown",
];

fn unusable_type(name: &str) -> bool {
    TYPE_WRAPPERS.contains(&name) || TYPE_RESERVED.contains(&name)
}

/// The type a `type_annotation` names, as `type:Base`, only when it names
/// one plain class: a bare `type_identifier`, or a `generic_type` whose
/// base is not a utility wrapper. Everything else is left unbound, so a
/// call on it stays untyped rather than resolving to the wrong class.
fn type_hint(annotation: Node<'_>, src: &[u8]) -> Option<String> {
    let name = type_name(annotation.named_child(0)?, src)?;
    (!unusable_type(name)).then(|| format!("type:{name}"))
}

/// The bare name a type node names: a `type_identifier`'s text, or a
/// `generic_type`'s base without its qualifier. Anything else, such as a
/// union or an object type, names no one class.
fn type_name<'a>(node: Node<'a>, src: &'a [u8]) -> Option<&'a str> {
    let named = match node.kind() {
        "type_identifier" => node,
        "generic_type" => node.child_by_field_name("name")?,
        _ => return None,
    };
    let text = node_text(named, src).trim();
    text.rsplit('.').next().filter(|name| !name.is_empty())
}

/// The hint a declarator's own initializer gives, as `new:Foo`, only for a
/// direct `new Foo(...)` whose constructor is a bare identifier.
fn new_hint(value: Node<'_>, src: &[u8]) -> Option<String> {
    if value.kind() != "new_expression" {
        return None;
    }
    let ctor = value.child_by_field_name("constructor")?;
    if ctor.kind() != "identifier" {
        return None;
    }
    let name = node_text(ctor, src).trim();
    (!name.is_empty()).then(|| format!("new:{name}"))
}

/// The kinds a destructuring pattern names a variable with: a plain
/// `identifier`, an object shorthand's, and a renamed pair's binding.
fn binds_identifier(kind: &str) -> bool {
    matches!(kind, "identifier" | "shorthand_property_identifier_pattern")
}

/// Every identifier a destructuring pattern binds, shadowed to untyped.
fn shadow_pattern(pattern: Node<'_>, src: &[u8], scopes: &mut ScopeTypes) {
    if binds_identifier(pattern.kind()) {
        scopes.bind(node_text(pattern, src).trim(), None);
        return;
    }
    let mut cursor = pattern.walk();
    for child in pattern.named_children(&mut cursor) {
        shadow_pattern(child, src, scopes);
    }
}

fn bind_parameter(node: Node<'_>, src: &[u8], scopes: &mut ScopeTypes) {
    // The grammar puts a plain parameter's identifier in `pattern` and a
    // rest parameter's in `name`.
    let bound = node
        .child_by_field_name("name")
        .or_else(|| node.child_by_field_name("pattern"));
    let Some(name) = bound else {
        return;
    };
    if !is_identifier_binding(name) {
        shadow_pattern(name, src, scopes);
        return;
    }
    let hint = node
        .child_by_field_name("type")
        .and_then(|annotation| type_hint(annotation, src));
    scopes.bind(node_text(name, src).trim(), hint);
}

/// The annotation comes first and only its absence lets the initializer
/// speak, so `let x: any = new Foo()` binds nothing rather than `new:Foo`.
fn bind_declarator(node: Node<'_>, src: &[u8], scopes: &mut ScopeTypes) {
    let Some(name) = node.child_by_field_name("name") else {
        return;
    };
    if !is_identifier_binding(name) {
        shadow_pattern(name, src, scopes);
        return;
    }
    let hint = match node.child_by_field_name("type") {
        Some(annotation) => type_hint(annotation, src),
        None => node
            .child_by_field_name("value")
            .and_then(|value| new_hint(value, src)),
    };
    scopes.bind(node_text(name, src).trim(), hint);
}

/// A reassignment says nothing about the new value's type, so it clears
/// whatever the declaration bound: a later call on the name is untyped.
fn bind_assignment(node: Node<'_>, src: &[u8], scopes: &mut ScopeTypes) {
    let Some(left) = node.child_by_field_name("left") else {
        return;
    };
    if left.kind() == "identifier" {
        scopes.bind(node_text(left, src).trim(), None);
    } else {
        shadow_pattern(left, src, scopes);
    }
}

/// Binds what `node` declares. A visit is in source order, so a binding is
/// in the scope before any call that follows it and not before one above.
fn bind_node(node: Node<'_>, src: &[u8], scopes: &mut ScopeTypes) {
    match node.kind() {
        "required_parameter" | "optional_parameter" => bind_parameter(node, src, scopes),
        "variable_declarator" => bind_declarator(node, src, scopes),
        "assignment_expression" => bind_assignment(node, src, scopes),
        _ => {}
    }
}

fn record_node(
    node: Node<'_>,
    src: &[u8],
    is_tsx: bool,
    caller: Option<&Caller>,
    scopes: &ScopeTypes,
    out: &mut Extract,
) {
    if record_call_or_import(node, src, caller, scopes, out)
        || record_value_node(node, src, scopes, out)
    {
        return;
    }
    if is_tsx {
        record_tsx_node(node, src, caller, out);
    }
}

fn record_call_or_import(
    node: Node<'_>,
    src: &[u8],
    caller: Option<&Caller>,
    scopes: &ScopeTypes,
    out: &mut Extract,
) -> bool {
    match node.kind() {
        "call_expression" => record_call(node, src, caller, scopes, out),
        "new_expression" => record_new(node, src, caller, out),
        "import_statement" | "export_statement" => record_source_import(node, src, out),
        _ => return false,
    }
    true
}

fn record_value_node(node: Node<'_>, src: &[u8], scopes: &ScopeTypes, out: &mut Extract) -> bool {
    match node.kind() {
        "member_expression" => record_member_value(node, src, out),
        "identifier" | "shorthand_property_identifier" => {
            record_identifier_value(node, src, scopes, out)
        }
        _ => return false,
    }
    true
}

fn record_tsx_node(node: Node<'_>, src: &[u8], caller: Option<&Caller>, out: &mut Extract) {
    match node.kind() {
        "jsx_self_closing_element" => record_jsx(node, src, caller, out),
        "jsx_opening_element" => record_jsx_opening(node, src, caller, out),
        _ => {}
    }
}

const IMPORT_DEFAULT: &str = "__default__";
const IMPORT_NAMESPACE: &str = "__namespace__";
const IMPORT_TYPE_ONLY: &str = "__type__";

fn import_visibility(node: Node<'_>) -> Visibility {
    if node.kind() == "export_statement" {
        Visibility::Public
    } else {
        Visibility::Private
    }
}

fn clause_type_only(stmt: Node<'_>, clause: Node<'_>, src: &[u8]) -> bool {
    let stmt_text = node_text(stmt, src);
    let header = stmt_text.contains("import type") || stmt_text.contains("export type");
    header || clause_is_type_only(clause, src)
}

fn import_specifier_header(node: Node<'_>, src: &[u8]) -> Option<(String, u32, Visibility)> {
    let source = node.child_by_field_name("source")?;
    let specifier = string_literal_text(source, src)?;
    Some((specifier, start_line(node), import_visibility(node)))
}

/// Records import/export-from bindings for module resolution.
fn record_source_import(node: Node<'_>, src: &[u8], out: &mut Extract) {
    let Some((specifier, line, vis)) = import_specifier_header(node, src) else {
        return;
    };
    if node_text(node, src).contains("export *") {
        push_import_leaf(&specifier, None, "", true, vis, line, out);
        return;
    }
    let Some(clause) = import_or_export_clause(node) else {
        push_import_leaf(&specifier, None, "", false, vis, line, out);
        return;
    };
    let type_only = clause_type_only(node, clause, src);
    record_clause_imports(clause, src, &specifier, type_only, vis, line, out);
}

fn import_or_export_clause(node: Node<'_>) -> Option<Node<'_>> {
    if let Some(clause) = node
        .child_by_field_name("import_clause")
        .or_else(|| node.child_by_field_name("export_clause"))
    {
        return Some(clause);
    }
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .find(|child| matches!(child.kind(), "import_clause" | "export_clause"))
}

fn clause_is_type_only(clause: Node<'_>, src: &[u8]) -> bool {
    let text = node_text(clause, src);
    [
        text.starts_with("type "),
        text.starts_with("type{"),
        text.contains("import type"),
        text.contains("{ type"),
        text.contains(", type"),
    ]
    .into_iter()
    .any(|hit| hit)
}

fn default_import_scope(type_only: bool) -> String {
    if type_only {
        IMPORT_TYPE_ONLY.to_owned()
    } else {
        IMPORT_DEFAULT.to_owned()
    }
}

fn record_default_binding_clause(
    child: Node<'_>,
    src: &[u8],
    specifier: &str,
    type_only: bool,
    vis: Visibility,
    line: u32,
    out: &mut Extract,
) {
    let local = node_text(child, src).to_owned();
    let scope = default_import_scope(type_only);
    push_import_leaf(specifier, Some(local), &scope, false, vis, line, out);
}

fn dispatch_clause_import_group(
    child: Node<'_>,
    src: &[u8],
    specifier: &str,
    type_only: bool,
    vis: Visibility,
    line: u32,
    out: &mut Extract,
) {
    match child.kind() {
        "named_imports" => {
            record_named_imports(child, src, specifier, type_only, vis.clone(), line, out)
        }
        "namespace_import" => {
            record_namespace_import(child, src, specifier, type_only, vis.clone(), line, out);
        }
        "export_specifier" => {
            record_export_specifier(child, src, specifier, type_only, vis.clone(), line, out)
        }
        _ => {}
    }
}

fn dispatch_clause_child(
    child: Node<'_>,
    src: &[u8],
    specifier: &str,
    type_only: bool,
    vis: Visibility,
    line: u32,
    out: &mut Extract,
) {
    match child.kind() {
        "named_imports" | "namespace_import" | "export_specifier" => {
            dispatch_clause_import_group(child, src, specifier, type_only, vis, line, out);
        }
        "identifier" | "jsx_name" => {
            record_default_binding_clause(child, src, specifier, type_only, vis, line, out);
        }
        _ => {}
    }
}

fn record_clause_imports(
    clause: Node<'_>,
    src: &[u8],
    specifier: &str,
    type_only: bool,
    vis: Visibility,
    line: u32,
    out: &mut Extract,
) {
    let mut cursor = clause.walk();
    for child in clause.named_children(&mut cursor) {
        dispatch_clause_child(child, src, specifier, type_only, vis.clone(), line, out);
    }
}

fn is_named_binding_child(kind: &str) -> bool {
    kind == "import_specifier" || kind == "export_specifier"
}

fn record_named_imports(
    node: Node<'_>,
    src: &[u8],
    specifier: &str,
    type_only: bool,
    vis: Visibility,
    line: u32,
    out: &mut Extract,
) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if is_named_binding_child(child.kind()) {
            record_import_specifier(child, src, specifier, type_only, vis.clone(), line, out);
        }
    }
}

fn record_namespace_import(
    node: Node<'_>,
    src: &[u8],
    specifier: &str,
    type_only: bool,
    vis: Visibility,
    line: u32,
    out: &mut Extract,
) {
    let local = node
        .child_by_field_name("name")
        .or_else(|| {
            let mut cursor = node.walk();
            node.named_children(&mut cursor)
                .find(|c| c.kind() == "identifier")
        })
        .map(|n| node_text(n, src).to_owned())
        .unwrap_or_default();
    if local.is_empty() {
        return;
    }
    let scope = if type_only {
        IMPORT_TYPE_ONLY.to_owned()
    } else {
        IMPORT_NAMESPACE.to_owned()
    };
    push_import_leaf(specifier, Some(local), &scope, false, vis, line, out);
}

fn record_export_specifier(
    node: Node<'_>,
    src: &[u8],
    specifier: &str,
    type_only: bool,
    vis: Visibility,
    line: u32,
    out: &mut Extract,
) {
    record_import_specifier(node, src, specifier, type_only, vis, line, out);
}

fn record_import_specifier(
    node: Node<'_>,
    src: &[u8],
    specifier: &str,
    type_only: bool,
    vis: Visibility,
    line: u32,
    out: &mut Extract,
) {
    let exported = node
        .child_by_field_name("name")
        .map(|n| node_text(n, src).to_owned())
        .unwrap_or_default();
    let local = node
        .child_by_field_name("alias")
        .or_else(|| node.child_by_field_name("name"))
        .map(|n| node_text(n, src).to_owned())
        .unwrap_or(exported.clone());
    let scope = if type_only {
        IMPORT_TYPE_ONLY.to_owned()
    } else {
        exported
    };
    push_import_leaf(specifier, Some(local), &scope, false, vis, line, out);
}

fn push_import_leaf(
    specifier: &str,
    alias: Option<String>,
    exported_scope: &str,
    glob: bool,
    vis: Visibility,
    line: u32,
    out: &mut Extract,
) {
    out.imports.push(Import {
        path: specifier.to_owned(),
        alias,
        glob,
        visibility: vis,
        start_line: line,
    });
    out.import_scopes.push(exported_scope.to_owned());
}

fn string_literal_text(node: Node<'_>, src: &[u8]) -> Option<String> {
    if !is_stringish(node.kind()) {
        return None;
    }
    let raw = node_text(node, src).trim();
    let unquoted = raw.trim_matches(['"', '\'', '`']);
    if unquoted == raw {
        return None;
    }
    Some(unquoted.to_owned())
}

fn is_stringish(kind: &str) -> bool {
    matches!(kind, "string" | "string_fragment" | "template_string")
}

/// The callee of code evaluated from text or of a module named at run
/// time: `eval`, `Function`, a non-literal `import()` or `require()`. Any
/// symbol of the tree may be reached through it.
pub(crate) const TS_DYNAMIC_GLOBAL: &str = "__ts_dynamic_global__";
/// The callee of a computed member call, `obj[k]()` or `a?.[k]()`, which
/// reaches whatever member, namespace export, or stored function value the
/// key names.
pub(crate) const TS_DYNAMIC_COMPUTED: &str = "__ts_dynamic_computed__";

fn record_call(
    node: Node<'_>,
    src: &[u8],
    caller: Option<&Caller>,
    scopes: &ScopeTypes,
    out: &mut Extract,
) {
    let Some(func) = node.child_by_field_name("function") else {
        return;
    };
    let text = node_text(func, src);
    if let Some(sentinel) = dynamic_callee(func.kind(), text) {
        push_call_ref_with_segment(node, text, call_ref_kind(func), sentinel, caller, None, out);
        return;
    }
    if try_require_literal(node, func, src, caller, out) {
        return;
    }
    if try_dynamic_import_literal(node, func, src, caller, out) {
        return;
    }
    let text = static_callee_text(text);
    push_call_ref(node, &text, call_ref_kind(func), caller, Some(scopes), out);
}

/// The sentinel a callee is filed under when no static name can be read
/// from it, or none. Evaluation outranks a computed key, so
/// `window["eval"]` is global. A static optional member call `a?.b` is
/// not dynamic; an optional chain in any other callee shape is.
fn dynamic_callee(kind: &str, text: &str) -> Option<&'static str> {
    if is_banned_identifier(text) {
        return Some(TS_DYNAMIC_GLOBAL);
    }
    let computed = is_computed_access(kind)
        || is_bracket_indexed(text)
        || (kind != "member_expression" && optional_chain_in_call(text));
    computed.then_some(TS_DYNAMIC_COMPUTED)
}

/// A static optional member callee read as the plain member call it is
/// when its receiver is present: `a?.b` as `a.b`. Any other callee keeps
/// its text.
fn static_callee_text(text: &str) -> std::borrow::Cow<'_, str> {
    if optional_chain_in_call(text) {
        std::borrow::Cow::Owned(text.replace("?.", "."))
    } else {
        std::borrow::Cow::Borrowed(text)
    }
}

fn optional_chain_in_call(text: &str) -> bool {
    text.contains("?.")
}

fn call_ref_kind(func: Node<'_>) -> RefKind {
    if func.kind() == "member_expression" {
        RefKind::MethodCall
    } else {
        RefKind::Call
    }
}

fn try_require_literal(
    node: Node<'_>,
    func: Node<'_>,
    src: &[u8],
    caller: Option<&Caller>,
    out: &mut Extract,
) -> bool {
    if node_text(func, src) != "require" {
        return false;
    }
    let Some(arg) = first_call_argument(node) else {
        push_call_ref_dynamic(node, "require", RefKind::Call, caller, out);
        return true;
    };
    if let Some(path) = string_literal_text(arg, src) {
        push_import_leaf(
            &path,
            None,
            "",
            false,
            Visibility::Private,
            start_line(node),
            out,
        );
    } else {
        push_call_ref_dynamic(node, "require", RefKind::Call, caller, out);
    }
    true
}

fn try_dynamic_import_literal(
    node: Node<'_>,
    func: Node<'_>,
    src: &[u8],
    caller: Option<&Caller>,
    out: &mut Extract,
) -> bool {
    if node_text(func, src) != "import" {
        return false;
    }
    let Some(arg) = first_call_argument(node) else {
        push_call_ref_dynamic(node, "import", RefKind::Call, caller, out);
        return true;
    };
    if let Some(path) = string_literal_text(arg, src) {
        push_import_leaf(
            &path,
            None,
            "",
            false,
            Visibility::Public,
            start_line(node),
            out,
        );
    } else {
        push_call_ref_dynamic(node, "import", RefKind::Call, caller, out);
    }
    true
}

fn first_call_argument(node: Node<'_>) -> Option<Node<'_>> {
    let args = node.child_by_field_name("arguments")?;
    let mut cursor = args.walk();
    args.named_children(&mut cursor).next()
}

fn record_new(node: Node<'_>, src: &[u8], caller: Option<&Caller>, out: &mut Extract) {
    let Some(ctor) = node.child_by_field_name("constructor") else {
        return;
    };
    let text = node_text(ctor, src);
    if let Some(sentinel) = dynamic_callee(ctor.kind(), text) {
        push_call_ref_with_segment(node, text, RefKind::Call, sentinel, caller, None, out);
        return;
    }
    push_call_ref(node, text, RefKind::Call, caller, None, out);
}

fn is_computed_access(kind: &str) -> bool {
    matches!(kind, "subscript_expression" | "element_access_expression")
}

fn is_bracket_indexed(text: &str) -> bool {
    text.contains('[') && text.ends_with(']')
}

fn is_banned_identifier(text: &str) -> bool {
    is_eval_or_function_callee(text)
}

fn push_call_ref_dynamic(
    node: Node<'_>,
    text: &str,
    kind: RefKind,
    caller: Option<&Caller>,
    out: &mut Extract,
) {
    push_call_ref_with_segment(node, text, kind, TS_DYNAMIC_GLOBAL, caller, None, out);
}

fn push_call_ref(
    node: Node<'_>,
    text: &str,
    kind: RefKind,
    caller: Option<&Caller>,
    scopes: Option<&ScopeTypes>,
    out: &mut Extract,
) {
    push_call_ref_with_segment(node, text, kind, &last_segment(text), caller, scopes, out);
}

fn method_receiver_segment(text: &str, kind: RefKind) -> Option<&str> {
    if kind != RefKind::MethodCall {
        return None;
    }
    Some(text.rsplit_once('.')?.0)
}

fn receiver_skips_type_hint(recv: &str) -> bool {
    recv == "this" || recv.contains('.') || recv.contains('?') || recv.contains('[')
}

fn pascal_receiver_type(recv: &str) -> Option<String> {
    recv.chars()
        .next()
        .filter(|c| c.is_ascii_uppercase())
        .map(|_| format!("type:{recv}"))
}

/// The receiver's type: a PascalCase name is the type itself
/// (`Foo.bar()`), and a plain lower-case identifier is whatever the
/// lexical scope bound it to, which is `None` when it was declared
/// untyped, annotated with a type that names no one class, or reassigned.
fn method_receiver_type(text: &str, kind: RefKind, scopes: Option<&ScopeTypes>) -> Option<String> {
    let recv = method_receiver_segment(text, kind)?;
    if receiver_skips_type_hint(recv) {
        return None;
    }
    let scoped = scopes.filter(|_| recv.chars().next().is_some_and(|c| c.is_ascii_lowercase()));
    match scoped {
        Some(scopes) => scopes.lookup(recv).map(str::to_owned),
        None => pascal_receiver_type(recv),
    }
}

fn push_call_ref_with_segment(
    node: Node<'_>,
    text: &str,
    kind: RefKind,
    segment: &str,
    caller: Option<&Caller>,
    scopes: Option<&ScopeTypes>,
    out: &mut Extract,
) {
    out.refs.push(Reference {
        kind,
        text: text.to_owned(),
        last_segment: segment.to_owned(),
        line: start_line(node),
        col: start_col(node),
        scope: String::new(),
        from: caller.cloned(),
        receiver: call_receiver(text, kind),
        receiver_type: method_receiver_type(text, kind, scopes),
        shadowed: false,
    });
}

fn call_receiver(text: &str, kind: RefKind) -> Option<String> {
    if kind != RefKind::MethodCall {
        return None;
    }
    text.rsplit_once('.').map(|(recv, _)| recv.to_owned())
}

fn record_member_value(node: Node<'_>, src: &[u8], out: &mut Extract) {
    if member_is_call_callee(node) {
        return;
    }
    let Some(prop) = node.child_by_field_name("property") else {
        return;
    };
    if !matches!(prop.kind(), "property_identifier" | "identifier") {
        return;
    }
    let text = node_text(node, src);
    let leaf = node_text(prop, src).to_owned();
    push_value_ref(node, text, leaf, out);
}

fn push_value_ref(node: Node<'_>, text: &str, leaf: String, out: &mut Extract) {
    out.refs.push(Reference {
        kind: RefKind::ValueRef,
        text: text.to_owned(),
        last_segment: leaf,
        line: start_line(node),
        col: start_col(node),
        scope: String::new(),
        from: None,
        receiver: None,
        receiver_type: None,
        shadowed: false,
    });
}

/// The parent kinds, and the field when only one holds a value, whose
/// identifier child is a value that can be stored and called later: an
/// argument, an element, a property value, an initializer or default, an
/// assigned value, a branch, an operand, a returned value, an arrow body, a
/// default export, a spread, a group, a cast, a decorator, or a JSX
/// expression.
const VALUE_SLOTS: &[(&str, Option<&str>)] = &[
    ("arguments", None),
    ("array", None),
    ("pair", Some("value")),
    ("variable_declarator", Some("value")),
    ("required_parameter", Some("value")),
    ("optional_parameter", Some("value")),
    ("assignment_pattern", Some("right")),
    ("object_assignment_pattern", Some("right")),
    ("assignment_expression", Some("right")),
    ("augmented_assignment_expression", Some("right")),
    ("public_field_definition", Some("value")),
    ("ternary_expression", None),
    ("binary_expression", None),
    ("return_statement", None),
    ("arrow_function", Some("body")),
    ("export_statement", Some("value")),
    ("spread_element", None),
    ("parenthesized_expression", None),
    ("sequence_expression", None),
    ("as_expression", None),
    ("satisfies_expression", None),
    ("non_null_expression", None),
    ("decorator", None),
    ("jsx_expression", None),
];

/// A name read as a value, such as `m` in `{ m }`, `{ fn: m }`, `[m]`,
/// `const f = m` or `run(m)`, can be called with no call edge to it, so it
/// is recorded as a value reference. A name a local scope binds is not a
/// module-level symbol and is skipped.
fn record_identifier_value(node: Node<'_>, src: &[u8], scopes: &ScopeTypes, out: &mut Extract) {
    let name = node_text(node, src).trim();
    if name.is_empty() || scopes.is_local(name) || !identifier_escapes(node, src) {
        return;
    }
    push_value_ref(node, name, name.to_owned(), out);
}

fn identifier_escapes(node: Node<'_>, src: &[u8]) -> bool {
    if node.kind() == "shorthand_property_identifier" {
        return true;
    }
    let Some(parent) = node.parent() else {
        return false;
    };
    in_value_slot(parent, node) || invoked_indirectly(parent, node, src)
}

fn in_value_slot(parent: Node<'_>, node: Node<'_>) -> bool {
    VALUE_SLOTS.iter().any(|&(kind, field)| {
        parent.kind() == kind
            && field.is_none_or(|field| parent.child_by_field_name(field) == Some(node))
    })
}

/// `m.call(...)`, `m.apply(...)` and `m.bind(...)` run `m` with no call
/// edge to it.
fn invoked_indirectly(parent: Node<'_>, node: Node<'_>, src: &[u8]) -> bool {
    parent.kind() == "member_expression"
        && parent.child_by_field_name("object") == Some(node)
        && parent
            .child_by_field_name("property")
            .is_some_and(|prop| matches!(node_text(prop, src), "call" | "apply" | "bind"))
}

fn member_is_call_callee(node: Node<'_>) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    if !matches!(
        parent.kind(),
        "call_expression" | "optional_call_expression"
    ) {
        return false;
    }
    parent.child_by_field_name("function") == Some(node)
}

fn record_jsx(node: Node<'_>, src: &[u8], caller: Option<&Caller>, out: &mut Extract) {
    let Some(name) = node.child_by_field_name("name") else {
        return;
    };
    push_jsx_component(name, start_line(node), src, caller, out);
}

fn record_jsx_opening(node: Node<'_>, src: &[u8], caller: Option<&Caller>, out: &mut Extract) {
    let Some(name) = node.child_by_field_name("name") else {
        return;
    };
    push_jsx_component(name, start_line(node), src, caller, out);
}

fn push_jsx_component(
    name: Node<'_>,
    line: u32,
    src: &[u8],
    caller: Option<&Caller>,
    out: &mut Extract,
) {
    if name.kind() == "ERROR" {
        out.refs.push(Reference {
            kind: RefKind::Call,
            text: "jsx-error".to_owned(),
            last_segment: "jsx-error".to_owned(),
            line,
            col: start_col(name),
            scope: String::new(),
            from: None,
            receiver: None,
            receiver_type: None,
            shadowed: true,
        });
        return;
    }
    let tag = node_text(name, src);
    let Some(first) = tag.chars().next() else {
        return;
    };
    if !first.is_ascii_uppercase() || tag.contains('.') {
        return;
    }
    out.refs.push(Reference {
        kind: RefKind::Call,
        text: tag.to_owned(),
        last_segment: tag.to_owned(),
        line,
        col: start_col(name),
        scope: String::new(),
        from: caller.cloned().or_else(|| {
            Some(Caller {
                name: "jsx".to_owned(),
                owner: None,
                start_line: line,
            })
        }),
        receiver: None,
        receiver_type: None,
        shadowed: false,
    });
}

fn last_segment(text: &str) -> String {
    text.rsplit(['.', ':', '/'])
        .next()
        .unwrap_or(text)
        .to_owned()
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::expect_used,
        reason = "intentional invariant panics whose expect messages document the reason"
    )]
    use super::*;
    use crate::extract::TsLanguage;
    use phantom_fractal_lang::Language;

    #[test]
    fn static_import_goes_to_imports() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "import x from \"./mod\";\n")
            .unwrap();
        assert_eq!(out.imports.len(), 1);
        assert_eq!(out.imports[0].path, "./mod");
        assert!(out.refs.is_empty());
    }

    #[test]
    fn dynamic_import_without_literal_records_nothing() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "const m = id; import(m);\n")
            .unwrap();
        assert!(out.imports.is_empty());
    }

    #[test]
    fn require_string_literal_import() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "const fs = require(\"node:fs\");\n")
            .unwrap();
        assert_eq!(out.imports.len(), 1);
        assert_eq!(out.imports[0].path, "node:fs");
    }

    #[test]
    fn bans_computed_and_eval_calls() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "eval(\"x\"); foo[bar](); new Function();\n")
            .unwrap();
        assert_eq!(out.refs.len(), 3);
        assert!(
            out.refs
                .iter()
                .all(|r| r.kind == phantom_fractal_lang::RefKind::Call)
        );
    }

    #[test]
    fn optional_chain_call_is_still_recorded() {
        let lang = TsLanguage::new();
        let out = lang.extract_path("a.ts", "obj?.m();\n").unwrap();
        let got: Vec<_> = out
            .refs
            .iter()
            .map(|r| {
                (
                    r.kind,
                    r.text.as_str(),
                    r.last_segment.as_str(),
                    r.receiver.as_deref(),
                )
            })
            .collect();
        assert_eq!(got, [(RefKind::MethodCall, "obj.m", "m", Some("obj"))]);
    }

    fn mark_caller(src: &str, name: &str, owner: Option<&str>) -> phantom_fractal_lang::Caller {
        let lang = TsLanguage::new();
        let out = lang.extract_path("a.ts", src).unwrap();
        let call = out
            .refs
            .iter()
            .find(|r| r.text == "mark")
            .expect("mark call");
        let Some(from) = call.from.as_ref() else {
            panic!("mark unplaced in {src:?}");
        };
        assert_eq!(from.name, name);
        assert_eq!(from.owner.as_deref(), owner);
        from.clone()
    }

    #[test]
    fn w19_one_line_arrow_places_mark() {
        mark_caller("const one = () => mark();", "one", None);
    }

    #[test]
    fn w19_export_default_function_places_mark() {
        mark_caller("export default function () { mark(); }", "default", None);
    }

    #[test]
    fn w19_export_default_class_method_places_mark() {
        mark_caller(
            "export default class { method() { mark(); } }",
            "method",
            Some("default"),
        );
    }

    #[test]
    fn w19_class_field_arrow_places_mark() {
        mark_caller("class Box { run = () => mark(); }", "run", Some("Box"));
    }

    #[test]
    fn w19_named_class_declaration_field_arrow_places_mark() {
        mark_caller(
            "export class Named { hop = () => mark(); }",
            "hop",
            Some("Named"),
        );
    }

    #[test]
    fn w19_export_default_class_field_arrow_places_mark() {
        mark_caller(
            "export default class { hop = () => mark(); }",
            "hop",
            Some("default"),
        );
    }

    #[test]
    fn w19_field_function_expression_places_mark() {
        mark_caller(
            "class Box { hop = function () { mark(); } }",
            "hop",
            Some("Box"),
        );
    }

    #[test]
    fn w19_nested_function_expression_body_places_mark() {
        mark_caller(
            "function outer() { return function inner() { mark(); }; }",
            "outer",
            None,
        );
    }

    #[test]
    fn top_level_named_function_expression_names_itself() {
        mark_caller("(function solo() { mark(); })();", "solo", None);
    }

    #[test]
    fn named_function_expression_value_keeps_the_binding_name() {
        mark_caller("export const a = function b() { mark(); };", "a", None);
    }

    #[test]
    fn closure_returned_by_a_const_arrow_keeps_the_arrow() {
        let src = "export const basicAuth = (o: object) => {\n  \
                   return async function basicAuth(ctx: object) {\n    \
                   await Promise.all([mark()]);\n  };\n};";
        let from = mark_caller(src, "basicAuth", None);
        assert_eq!(
            from.start_line, 1,
            "the outer arrow, not the inner function"
        );
    }

    #[test]
    fn local_const_arrow_keeps_the_enclosing_caller() {
        mark_caller(
            "function outer() { const cb = () => { mark(); }; cb(); }",
            "outer",
            None,
        );
        mark_caller(
            "class K { run() { const cb = () => mark(); } }",
            "run",
            Some("K"),
        );
    }

    #[test]
    fn w19_only_arrow_declarator_binds_mark() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "const plain = 1; const bound = () => mark();")
            .unwrap();
        let call = out.refs.iter().find(|r| r.text == "mark").unwrap();
        assert_eq!(call.from.as_ref().map(|c| c.name.as_str()), Some("bound"));
    }

    #[test]
    fn w19_private_field_arrow_places_mark() {
        mark_caller("class Box { #priv = () => mark(); }", "#priv", Some("Box"));
    }

    #[test]
    fn w19_generator_places_mark() {
        mark_caller("function* gen() { mark(); }", "gen", None);
    }

    #[test]
    fn wrapped_const_arrows_place_mark_on_the_binding() {
        for src in [
            "export const f = (() => mark()) as Fn;",
            "export const f = (() => { mark(); }) satisfies Fn;",
            "export const f = <Fn>(() => mark());",
            "export const f = ((() => mark()));",
        ] {
            let from = mark_caller(src, "f", None);
            assert_eq!(from.start_line, 1, "{src}");
        }
    }

    #[test]
    fn typed_async_const_arrow_places_mark_at_callable_line() {
        let src = "export const timingSafeEqual: Fn = async (\n  a,\n) => {\n  mark();\n};";
        let from = mark_caller(src, "timingSafeEqual", None);
        assert_eq!(from.start_line, 1);
    }

    #[test]
    fn wrapped_non_callable_value_leaves_mark_unplaced() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "export const n = (mark()) as number;")
            .unwrap();
        let call = out.refs.iter().find(|r| r.text == "mark").unwrap();
        assert!(call.from.is_none(), "{:?}", call.from);
    }

    #[test]
    fn w19_destructuring_declarator_leaves_mark_unplaced() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "const {a} = () => mark();")
            .unwrap();
        assert!(
            out.refs
                .iter()
                .find(|r| r.text == "mark")
                .is_some_and(|r| r.from.is_none())
        );
    }

    #[test]
    fn banned_identifier_branches() {
        assert!(super::is_banned_identifier("eval"));
        assert!(super::is_banned_identifier("obj.eval"));
        assert!(!super::is_banned_identifier("evaluate"));
        assert!(super::is_banned_identifier("Function"));
        assert!(super::is_banned_identifier("new Function"));
        assert!(!super::is_banned_identifier("MyFunction"));
        assert_eq!(
            super::dynamic_callee("identifier", "eval"),
            Some(super::TS_DYNAMIC_GLOBAL)
        );
        assert_eq!(
            super::dynamic_callee("identifier", "obj[k]"),
            Some(super::TS_DYNAMIC_COMPUTED)
        );
        assert_eq!(
            super::dynamic_callee("subscript_expression", "plain"),
            Some(super::TS_DYNAMIC_COMPUTED)
        );
        assert_eq!(super::dynamic_callee("identifier", "plain"), None);
        assert!(super::optional_chain_in_call("obj?.m"));
        assert!(!super::optional_chain_in_call("obj.m"));
    }

    #[test]
    fn require_literal_skips_call_ref_when_short_circuit_off() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", r#"const m = require("./a");"#)
            .unwrap();
        assert_eq!(out.imports.len(), 1);
        assert!(out.refs.is_empty());
    }

    #[test]
    fn bans_bracket_ends_with_and_dot_eval() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "obj[tag](); stuff.eval(); ok();\n")
            .unwrap();
        assert_eq!(out.refs.len(), 3);
        assert!(out.refs.iter().any(|r| r.text.contains('[')));
    }

    #[test]
    fn value_ref_on_member_expression() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "const f = obj.method;\n")
            .unwrap();
        assert_eq!(out.refs.len(), 1);
        assert_eq!(out.refs[0].kind, RefKind::ValueRef);
    }

    #[test]
    fn jsx_components_only_in_tsx() {
        let lang = TsLanguage::new();
        let ts = lang.extract_path("a.ts", "const x = <Foo />;\n").unwrap();
        assert!(ts.refs.is_empty());
        let tsx = lang.extract_path("a.tsx", "const x = <Foo />;\n").unwrap();
        assert_eq!(tsx.refs.len(), 1);
        let lower = lang.extract_path("a.tsx", "const x = <div />;\n").unwrap();
        assert!(lower.refs.is_empty());
    }

    #[test]
    fn deep_tree_hits_scan_budget() {
        let deep = format!("function f() {{{}}}", "x();".repeat(50_000));
        let exceeded = with_test_scan_limits(100, 50, || {
            let lang = TsLanguage::new();
            matches!(
                lang.extract_path("a.ts", &deep),
                Err(phantom_fractal_lang::ExtractError::ScanBudgetExceeded)
            )
        });
        assert!(exceeded);
    }

    #[test]
    fn param_nesting_hits_scan_budget() {
        let mut src = String::from("type T = ");
        for _ in 0..400 {
            src.push_str("Promise<");
        }
        src.push_str("void");
        for _ in 0..400 {
            src.push('>');
        }
        src.push_str(";\nfunction f(");
        for i in 0..400 {
            if i > 0 {
                src.push_str(", ");
            }
            src.push_str(&format!("p{i}: number"));
        }
        src.push_str(") {}\n");
        let hit = with_test_scan_limits(500, 64, || {
            let lang = TsLanguage::new();
            matches!(
                lang.extract_path("a.ts", &src),
                Err(phantom_fractal_lang::ExtractError::ScanBudgetExceeded)
            )
        });
        assert!(hit);
    }

    #[test]
    fn method_call_includes_receiver() {
        let lang = TsLanguage::new();
        let out = lang.extract_path("a.ts", "svc.run();\n").unwrap();
        let call = out
            .refs
            .iter()
            .find(|r| r.kind == RefKind::MethodCall)
            .unwrap();
        assert_eq!(call.receiver.as_deref(), Some("svc"));
        assert_eq!(call.last_segment, "run");
    }

    #[test]
    fn nested_call_last_segment() {
        let lang = TsLanguage::new();
        let out = lang.extract_path("a.ts", "pkg.fn();\n").unwrap();
        assert_eq!(out.refs[0].last_segment, "fn");
    }

    #[test]
    fn dual_member_use_and_call() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "const f = obj.m; obj.m();\n")
            .unwrap();
        assert!(out.refs.iter().any(|r| r.kind == RefKind::ValueRef));
        assert!(out.refs.iter().any(|r| r.kind == RefKind::MethodCall));
    }

    #[test]
    fn stack_depth_budget_trips_before_visits() {
        let mut wrap = String::from("function outer(){");
        for _ in 0..30 {
            wrap.push_str("function mid(){");
        }
        wrap.push_str("return 0;");
        for _ in 0..31 {
            wrap.push('}');
        }
        let hit = with_test_scan_limits(1_000_000, 8, || {
            let lang = TsLanguage::new();
            matches!(
                lang.extract_path("a.ts", &wrap),
                Err(phantom_fractal_lang::ExtractError::ScanBudgetExceeded)
            )
        });
        assert!(hit);
    }

    #[test]
    fn callee_member_not_value_ref() {
        let lang = TsLanguage::new();
        let out = lang.extract_path("a.ts", "obj.m();\n").unwrap();
        assert!(out.refs.iter().all(|r| r.kind != RefKind::ValueRef));
    }

    #[test]
    fn new_expression_records_constructor_call() {
        let lang = TsLanguage::new();
        let out = lang.extract_path("a.ts", "new Thing();\n").unwrap();
        assert_eq!(out.refs.len(), 1);
        assert_eq!(out.refs[0].kind, RefKind::Call);
        assert_eq!(out.refs[0].last_segment, "Thing");
    }

    #[test]
    fn new_banned_constructor_records_ref() {
        let lang = TsLanguage::new();
        let out = lang.extract_path("a.ts", "new Function(\"x\");\n").unwrap();
        assert_eq!(out.refs.len(), 1);
        assert!(out.refs[0].text.contains("Function"));
    }

    #[test]
    fn over_budget_boundary_semantics() {
        let visit_limits = ScanLimits {
            max_visits: 3,
            max_stack_depth: 64,
        };
        let mut runner = Runner {
            visits: 0,
            limits: visit_limits,
        };
        assert!(!runner.over_budget(0));
        assert!(!runner.over_budget(0));
        assert!(!runner.over_budget(0));
        assert!(runner.over_budget(0));

        let depth_limits = ScanLimits {
            max_visits: 1_000,
            max_stack_depth: 2,
        };
        let mut depth_runner = Runner {
            visits: 0,
            limits: depth_limits,
        };
        assert!(!depth_runner.over_budget(2));
        assert!(depth_runner.over_budget(3));
    }

    #[test]
    fn predicate_helpers_for_bans_and_imports() {
        assert!(is_computed_access("subscript_expression"));
        assert!(!is_computed_access("identifier"));
        assert!(is_bracket_indexed("obj[tag]"));
        assert!(!is_bracket_indexed("obj.tag"));
        assert!(!is_bracket_indexed("tag]"));
        assert!(is_stringish("string"));
        assert!(!is_stringish("number"));
    }

    #[test]
    fn call_argument_member_emits_value_ref() {
        let lang = TsLanguage::new();
        let out = lang.extract_path("a.ts", "Math.max(obj.m, 0);\n").unwrap();
        assert!(
            out.refs
                .iter()
                .any(|r| r.kind == RefKind::ValueRef && r.last_segment == "m")
        );
    }

    #[test]
    fn argument_member_is_not_call_callee() {
        use tree_sitter::Parser;
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
            .unwrap();
        let src = b"Math.max(obj.m, 0);";
        let tree = parser.parse(src, None).unwrap();
        let node = find_member_text(tree.root_node(), "obj.m", src).unwrap();
        assert!(!member_is_call_callee(node));
        let src2 = b"obj.m();";
        let tree2 = parser.parse(src2, None).unwrap();
        let callee = find_member_text(tree2.root_node(), "obj.m", src2).unwrap();
        assert!(member_is_call_callee(callee));
    }

    fn find_member_text<'a>(
        node: tree_sitter::Node<'a>,
        target: &str,
        src: &[u8],
    ) -> Option<tree_sitter::Node<'a>> {
        if node.kind() == "member_expression" && node_text(node, src) == target {
            return Some(node);
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if let Some(found) = find_member_text(child, target, src) {
                return Some(found);
            }
        }
        None
    }

    #[test]
    fn optional_call_expression_skips_value_ref() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "const x = obj.m; obj.m?.();")
            .unwrap();
        assert!(out.refs.iter().any(|r| r.kind == RefKind::ValueRef));
        assert!(out.refs.iter().any(|r| r.kind == RefKind::MethodCall));
    }

    #[test]
    fn template_import_not_captured() {
        let lang = TsLanguage::new();
        let out = lang.extract_path("a.ts", "import mod from `x`;\n").unwrap();
        assert!(out.imports.is_empty());
    }

    #[test]
    fn scan_limit_restore_on_drop() {
        let ran = with_test_scan_limits(10, 10, || {
            let lang = TsLanguage::new();
            lang.extract_path("a.ts", "x();").is_ok()
        });
        assert!(ran);
        let lang = TsLanguage::new();
        let deep = "x();".repeat(5000);
        let ok = lang.extract_path("a.ts", &format!("function f() {{ {deep} }}"));
        assert!(ok.is_ok());
    }

    #[test]
    fn default_and_named_combined_import() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "import Def, { x } from \"./m\";\n")
            .unwrap();
        assert_eq!(out.imports.len(), 2);
        assert!(out.import_scopes.contains(&IMPORT_DEFAULT.to_string()));
        assert!(out.import_scopes.contains(&"x".to_string()));
    }

    #[test]
    fn named_import_binding() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "import { runCheck } from \"./check.js\";\n")
            .unwrap();
        assert_eq!(out.imports.len(), 1, "{:?}", out.imports);
        assert_eq!(out.imports[0].path, "./check.js");
        assert_eq!(out.imports[0].alias.as_deref(), Some("runCheck"));
        assert_eq!(out.import_scopes[0], "runCheck");
    }

    #[test]
    fn namespace_import_scope() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "import * as ns from \"./lib\";\n")
            .unwrap();
        assert_eq!(out.imports.len(), 1);
        assert_eq!(out.import_scopes[0], IMPORT_NAMESPACE);
        assert_eq!(out.imports[0].alias.as_deref(), Some("ns"));
    }

    #[test]
    fn clause_type_only_detects_inline_and_list_forms() {
        use tree_sitter::Parser;
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
            .unwrap();
        let inline = b"import { type Inline } from \"./i\";";
        let tree = parser.parse(inline, None).unwrap();
        let stmt = tree.root_node().named_child(0).expect("stmt");
        let clause = super::import_or_export_clause(stmt).expect("clause");
        assert!(super::clause_is_type_only(clause, inline));
        let mixed = b"import { v, type T } from \"./m\";";
        let tree2 = parser.parse(mixed, None).unwrap();
        let clause2 =
            super::import_or_export_clause(tree2.root_node().named_child(0).unwrap()).unwrap();
        assert!(super::clause_is_type_only(clause2, mixed));
        let value = b"import { v } from \"./v\";";
        let tree3 = parser.parse(value, None).unwrap();
        let clause3 =
            super::import_or_export_clause(tree3.root_node().named_child(0).unwrap()).unwrap();
        assert!(!super::clause_is_type_only(clause3, value));
    }

    #[test]
    fn is_named_binding_child_helper() {
        assert!(super::is_named_binding_child("import_specifier"));
        assert!(super::is_named_binding_child("export_specifier"));
        assert!(!super::is_named_binding_child("identifier"));
    }

    #[test]
    fn import_specifier_header_rejects_non_string_source() {
        use tree_sitter::Parser;
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
            .unwrap();
        let src = b"import { x } from pkg;\n";
        let tree = parser.parse(src, None).unwrap();
        let stmt = tree.root_node().named_child(0).expect("import");
        assert!(super::import_specifier_header(stmt, src).is_none());
    }

    #[test]
    fn record_source_import_returns_without_export_from_source() {
        use tree_sitter::Parser;
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
            .unwrap();
        let src = b"export { local };\n";
        let tree = parser.parse(src, None).unwrap();
        let stmt = tree.root_node().named_child(0).expect("export");
        let mut out = Extract::default();
        super::record_source_import(stmt, src, &mut out);
        assert!(out.imports.is_empty());
    }

    #[test]
    fn side_effect_import_without_clause() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "import \"./polyfill\";\n")
            .unwrap();
        assert_eq!(out.imports.len(), 1);
        assert_eq!(out.imports[0].path, "./polyfill");
        assert!(out.imports[0].alias.is_none());
    }

    #[test]
    fn import_statement_visibility_private() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "import { x } from \"./x\";\n")
            .unwrap();
        assert_eq!(out.imports[0].visibility, Visibility::Private);
    }

    #[test]
    fn clause_type_only_header_on_statement() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "import type { Only } from \"./only\";\n")
            .unwrap();
        assert!(
            out.import_scopes.iter().any(|s| s == IMPORT_TYPE_ONLY),
            "{:?}",
            out.import_scopes
        );
    }

    #[test]
    fn export_type_statement_marks_type_only_import_row() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "export type { X } from \"./x\";\n")
            .unwrap();
        assert!(
            out.import_scopes.iter().any(|s| s == IMPORT_TYPE_ONLY),
            "{:?}",
            out.import_scopes
        );
    }

    #[test]
    fn inline_type_modifier_import_scope() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "import { type Inline } from \"./inline\";\n")
            .unwrap();
        let idx = out
            .import_scopes
            .iter()
            .position(|s| s == IMPORT_TYPE_ONLY)
            .expect("inline type import scope");
        assert_eq!(out.imports[idx].alias.as_deref(), Some("Inline"));
    }

    #[test]
    fn export_from_named_pair() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "export { one, two } from \"./pair\";\n")
            .unwrap();
        assert_eq!(out.imports.len(), 2);
        assert!(out.import_scopes.iter().any(|s| s == "one"));
        assert!(out.import_scopes.iter().any(|s| s == "two"));
    }

    #[test]
    fn aliased_and_type_only_imports() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path(
                "a.ts",
                "import { a as b } from \"./m\";\nimport type { T } from \"./t\";\n",
            )
            .unwrap();
        let type_idx = out
            .import_scopes
            .iter()
            .position(|s| s == IMPORT_TYPE_ONLY)
            .expect("type import");
        assert_eq!(out.imports[type_idx].alias.as_deref(), Some("T"));
        let alias_idx = out
            .imports
            .iter()
            .position(|i| i.path == "./m" && i.alias.as_deref() == Some("b"))
            .expect("aliased");
        assert_eq!(out.import_scopes[alias_idx], "a");
    }

    #[test]
    fn default_import_and_export_from() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path(
                "a.ts",
                "import Foo from \"./foo\";\nexport { bar } from \"./bar\";\n",
            )
            .unwrap();
        assert!(
            out.import_scopes.iter().any(|s| s == IMPORT_DEFAULT),
            "{:?}",
            out.import_scopes
        );
        assert!(out.imports.iter().any(|i| i.path == "./bar"));
    }

    #[test]
    fn import_default_as_form() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "import { default as Def } from \"./d\";\n")
            .unwrap();
        assert_eq!(out.imports.len(), 1);
        assert_eq!(out.import_scopes[0], "default");
        assert_eq!(out.imports[0].alias.as_deref(), Some("Def"));
    }

    #[test]
    fn export_named_from_remote() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "export { remote } from \"./remote\";\n")
            .unwrap();
        assert_eq!(out.imports.len(), 1);
        assert_eq!(out.import_scopes[0], "remote");
    }

    #[test]
    fn export_statement_visibility_public() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "export { x } from \"./x\";\n")
            .unwrap();
        assert_eq!(out.imports.len(), 1);
        assert_eq!(out.imports[0].visibility, Visibility::Public);
    }

    #[test]
    fn method_call_records_enclosing_caller() {
        let lang = TsLanguage::new();
        let src = "class Box { m() { this.n(); } n() {} }";
        let out = lang.extract_path("a.ts", src).unwrap();
        let call = out
            .refs
            .iter()
            .find(|r| r.text == "this.n")
            .expect("this.n call");
        let from = call.from.as_ref().expect("caller");
        assert_eq!(from.name, "m");
        assert_eq!(from.owner.as_deref(), Some("Box"));
    }

    #[test]
    fn function_body_records_caller_on_inner_call() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path(
                "a.ts",
                "export function run() { helper(); } function helper() {}\n",
            )
            .unwrap();
        let call = out.refs.iter().find(|r| r.text == "helper").expect("call");
        let from = call.from.as_ref().expect("caller");
        assert_eq!(from.name, "run");
        assert!(from.owner.is_none());
    }

    #[test]
    fn method_receiver_type_hints_pascal_case_identifier() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "export function f() { Registry.setup(); }\n")
            .unwrap();
        let call = out
            .refs
            .iter()
            .find(|r| r.text == "Registry.setup")
            .expect("method call");
        assert_eq!(call.receiver_type.as_deref(), Some("type:Registry"));
    }

    #[test]
    fn receiver_skips_type_hint_cases() {
        assert!(super::receiver_skips_type_hint("this"));
        assert!(super::receiver_skips_type_hint("a.b"));
        assert!(super::receiver_skips_type_hint("a?"));
        assert!(super::receiver_skips_type_hint("a[0]"));
        assert!(!super::receiver_skips_type_hint("Svc"));
    }

    #[test]
    fn method_receiver_type_skips_this_and_chains() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path(
                "a.ts",
                "export function f() { this.m(); outer.inner.m(); x?.y(); t[0].c(); }\n",
            )
            .unwrap();
        for text in ["this.m", "outer.inner.m", "x.y", "t[0].c"] {
            let call = out.refs.iter().find(|r| r.text == text).expect(text);
            assert!(call.receiver_type.is_none(), "{text}");
        }
    }

    #[test]
    fn callable_body_child_matches_method_body_only() {
        use tree_sitter::Parser;
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
            .unwrap();
        let src = b"class C { m() { work(); } }";
        let tree = parser.parse(src, None).unwrap();
        let class = tree.root_node().named_child(0).expect("class");
        let class_body = class.child_by_field_name("body").expect("class body");
        assert!(super::callable_body_child(class, class_body));
        let method = class_body.named_child(0).expect("method");
        let name = method.child_by_field_name("name").expect("name");
        assert!(!super::callable_body_child(method, name));
        let stmts = method.child_by_field_name("body").expect("stmt body");
        assert!(super::callable_body_child(method, stmts));
    }
    // Appended to crates/phantom-fractal-lang-ts/src/extract/scan.rs tests.

    /// A reassignment through a member target, `obj.v = ...`, rebinds
    /// nothing: only a bare identifier's assignment clears its own hint.
    #[test]
    fn w21_a_member_assignment_clears_nothing() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path(
                "a.ts",
                "class Svc { save() {} }\nfunction f(v: Svc) { obj.v = 1; v.save(); }\n",
            )
            .unwrap();
        let call = out
            .refs
            .iter()
            .find(|r| r.text == "v.save")
            .expect("v.save");
        assert_eq!(
            call.receiver_type.as_deref(),
            Some("type:Svc"),
            "{:?}",
            call
        );
    }

    /// A destructuring assignment, `({ v } = o)`, clears the name it
    /// binds, so the call after it is untyped.
    #[test]
    fn w21_a_destructuring_assignment_clears_its_names() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path(
                "a.ts",
                "class Svc { save() {} }\nfunction f(v: Svc) { ({ v } = o); v.save(); }\n",
            )
            .unwrap();
        let call = out
            .refs
            .iter()
            .find(|r| r.text == "v.save")
            .expect("v.save");
        assert!(call.receiver_type.is_none(), "{:?}", call);
    }

    /// The scope a call sits in answers: a parameter's binding is found
    /// while that scope is still open, which is what closing balances.
    #[test]
    fn w21_a_parameter_binding_answers_inside_its_body() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path(
                "a.ts",
                "class Svc { save() {} }\nfunction f(v: Svc) { v.save(); }\n",
            )
            .unwrap();
        let call = out
            .refs
            .iter()
            .find(|r| r.text == "v.save")
            .expect("v.save");
        assert_eq!(
            call.receiver_type.as_deref(),
            Some("type:Svc"),
            "{:?}",
            call
        );
    }
    // Appended to crates/phantom-fractal-lang-ts/src/extract/scan.rs tests
    // (W21 P2 quality gates): each row kills a mutant that the battery left.

    /// A binding made inside a closed block does not follow the name out,
    /// and a function is a scope of its own, so the module binding the
    /// call actually sees is the one that answers.
    #[test]
    fn w21_a_closed_scope_does_not_lend_its_binding_out() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path(
                "a.ts",
                "class Svc { save() {} }\nconst v = new Svc();\n\
                 function g() { { const v = 1; } v.save(); }\n",
            )
            .unwrap();
        let call = out
            .refs
            .iter()
            .find(|r| r.text == "v.save")
            .expect("v.save");
        assert_eq!(call.receiver_type.as_deref(), Some("new:Svc"), "{:?}", call);
    }

    /// A destructuring binding shadows a typed one with an untyped name in
    /// the same scope, so the call after it carries no hint.
    #[test]
    fn w21_destructuring_shadows_a_typed_binding() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path(
                "a.ts",
                "class Svc { save() {} }\nfunction f(v: Svc) { const { v } = o; v.save(); }\n",
            )
            .unwrap();
        let call = out
            .refs
            .iter()
            .find(|r| r.text == "v.save")
            .expect("v.save");
        assert!(call.receiver_type.is_none(), "{:?}", call);
    }

    /// The frame cap is a real bound: with no frames allowed, `open` adds
    /// none and nothing binds, so every lookup stays unbound.
    #[test]
    fn w21_the_scope_frame_cap_is_a_bound() {
        let mut closed = super::ScopeTypes::new(0);
        closed.open();
        closed.bind("v", Some("type:Svc".to_owned()));
        assert_eq!(closed.lookup("v"), None);
        let mut one = super::ScopeTypes::new(1);
        one.open();
        one.bind("v", Some("type:Svc".to_owned()));
        assert_eq!(one.lookup("v"), Some("type:Svc"));
    }

    /// Every scope the grammar opens is one, and a plain expression is not.
    #[test]
    fn w21_opens_scope_names_the_scope_nodes() {
        for kind in [
            "function_declaration",
            "generator_function_declaration",
            "function_expression",
            "generator_function",
            "arrow_function",
            "method_definition",
            "abstract_method_signature",
            "statement_block",
            "catch_clause",
            "class_body",
            "class_declaration",
            "abstract_class_declaration",
        ] {
            assert!(super::opens_scope(kind), "{kind}");
        }
        for kind in ["identifier", "call_expression", "type_annotation"] {
            assert!(!super::opens_scope(kind), "{kind}");
        }
    }
}
