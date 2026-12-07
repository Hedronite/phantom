//! Body and initializer scanner for Go call references, method hints, and value refs.

use phantom_fractal_lang::{Caller, Extract, RefKind, Reference};
use tree_sitter::Node;

use super::detail::{
    bare_type_name, node_text, start_col, start_line, strip_whitespace, type_hint_from_node,
};
use super::items::{FileDecls, collect_param_bindings};

struct ScopeEnv {
    bindings: Vec<(String, Option<String>)>,
}

impl ScopeEnv {
    fn from_initial(initial: Vec<(String, Option<String>)>) -> Self {
        Self { bindings: initial }
    }

    fn checkpoint(&self) -> usize {
        self.bindings.len()
    }

    fn rollback(&mut self, mark: usize) {
        self.bindings.truncate(mark);
    }

    fn push(&mut self, name: String, hint: Option<String>) {
        if name != "_" {
            self.bindings.push((name, hint));
        }
    }

    fn is_bound(&self, name: &str) -> bool {
        self.bindings.iter().any(|(n, _)| n == name)
    }

    fn hint(&self, name: &str) -> Option<&str> {
        self.bindings
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .and_then(|(_, h)| h.as_deref())
    }
}

/// Heap depth for scan frames; beyond this the extractor treats the file as parse-skipped.
#[derive(Clone, Copy)]
pub(crate) struct ScanLimits {
    max_visits: usize,
    max_stack_depth: usize,
}

std::thread_local! {
    static TEST_SCAN_LIMITS: std::cell::Cell<Option<ScanLimits>> = const { std::cell::Cell::new(None) };
}

/// Overrides scan limits on the current thread only, restoring the previous
/// limits when the returned guard drops, so a panicking test cannot leak them.
/// Test seam: the release binary always scans with [`default_scan_limits`].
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
/// Visits one body may take before the file is parse-skipped. A kept file is
/// capped at 1 MiB, so an ordinary body stays far below this backstop.
const MAX_VISITS: usize = 8_388_608;
/// Pending scan frames one body may hold before the file is parse-skipped.
const MAX_STACK_DEPTH: usize = 131_072;
fn default_scan_limits() -> ScanLimits {
    if let Some(limits) = TEST_SCAN_LIMITS.with(|cell| cell.get()) {
        return limits;
    }
    ScanLimits {
        max_visits: MAX_VISITS,
        max_stack_depth: MAX_STACK_DEPTH,
    }
}
enum ScanFrame<'t> {
    Visit(Node<'t>),
    PopScope(usize),
}

struct ScanRunner<'t> {
    stack: Vec<ScanFrame<'t>>,
    visit_count: usize,
    depth_exceeded: bool,
    limits: ScanLimits,
}

struct ScanCtx<'a> {
    src: &'a [u8],
    decls: &'a FileDecls<'a>,
    caller: Option<Caller>,
    out: &'a mut Extract,
}

fn schedule_visit<'t>(runner: &mut ScanRunner<'t>, node: Node<'t>) {
    if runner.depth_exceeded {
        return;
    }
    runner.stack.push(ScanFrame::Visit(node));
}

fn schedule_children<'t>(node: Node<'t>, runner: &mut ScanRunner<'t>) {
    let mut cursor = node.walk();
    let kids: Vec<Node<'_>> = node.children(&mut cursor).collect();
    for child in kids.into_iter().rev() {
        schedule_visit(runner, peel_single_child_blocks(child));
    }
}

fn visit_count_exceeds_budget(count: usize, max: usize) -> bool {
    count > max
}

fn stack_depth_exceeds_budget(stack_len: usize, max: usize) -> bool {
    stack_len > max
}

fn process_scan_frame<'t>(
    frame: ScanFrame<'t>,
    env: &mut ScopeEnv,
    ctx: &mut ScanCtx<'t>,
    runner: &mut ScanRunner<'t>,
) {
    match frame {
        ScanFrame::PopScope(mark) => env.rollback(mark),
        ScanFrame::Visit(node) => {
            runner.visit_count = runner.visit_count.saturating_add(1);
            if visit_count_exceeds_budget(runner.visit_count, runner.limits.max_visits) {
                runner.depth_exceeded = true;
                runner.stack.clear();
                return;
            }
            if stack_depth_exceeds_budget(runner.stack.len(), runner.limits.max_stack_depth) {
                runner.depth_exceeded = true;
                runner.stack.clear();
                return;
            }
            dispatch_node(node, env, ctx, runner);
        }
    }
}

fn drain_scan_stack<'t>(env: &mut ScopeEnv, ctx: &mut ScanCtx<'t>, runner: &mut ScanRunner<'t>) {
    while let Some(frame) = runner.stack.pop() {
        if runner.depth_exceeded {
            break;
        }
        process_scan_frame(frame, env, ctx, runner);
    }
}

fn finish_scheduled<'t>(
    env: &mut ScopeEnv,
    ctx: &mut ScanCtx<'t>,
    runner: &mut ScanRunner<'t>,
    stack_floor: usize,
) {
    while runner.stack.len() > stack_floor && !runner.depth_exceeded {
        let Some(frame) = runner.stack.pop() else {
            return;
        };
        process_scan_frame(frame, env, ctx, runner);
    }
}

/// Returns true when scan depth was exceeded (caller should treat file as parse-skipped).
pub(crate) fn scan_bodies<'t>(decls: &FileDecls<'t>, src: &[u8], out: &mut Extract) -> bool {
    scan_bodies_with_limits(decls, src, out, default_scan_limits())
}

pub(super) fn scan_bodies_with_limits<'t>(
    decls: &FileDecls<'t>,
    src: &[u8],
    out: &mut Extract,
    limits: ScanLimits,
) -> bool {
    let mut any_depth = false;
    for task in &decls.bodies {
        let mut env = ScopeEnv::from_initial(task.locals.clone());
        let mut ctx = ScanCtx {
            src,
            decls,
            caller: task.caller.clone(),
            out,
        };
        let mut runner = ScanRunner {
            stack: vec![ScanFrame::Visit(task.node)],
            visit_count: 0,
            depth_exceeded: false,
            limits,
        };
        drain_scan_stack(&mut env, &mut ctx, &mut runner);
        any_depth |= runner.depth_exceeded;
    }
    out.refs.sort_by_key(|r| (r.line, r.col));
    any_depth
}

fn is_block_scope_kind(kind: &str) -> bool {
    matches!(
        kind,
        "block"
            | "if_statement"
            | "for_statement"
            | "expression_switch_statement"
            | "type_switch_statement"
            | "select_statement"
            | "expression_case"
            | "type_case"
            | "default_case"
            | "communication_case"
    )
}

fn dispatch_node<'t>(
    node: Node<'t>,
    env: &mut ScopeEnv,
    ctx: &mut ScanCtx<'t>,
    runner: &mut ScanRunner<'t>,
) {
    let kind = node.kind();
    if is_block_scope_kind(kind) {
        let mark = env.checkpoint();
        runner.stack.push(ScanFrame::PopScope(mark));
        schedule_children(node, runner);
        return;
    }
    if scan_stmt_node(node, kind, env, ctx, runner) {
        return;
    }
    scan_expr_node(node, kind, env, ctx, runner);
}

fn scan_stmt_node<'t>(
    node: Node<'t>,
    kind: &str,
    env: &mut ScopeEnv,
    ctx: &mut ScanCtx<'t>,
    runner: &mut ScanRunner<'t>,
) -> bool {
    match kind {
        "func_literal" => scan_func_literal(node, env, ctx, runner),
        "short_var_declaration" => scan_short_var_decl(node, env, ctx, runner),
        "assignment_statement" => scan_assignment(node, env, ctx, runner),
        _ => return scan_var_or_range_stmt(node, kind, env, ctx, runner),
    }
    true
}

fn scan_var_or_range_stmt<'t>(
    node: Node<'t>,
    kind: &str,
    env: &mut ScopeEnv,
    ctx: &mut ScanCtx<'t>,
    runner: &mut ScanRunner<'t>,
) -> bool {
    match kind {
        "var_spec" | "const_spec" => scan_local_spec(node, env, ctx, runner),
        "range_clause" => scan_range_clause(node, env, ctx, runner),
        _ => return false,
    }
    true
}

fn scan_binary_expression<'t>(
    node: Node<'t>,
    kind: &str,
    env: &mut ScopeEnv,
    ctx: &mut ScanCtx<'t>,
    runner: &mut ScanRunner<'t>,
) {
    if is_plus_chain(node, ctx.src) {
        scan_plus_chain(node, env, ctx, runner);
    } else {
        scan_wrapped_or_children(node, kind, env, ctx, runner);
    }
}

fn scan_expr_node<'t>(
    node: Node<'t>,
    kind: &str,
    env: &mut ScopeEnv,
    ctx: &mut ScanCtx<'t>,
    runner: &mut ScanRunner<'t>,
) {
    match kind {
        "call_expression" => scan_call_expr(node, env, ctx, runner),
        "selector_expression" => scan_value_selector(node, env, ctx, runner),
        "identifier" => record_ident_value_ref(node, env, ctx),
        "binary_expression" => scan_binary_expression(node, kind, env, ctx, runner),
        _ => scan_wrapped_or_children(node, kind, env, ctx, runner),
    }
}

fn is_plus_chain(node: Node<'_>, src: &[u8]) -> bool {
    node.child_by_field_name("operator")
        .is_some_and(|o| node_text(o, src) == "+")
}

fn is_plus_binary(node: Node<'_>, src: &[u8]) -> bool {
    node.kind() == "binary_expression" && is_plus_chain(node, src)
}

fn scan_plus_chain<'t>(
    mut node: Node<'t>,
    env: &mut ScopeEnv,
    ctx: &mut ScanCtx<'t>,
    runner: &mut ScanRunner<'t>,
) {
    loop {
        if !is_plus_binary(node, ctx.src) {
            schedule_visit(runner, node);
            return;
        }
        if let Some(right) = node.child_by_field_name("right") {
            let floor = runner.stack.len();
            schedule_visit(runner, right);
            finish_scheduled(env, ctx, runner, floor);
        }
        let Some(left) = node.child_by_field_name("left") else {
            return;
        };
        if !is_plus_binary(left, ctx.src) {
            let floor = runner.stack.len();
            schedule_visit(runner, left);
            finish_scheduled(env, ctx, runner, floor);
            return;
        }
        node = left;
    }
}

fn scan_wrapped_or_children<'t>(
    node: Node<'t>,
    kind: &str,
    env: &mut ScopeEnv,
    ctx: &mut ScanCtx<'t>,
    runner: &mut ScanRunner<'t>,
) {
    if kind == "keyed_element" {
        scan_field_only(node, "value", env, ctx, runner);
    } else if kind == "parenthesized_expression" {
        schedule_visit(runner, peel_parentheses(node));
    } else {
        scan_children(node, env, ctx, runner);
    }
}

fn peel_parentheses(mut node: Node<'_>) -> Node<'_> {
    while node.kind() == "parenthesized_expression" {
        let Some(inner) = node.named_child(0) else {
            break;
        };
        node = inner;
    }
    node
}

fn lone_block_in_statement_list(stmt_list: Node<'_>) -> Option<Node<'_>> {
    let mut list_walk = stmt_list.walk();
    let stmts: Vec<Node<'_>> = stmt_list.named_children(&mut list_walk).collect();
    if stmts.len() != 1 || stmts[0].kind() != "block" {
        return None;
    }
    Some(stmts[0])
}

fn next_single_child_block(cur: Node<'_>) -> Option<Node<'_>> {
    if cur.kind() != "block" {
        return None;
    }
    let mut inner_walk = cur.walk();
    let kids: Vec<Node<'_>> = cur.named_children(&mut inner_walk).collect();
    if kids.len() != 1 {
        return None;
    }
    if kids[0].kind() != "statement_list" {
        return None;
    }
    lone_block_in_statement_list(kids[0])
}

fn peel_single_child_blocks(mut cur: Node<'_>) -> Node<'_> {
    while let Some(next) = next_single_child_block(cur) {
        cur = next;
    }
    cur
}

fn scan_children<'t>(
    node: Node<'t>,
    _env: &mut ScopeEnv,
    _ctx: &mut ScanCtx<'t>,
    runner: &mut ScanRunner<'t>,
) {
    schedule_children(node, runner);
}

fn scan_field_only<'t>(
    node: Node<'t>,
    field: &str,
    _env: &mut ScopeEnv,
    _ctx: &mut ScanCtx<'t>,
    runner: &mut ScanRunner<'t>,
) {
    if let Some(child) = node.child_by_field_name(field) {
        schedule_visit(runner, child);
    }
}

fn scan_func_literal<'t>(
    node: Node<'t>,
    env: &mut ScopeEnv,
    ctx: &mut ScanCtx<'t>,
    runner: &mut ScanRunner<'t>,
) {
    let mark = env.checkpoint();
    if let Some(params) = node.child_by_field_name("parameters") {
        let mut pairs = Vec::new();
        collect_param_bindings(params, ctx.src, &mut pairs);
        for (name, hint) in pairs {
            env.push(name, hint);
        }
    }
    runner.stack.push(ScanFrame::PopScope(mark));
    scan_field_only(node, "body", env, ctx, runner);
}

fn scan_assignment<'t>(
    node: Node<'t>,
    env: &mut ScopeEnv,
    ctx: &mut ScanCtx<'t>,
    runner: &mut ScanRunner<'t>,
) {
    scan_field_only(node, "right", env, ctx, runner);
    if let Some(left) = node.child_by_field_name("left") {
        let mut cursor = left.walk();
        for child in left.children(&mut cursor) {
            if child.kind() == "index_expression" {
                scan_field_only(child, "index", env, ctx, runner);
            }
        }
    }
}

fn scan_short_var_decl<'t>(
    node: Node<'t>,
    env: &mut ScopeEnv,
    ctx: &mut ScanCtx<'t>,
    runner: &mut ScanRunner<'t>,
) {
    let floor = runner.stack.len();
    scan_field_only(node, "right", env, ctx, runner);
    finish_scheduled(env, ctx, runner, floor);
    let Some(left) = node.child_by_field_name("left") else {
        return;
    };
    let lhs_names = collect_ident_list(left, ctx.src);
    let rhs_exprs = node
        .child_by_field_name("right")
        .map(collect_expr_list)
        .unwrap_or_default();
    bind_exprs(&lhs_names, &rhs_exprs, env, ctx);
}

fn scan_local_spec<'t>(
    node: Node<'t>,
    env: &mut ScopeEnv,
    ctx: &mut ScanCtx<'t>,
    runner: &mut ScanRunner<'t>,
) {
    let floor = runner.stack.len();
    scan_field_only(node, "value", env, ctx, runner);
    finish_scheduled(env, ctx, runner, floor);
    let explicit = node
        .child_by_field_name("type")
        .and_then(|t| type_hint_from_node(t, ctx.src));
    let rhs_exprs = node
        .child_by_field_name("value")
        .map(collect_expr_list)
        .unwrap_or_default();
    let mut cur = node.walk();
    let names: Vec<String> = node
        .children_by_field_name("name", &mut cur)
        .map(|n| node_text(n, ctx.src))
        .collect();
    if let Some(hint) = explicit {
        for name in names {
            env.push(name, Some(hint.clone()));
        }
    } else {
        bind_exprs(&names, &rhs_exprs, env, ctx);
    }
}

fn scan_range_clause<'t>(
    node: Node<'t>,
    env: &mut ScopeEnv,
    ctx: &mut ScanCtx<'t>,
    runner: &mut ScanRunner<'t>,
) {
    let floor = runner.stack.len();
    scan_field_only(node, "right", env, ctx, runner);
    finish_scheduled(env, ctx, runner, floor);
    let elem_hint = node
        .child_by_field_name("right")
        .and_then(|r| infer_expr_hint(r, false, env, ctx))
        .and_then(|h| h.strip_prefix("elem:").map(|t| format!("type:{t}")));
    let Some(left) = node.child_by_field_name("left") else {
        return;
    };
    for (idx, name) in collect_ident_list(left, ctx.src).into_iter().enumerate() {
        let hint = (idx == 1).then(|| elem_hint.clone()).flatten();
        env.push(name, hint);
    }
}

fn bind_exprs(lhs_names: &[String], rhs_exprs: &[Node<'_>], env: &mut ScopeEnv, ctx: &ScanCtx<'_>) {
    let multi_from_single_call = lhs_names.len() > 1 && rhs_exprs.len() == 1;
    for (idx, name) in lhs_names.iter().enumerate() {
        let hint = if multi_from_single_call {
            infer_expr_hint(rhs_exprs[0], true, env, ctx)
        } else {
            rhs_exprs
                .get(idx)
                .and_then(|e| infer_expr_hint(*e, false, env, ctx))
        };
        env.push(name.clone(), hint);
    }
}

fn collect_ident_list(list: Node<'_>, src: &[u8]) -> Vec<String> {
    let mut cur = list.walk();
    list.children(&mut cur)
        .filter(|c| c.kind() == "identifier")
        .map(|c| node_text(c, src))
        .collect()
}

fn collect_expr_list(node: Node<'_>) -> Vec<Node<'_>> {
    if node.kind() != "expression_list" {
        return vec![node];
    }
    let mut cur = node.walk();
    node.children(&mut cur).filter(|c| c.is_named()).collect()
}

fn scan_call_expr<'t>(
    call: Node<'t>,
    env: &mut ScopeEnv,
    ctx: &mut ScanCtx<'t>,
    runner: &mut ScanRunner<'t>,
) {
    if let Some(callee) = call.child_by_field_name("function") {
        scan_call_callee(callee, env, ctx, runner);
    }
    scan_field_only(call, "arguments", env, ctx, runner);
}

fn scan_call_callee<'t>(
    callee: Node<'t>,
    env: &mut ScopeEnv,
    ctx: &mut ScanCtx<'t>,
    runner: &mut ScanRunner<'t>,
) {
    match callee.kind() {
        "identifier" => record_ident_call(callee, env, ctx),
        "selector_expression" => scan_call_selector(callee, env, ctx, runner),
        _ => scan_other_callee(callee, env, ctx, runner),
    }
}

fn scan_other_callee<'t>(
    callee: Node<'t>,
    env: &mut ScopeEnv,
    ctx: &mut ScanCtx<'t>,
    runner: &mut ScanRunner<'t>,
) {
    if callee.kind() == "func_literal" {
        scan_func_literal(callee, env, ctx, runner);
    } else if callee.kind() == "index_expression" {
        scan_indexed_callee(callee, env, ctx, runner);
    }
}

fn record_ident_call(callee: Node<'_>, env: &ScopeEnv, ctx: &mut ScanCtx<'_>) {
    let name = node_text(callee, ctx.src);
    ctx.out.refs.push(Reference {
        kind: RefKind::Call,
        text: name.clone(),
        last_segment: name.clone(),
        line: start_line(callee),
        col: start_col(callee),
        scope: String::new(),
        from: ctx.caller.clone(),
        receiver: None,
        receiver_type: None,
        shadowed: env.is_bound(&name),
    });
}

fn scan_indexed_callee<'t>(
    callee: Node<'t>,
    env: &mut ScopeEnv,
    ctx: &mut ScanCtx<'t>,
    runner: &mut ScanRunner<'t>,
) {
    if let Some(op) = callee.child_by_field_name("operand")
        && let Some((text, last)) = static_callable_name(op, env, ctx)
    {
        ctx.out.refs.push(Reference {
            kind: RefKind::Call,
            text,
            last_segment: last,
            line: start_line(callee),
            col: start_col(callee),
            scope: String::new(),
            from: ctx.caller.clone(),
            receiver: None,
            receiver_type: Some("type_inst".to_owned()),
            shadowed: false,
        });
        return;
    }
    scan_field_only(callee, "index", env, ctx, runner);
}

fn static_callable_name(
    node: Node<'_>,
    env: &ScopeEnv,
    ctx: &ScanCtx<'_>,
) -> Option<(String, String)> {
    if node.kind() == "identifier" {
        let name = node_text(node, ctx.src);
        return (!env.is_bound(&name)).then(|| (name.clone(), name));
    }
    if node.kind() == "selector_expression" {
        return imported_selector_name(node, env, ctx);
    }
    None
}

fn imported_selector_name(
    sel: Node<'_>,
    env: &ScopeEnv,
    ctx: &ScanCtx<'_>,
) -> Option<(String, String)> {
    let pkg = sel.child_by_field_name("operand")?;
    let field = sel.child_by_field_name("field")?;
    if pkg.kind() != "identifier" {
        return None;
    }
    let pkg_name = node_text(pkg, ctx.src);
    if env.is_bound(&pkg_name) || !ctx.decls.imports_by_qual.contains_key(&pkg_name) {
        return None;
    }
    let fn_name = node_text(field, ctx.src);
    Some((format!("{pkg_name}.{fn_name}"), fn_name))
}

fn scan_call_selector<'t>(
    sel: Node<'t>,
    env: &mut ScopeEnv,
    ctx: &mut ScanCtx<'t>,
    runner: &mut ScanRunner<'t>,
) {
    if let Some((text, last)) = imported_selector_name(sel, env, ctx) {
        ctx.out.refs.push(Reference {
            kind: RefKind::Call,
            text,
            last_segment: last,
            line: start_line(sel),
            col: start_col(sel),
            scope: String::new(),
            from: ctx.caller.clone(),
            receiver: None,
            receiver_type: None,
            shadowed: false,
        });
        return;
    }
    let (Some(operand), Some(field)) = (
        sel.child_by_field_name("operand"),
        sel.child_by_field_name("field"),
    ) else {
        return;
    };
    let method = node_text(field, ctx.src);
    let recv_hint = infer_expr_hint(operand, false, env, ctx);
    let recv_text = strip_whitespace(&node_text(operand, ctx.src));
    ctx.out.refs.push(Reference {
        kind: RefKind::MethodCall,
        text: method.clone(),
        last_segment: method,
        line: start_line(sel),
        col: start_col(sel),
        scope: String::new(),
        from: ctx.caller.clone(),
        receiver: Some(recv_text),
        receiver_type: recv_hint,
        shadowed: false,
    });
    if !matches!(operand.kind(), "identifier" | "selector_expression") {
        schedule_visit(runner, operand);
    }
}

fn scan_value_selector<'t>(
    sel: Node<'t>,
    env: &mut ScopeEnv,
    ctx: &mut ScanCtx<'t>,
    runner: &mut ScanRunner<'t>,
) {
    let (Some(operand), Some(field)) = (
        sel.child_by_field_name("operand"),
        sel.child_by_field_name("field"),
    ) else {
        return;
    };
    let field_name = node_text(field, ctx.src);
    if !matches!(operand.kind(), "identifier" | "selector_expression") {
        schedule_visit(runner, operand);
    }
    if is_known_struct_field(operand, &field_name, env, ctx) {
        return;
    }
    ctx.out.refs.push(Reference {
        kind: RefKind::ValueRef,
        text: strip_whitespace(&node_text(sel, ctx.src)),
        last_segment: field_name,
        line: start_line(sel),
        col: start_col(sel),
        scope: String::new(),
        from: ctx.caller.clone(),
        receiver: None,
        receiver_type: None,
        shadowed: false,
    });
}

fn is_known_struct_field(
    operand: Node<'_>,
    field_name: &str,
    env: &ScopeEnv,
    ctx: &ScanCtx<'_>,
) -> bool {
    infer_expr_hint(operand, false, env, ctx)
        .and_then(|h| h.strip_prefix("type:").map(str::to_owned))
        .is_some_and(|ty| {
            ctx.decls
                .struct_fields
                .contains_key(&(ty, field_name.to_owned()))
        })
}

fn record_ident_value_ref(ident: Node<'_>, env: &ScopeEnv, ctx: &mut ScanCtx<'_>) {
    let name = node_text(ident, ctx.src);
    if matches!(name.as_str(), "_" | "nil" | "true" | "false" | "iota") || env.is_bound(&name) {
        return;
    }
    ctx.out.refs.push(Reference {
        kind: RefKind::ValueRef,
        text: name.clone(),
        last_segment: name,
        line: start_line(ident),
        col: start_col(ident),
        scope: String::new(),
        from: ctx.caller.clone(),
        receiver: None,
        receiver_type: None,
        shadowed: false,
    });
}

const MAX_HINT_DEPTH: u8 = 8;

fn infer_expr_hint(
    expr: Node<'_>,
    multi_return: bool,
    env: &ScopeEnv,
    ctx: &ScanCtx<'_>,
) -> Option<String> {
    infer_expr_hint_d(expr, multi_return, env, ctx, 0)
}

fn infer_expr_hint_d(
    expr: Node<'_>,
    multi_return: bool,
    env: &ScopeEnv,
    ctx: &ScanCtx<'_>,
    depth: u8,
) -> Option<String> {
    if depth >= MAX_HINT_DEPTH {
        return None;
    }
    infer_expr_hint_inner(expr, multi_return, env, ctx, depth)
}

fn infer_expr_hint_inner(
    expr: Node<'_>,
    multi_return: bool,
    env: &ScopeEnv,
    ctx: &ScanCtx<'_>,
    depth: u8,
) -> Option<String> {
    match expr.kind() {
        "identifier" => infer_ident_hint(expr, env, ctx),
        "composite_literal" | "type_assertion_expression" => type_field_hint(expr, ctx.src),
        "call_expression" => infer_call_return_hint(expr, multi_return, env, ctx, depth),
        _ => infer_compound_hint(expr, multi_return, env, ctx, depth),
    }
}

fn infer_compound_hint(
    expr: Node<'_>,
    multi_return: bool,
    env: &ScopeEnv,
    ctx: &ScanCtx<'_>,
    depth: u8,
) -> Option<String> {
    match expr.kind() {
        "unary_expression" => expr
            .child_by_field_name("operand")
            .and_then(|op| infer_expr_hint_d(op, multi_return, env, ctx, depth + 1)),
        "parenthesized_expression" => expr
            .named_child(0)
            .and_then(|inner| infer_expr_hint_d(inner, multi_return, env, ctx, depth + 1)),
        "index_expression" => infer_index_elem_hint(expr, env, ctx, depth),
        "selector_expression" => infer_selector_field_hint(expr, env, ctx, depth),
        _ => None,
    }
}

fn infer_index_elem_hint(
    expr: Node<'_>,
    env: &ScopeEnv,
    ctx: &ScanCtx<'_>,
    depth: u8,
) -> Option<String> {
    let op = expr.child_by_field_name("operand")?;
    let hint = infer_expr_hint_d(op, false, env, ctx, depth + 1)?;
    hint.strip_prefix("elem:").map(|t| format!("type:{t}"))
}

fn infer_ident_hint(expr: Node<'_>, env: &ScopeEnv, ctx: &ScanCtx<'_>) -> Option<String> {
    let name = node_text(expr, ctx.src);
    env.hint(&name)
        .map(str::to_owned)
        .or_else(|| ctx.decls.pkg_var_types.get(&name).cloned())
}

fn type_field_hint(node: Node<'_>, src: &[u8]) -> Option<String> {
    node.child_by_field_name("type")
        .and_then(|t| type_hint_from_node(t, src))
}

fn infer_selector_field_hint(
    sel: Node<'_>,
    env: &ScopeEnv,
    ctx: &ScanCtx<'_>,
    depth: u8,
) -> Option<String> {
    let op = sel.child_by_field_name("operand")?;
    let field = node_text(sel.child_by_field_name("field")?, ctx.src);
    let owner_hint = infer_expr_hint_d(op, false, env, ctx, depth + 1)?;
    if let Some(owner) = owner_hint.strip_prefix("type:")
        && let Some(found) = ctx
            .decls
            .struct_fields
            .get(&(owner.to_owned(), field.clone()))
    {
        return Some(found.clone());
    }
    Some(format!("field:{owner_hint}|{field}"))
}

fn infer_call_return_hint(
    call: Node<'_>,
    multi_return: bool,
    env: &ScopeEnv,
    ctx: &ScanCtx<'_>,
    depth: u8,
) -> Option<String> {
    let func = call.child_by_field_name("function")?;
    if let Some(builtin) = infer_new_builtin_hint(call, func, env, ctx.src) {
        return Some(builtin);
    }
    let prefix = if multi_return { "ret?:" } else { "ret:" };
    infer_static_or_inst_hint(func, prefix, env, ctx)
        .or_else(|| infer_method_return_hint(func, env, ctx, depth))
}

fn infer_static_or_inst_hint(
    func: Node<'_>,
    prefix: &str,
    env: &ScopeEnv,
    ctx: &ScanCtx<'_>,
) -> Option<String> {
    if func.kind() == "index_expression" {
        let op = func.child_by_field_name("operand")?;
        return static_callable_name(op, env, ctx).map(|(n, _)| format!("inst_{prefix}{n}"));
    }
    static_callable_name(func, env, ctx).map(|(n, _)| format!("{prefix}{}", n))
}

fn infer_new_builtin_hint(
    call: Node<'_>,
    func: Node<'_>,
    env: &ScopeEnv,
    src: &[u8],
) -> Option<String> {
    if func.kind() != "identifier" || node_text(func, src) != "new" || env.is_bound("new") {
        return None;
    }
    let arg = call.child_by_field_name("arguments")?.named_child(0)?;
    let name = bare_type_name(&node_text(arg, src));
    (!name.is_empty()).then(|| format!("type:{name}"))
}

fn infer_method_return_hint(
    func: Node<'_>,
    env: &ScopeEnv,
    ctx: &ScanCtx<'_>,
    depth: u8,
) -> Option<String> {
    if func.kind() != "selector_expression" {
        return None;
    }
    let op = func.child_by_field_name("operand")?;
    let field = func.child_by_field_name("field")?;
    let recv_hint = infer_expr_hint_d(op, false, env, ctx, depth + 1)?;
    Some(format!("mret:{recv_hint}|{}", node_text(field, ctx.src)))
}

#[cfg(test)]
mod peel_tests {
    #![expect(
        clippy::expect_used,
        reason = "intentional invariant panics whose expect messages document the reason"
    )]
    use super::*;
    use crate::GoLanguage;
    use crate::extract::items;
    use phantom_fractal_lang::{Extract, Language, RefKind};
    use tree_sitter::{Node, Parser, Tree};

    fn parse_go(source: &str) -> Tree {
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_go::LANGUAGE.into())
            .expect("grammar");
        parser.parse(source, None).expect("parse")
    }

    fn first_binary(root: Node<'_>) -> Option<Node<'_>> {
        if root.kind() == "binary_expression" {
            return Some(root);
        }
        let mut cursor = root.walk();
        for child in root.children(&mut cursor) {
            if let Some(found) = first_binary(child) {
                return Some(found);
            }
        }
        None
    }

    fn max_single_block_chain_depth(mut cur: Node<'_>) -> usize {
        let mut depth = 0usize;
        while let Some(next) = next_single_child_block(cur) {
            depth += 1;
            cur = next;
        }
        depth
    }

    fn func_body_decl(root: Node<'_>) -> Option<Node<'_>> {
        if root.kind() == "function_declaration" {
            return root.child_by_field_name("body");
        }
        let mut cursor = root.walk();
        for child in root.children(&mut cursor) {
            if let Some(body) = func_body_decl(child) {
                return Some(body);
            }
        }
        None
    }

    fn deepest_peelable_block(root: Node<'_>) -> Option<(Node<'_>, usize)> {
        let mut best: Option<(Node<'_>, usize)> = None;
        fn visit<'a>(node: Node<'a>, best: &mut Option<(Node<'a>, usize)>) {
            if node.kind() == "block" {
                let depth = max_single_block_chain_depth(node);
                if depth > 0 && best.as_ref().is_none_or(|(_, d)| depth > *d) {
                    *best = Some((node, depth));
                }
            }
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                visit(child, best);
            }
        }
        visit(root, &mut best);
        best
    }

    #[test]
    fn equality_binary_still_records_calls() {
        let lang = GoLanguage::new();
        let ext = lang
            .extract("package p\nfunc F() bool { return (1 == 2) && callee() }\n")
            .unwrap();
        assert!(
            ext.refs
                .iter()
                .any(|r| r.kind == RefKind::Call && r.text == "callee")
        );
    }

    #[test]
    fn is_plus_chain_rejects_subtraction() {
        let src = "package p\nvar x = a - b\n";
        let tree = parse_go(src);
        let bin = first_binary(tree.root_node()).expect("binary");
        assert!(!is_plus_chain(bin, src.as_bytes()));
    }

    #[test]
    fn is_plus_binary_requires_plus_binary_shape() {
        let minus = "package p\nvar x = a - b\n";
        let tree = parse_go(minus);
        let bin = first_binary(tree.root_node()).expect("binary");
        assert!(!is_plus_binary(bin, minus.as_bytes()));
        let plus = "package p\nvar x = a + b\n";
        let tree2 = parse_go(plus);
        let bin2 = first_binary(tree2.root_node()).expect("binary");
        assert!(is_plus_binary(bin2, plus.as_bytes()));
    }

    #[test]
    fn plus_chain_scan_visits_only_on_plus_path() {
        let lang = GoLanguage::new();
        let src = "package p\nfunc F() int { return (((((((\"a\" + \"b\") + Side()) + 1))))); }\n";
        let ext = lang.extract(src).unwrap();
        assert!(
            ext.refs
                .iter()
                .any(|r| r.kind == RefKind::Call && r.text == "Side")
        );
        let minus = lang
            .extract("package p\nfunc G() { _ = a - callee() }\n")
            .unwrap();
        assert!(
            minus
                .refs
                .iter()
                .any(|r| r.kind == RefKind::Call && r.text == "callee")
        );
    }

    #[test]
    fn next_single_child_block_none_when_not_a_chain() {
        let tree = parse_go("package p\nfunc G() { return 1 }\n");
        let body = func_body_decl(tree.root_node()).expect("body");
        assert!(next_single_child_block(body).is_none());
        let tree2 = parse_go("package p\nfunc G() { A(); B() }\n");
        let body2 = func_body_decl(tree2.root_node()).expect("body");
        assert!(next_single_child_block(body2).is_none());
        let tree3 = parse_go("package p\nfunc G() int { x := 1; return x }\n");
        let body3 = func_body_decl(tree3.root_node()).expect("body");
        assert!(next_single_child_block(body3).is_none());
    }

    #[test]
    fn plus_chain_minus_on_left_spine_still_finds_calls() {
        let lang = GoLanguage::new();
        let ext = lang
            .extract("package p\nfunc F() int { return (f2() - f3()) + f1() + f4() }\n")
            .unwrap();
        for name in ["f1", "f2", "f3", "f4"] {
            assert!(
                ext.refs
                    .iter()
                    .any(|r| r.kind == RefKind::Call && r.text == name),
                "missing {name}"
            );
        }
    }

    #[test]
    fn plus_chain_spine_and_minus_rhs_are_collected() {
        let lang = GoLanguage::new();
        let ext = lang
            .extract("package p\nfunc F() { _ = A() + (B() - C()) }\n")
            .unwrap();
        for name in ["A", "B", "C"] {
            assert!(
                ext.refs
                    .iter()
                    .any(|r| r.kind == RefKind::Call && r.text == name),
                "missing call {name}"
            );
        }
        let mut src = String::from("package p\nfunc F() int { return f1()");
        for n in 2..=12 {
            src.push_str(&format!(" + f{n}()"));
        }
        src.push_str(" }\n");
        let ext = lang.extract(&src).unwrap();
        for n in 1..=12 {
            let want = format!("f{n}");
            assert!(
                ext.refs
                    .iter()
                    .any(|r| r.kind == RefKind::Call && r.text == want),
                "missing {want}"
            );
        }
    }

    #[test]
    fn peel_single_child_blocks_reaches_return_block() {
        let mut src = String::from("package p\nfunc G() int {\n");
        for _ in 0..24 {
            src.push('{');
        }
        src.push_str("return Tail()\n");
        for _ in 0..24 {
            src.push('}');
        }
        src.push_str("\n}\n");
        let tree = parse_go(&src);
        let (start, depth) = deepest_peelable_block(tree.root_node()).expect("peelable chain");
        assert!(depth >= 20, "expected deep single-block chain, got {depth}");
        let peeled = peel_single_child_blocks(start);
        assert!(
            max_single_block_chain_depth(peeled) < depth,
            "peel should shorten the chain"
        );
        let stmt_list = peeled
            .named_child(0)
            .filter(|n| n.kind() == "statement_list")
            .expect("statement_list");
        let mut walk = stmt_list.walk();
        assert!(
            stmt_list
                .named_children(&mut walk)
                .any(|c| c.kind() == "return_statement"),
            "peel should expose return in the inner statement list"
        );
    }

    fn elseif_chain_body(n: usize) -> String {
        let mut src = String::from("package p\nfunc F() int {\nif x == 0 { return 0 }\n");
        for i in 1..n {
            src.push_str(&format!("else if x == {i} {{ return {i} }}\n"));
        }
        src.push_str("return -1\n}\n");
        src
    }

    fn scan_exceeded_for_limits(src: &str, limits: ScanLimits) -> bool {
        let tree = parse_go(src);
        let mut out = Extract::default();
        let decls = items::collect_top_level(tree.root_node(), src.as_bytes(), &mut out);
        scan_bodies_with_limits(&decls, src.as_bytes(), &mut out, limits)
    }

    fn scan_exceeded_for_budget(src: &str, max_visits: usize) -> bool {
        scan_exceeded_for_limits(
            src,
            ScanLimits {
                max_visits,
                max_stack_depth: 131_072,
            },
        )
    }

    fn nested_if_stack_stressor() -> String {
        let mut src = String::from("package p\nfunc F() int {\n");
        for i in 0..24 {
            src.push_str(&format!("if x == {i} {{ return {i}\n"));
        }
        for _ in 0..24 {
            src.push('}');
        }
        src.push_str("\nreturn -1\n}\n");
        src
    }

    #[test]
    fn visit_count_exceeds_budget_is_strictly_greater() {
        assert!(!visit_count_exceeds_budget(0, 32));
        assert!(!visit_count_exceeds_budget(32, 32));
        assert!(visit_count_exceeds_budget(33, 32));
    }

    #[test]
    fn stack_depth_exceeds_budget_is_strictly_greater() {
        assert!(!stack_depth_exceeds_budget(0, 8));
        assert!(!stack_depth_exceeds_budget(8, 8));
        assert!(stack_depth_exceeds_budget(9, 8));
    }

    #[test]
    fn scan_stack_backstop_is_strictly_greater_than_budget() {
        let src = nested_if_stack_stressor();
        let mut lo = 1usize;
        let mut hi = 512usize;
        let mut sufficient = hi;
        while lo <= hi {
            let mid = (lo + hi) / 2;
            if scan_exceeded_for_limits(
                &src,
                ScanLimits {
                    max_visits: 8_388_608,
                    max_stack_depth: mid,
                },
            ) {
                lo = mid + 1;
            } else {
                sufficient = mid;
                hi = mid - 1;
            }
        }
        assert!(sufficient < 512, "expected a finite stack budget");
        assert!(!scan_exceeded_for_limits(
            &src,
            ScanLimits {
                max_visits: 8_388_608,
                max_stack_depth: sufficient,
            },
        ));
        assert!(scan_exceeded_for_limits(
            &src,
            ScanLimits {
                max_visits: 8_388_608,
                max_stack_depth: sufficient - 1,
            },
        ));
    }

    #[test]
    fn scan_visit_backstop_is_strictly_greater_than_budget() {
        let src = elseif_chain_body(12);
        let mut lo = 1usize;
        let mut hi = 4096usize;
        let mut sufficient = hi;
        while lo <= hi {
            let mid = (lo + hi) / 2;
            if scan_exceeded_for_budget(&src, mid) {
                lo = mid + 1;
            } else {
                sufficient = mid;
                hi = mid - 1;
            }
        }
        assert!(sufficient < 4096, "expected a finite visit budget");
        assert!(!scan_exceeded_for_budget(&src, sufficient));
        assert!(scan_exceeded_for_budget(&src, sufficient - 1));
    }

    #[test]
    fn scan_visit_backstop_trips_under_tight_budget() {
        let mut src = String::from("package p\nfunc F() int {\nif x == 0 { return 0 }\n");
        for i in 1..80 {
            src.push_str(&format!("else if x == {i} {{ return {i} }}\n"));
        }
        src.push_str("return -1\n}\n");
        let tree = parse_go(&src);
        let mut out = Extract::default();
        let decls = items::collect_top_level(tree.root_node(), src.as_bytes(), &mut out);
        let exceeded = scan_bodies_with_limits(
            &decls,
            src.as_bytes(),
            &mut out,
            ScanLimits {
                max_visits: 48,
                max_stack_depth: 131_072,
            },
        );
        assert!(exceeded);
    }

    #[test]
    fn scan_stack_backstop_trips_under_tight_budget() {
        let mut src = String::from("package p\nfunc F() int {\n");
        for i in 0..48 {
            src.push_str(&format!("if x == {i} {{ return {i}\n"));
        }
        for _ in 0..48 {
            src.push('}');
        }
        src.push_str("\nreturn -1\n}\n");
        let tree = parse_go(&src);
        let mut out = Extract::default();
        let decls = items::collect_top_level(tree.root_node(), src.as_bytes(), &mut out);
        let exceeded = scan_bodies_with_limits(
            &decls,
            src.as_bytes(),
            &mut out,
            ScanLimits {
                max_visits: 8_388_608,
                max_stack_depth: 8,
            },
        );
        assert!(exceeded);
    }

    #[test]
    fn scan_any_depth_true_when_later_body_trips() {
        let mut src = String::from(
            "package p\nfunc Ok() int { return 1 }\nfunc Bad() int {\nif x == 0 { return 0 }\n",
        );
        for i in 1..80 {
            src.push_str(&format!("else if x == {i} {{ return {i} }}\n"));
        }
        src.push_str("return -1\n}\n");
        let tree = parse_go(&src);
        let mut out = Extract::default();
        let decls = items::collect_top_level(tree.root_node(), src.as_bytes(), &mut out);
        let exceeded = scan_bodies_with_limits(
            &decls,
            src.as_bytes(),
            &mut out,
            ScanLimits {
                max_visits: 32,
                max_stack_depth: 131_072,
            },
        );
        assert!(exceeded);
    }

    #[test]
    fn lone_block_in_statement_list_rejects_multiple_statements() {
        let src = "package p\nfunc F() { a(); b() }\n";
        let tree = parse_go(src);
        let mut walk = tree.root_node().walk();
        let func = tree
            .root_node()
            .named_children(&mut walk)
            .find(|n| n.kind() == "function_declaration")
            .expect("func");
        let body = func.child_by_field_name("body").expect("body");
        let mut inner = body.walk();
        let stmt_list = body
            .named_children(&mut inner)
            .find(|n| n.kind() == "statement_list")
            .expect("stmt_list");
        assert!(lone_block_in_statement_list(stmt_list).is_none());
    }

    #[test]
    fn single_block_chain_still_reaches_call() {
        let lang = GoLanguage::new();
        let mut src = String::from("package p\nfunc G() int {\n");
        for _ in 0..24 {
            src.push('{');
        }
        src.push_str("return Tail()\n");
        for _ in 0..24 {
            src.push('}');
        }
        src.push_str("\n}\nfunc Tail() int { return 1 }\n");
        let ext = lang.extract(&src).unwrap();
        assert!(
            ext.refs
                .iter()
                .any(|r| r.kind == RefKind::Call && r.text == "Tail")
        );
    }

    #[test]
    fn test_scan_limits_restore_the_previous_limits() {
        let outer = with_test_scan_limits(7, 9, || {
            let nested = with_test_scan_limits(11, 13, default_scan_limits);
            assert_eq!((nested.max_visits, nested.max_stack_depth), (11, 13));
            default_scan_limits()
        });
        assert_eq!((outer.max_visits, outer.max_stack_depth), (7, 9));
        let base = default_scan_limits();
        assert_eq!(
            (base.max_visits, base.max_stack_depth),
            (MAX_VISITS, MAX_STACK_DEPTH)
        );
    }
}
