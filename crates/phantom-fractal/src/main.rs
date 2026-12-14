//! Phantom command line. Builds as both `phantom-fractal` and `fract`.
//!
//! `index PATH` stores the Rust files under PATH in a database in the data
//! directory and resolves their calls. `find NAME` looks symbols up in that
//! database and returns at most 100. `callers SYMBOL` and `callees SYMBOL`
//! return the stored call edges of one symbol, at most 100. `impact SYMBOL`
//! walks those edges backwards to say what a change to the symbol reaches,
//! at most `--limit` hits of it, and `impact --diff` walks them from every symbol the work tree changed
//! against HEAD or `--against REF`.
//! `show SYMBOL` gives one symbol's detail, members, and a capped look at
//! its edges, with its source under `--source`. `rank` lists the
//! best-ranked symbols or files, and `map` packs a ranked repo map into a
//! token budget. On a git root `index` also stores the co-change of the
//! history, and `cochange FILE` lists the files that change with FILE.
//! `--max-tokens` fits a read reply to a budget too. `status` says whether
//! the index is stale and why. `path FROM TO` finds a call path between
//! two symbols. `repos` lists the indexes in the data directory and
//! removes one, and `doctor` checks the install, neither printing a path.
//! `cycles` lists the modules or symbols that depend on each other in a
//! cycle, from the import or the call graph, and writes nothing. `--repo`
//! takes an index's key as well as a path. `version` says what this binary
//! is and needs no index. Each prints the JSON envelope from
//! `phantom-fractal-proto`, whose `meta` says, on every success that read
//! an index, whether that index is stale. `index` holds the database's
//! writer lock while it runs. `watch` holds it for as long as it runs,
//! polls the tree, and runs an index pass each time the tree settles
//! stale, printing one envelope line per pass. `mcp` serves the same
//! operations to an MCP client over stdin and stdout, for the trees named
//! by `--root` only. There are no other commands.
//!
//! This file only parses the arguments, calls one operation from `ops`,
//! and prints its envelope.

#![forbid(unsafe_code)]

mod api;
mod edit;
mod mcp;
mod ops;
mod watch;

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};
use phantom_fractal_analyze::{ImpactOptions, PATH_DEFAULT_DEPTH, PATH_MAX_DEPTH, PATH_MIN_DEPTH};
use phantom_fractal_git::Window;
use serde::Serialize;

use crate::ops::{
    CallsRequest, CochangeRequest, CountRequest, CyclesRequest, DiffRequest, DoctorRequest,
    FactsRequest, Failure, FindRequest, GraphKind, GraphRequest, ImpactRequest, IndexRequest,
    MapRequest, OrderRequest, PathRequest, RankKind, RankRequest, Reply, ShowRequest,
    StatusRequest, Target, VersionRequest, dispatch_cycles, dispatch_facts, parse_facts_kind,
};

/// Canon exit 1: usage or internal error.
const EXIT_ERROR: u8 = 1;

// Both binary names print the same text, so the name is fixed here
// rather than taken from argv[0].
#[derive(Parser)]
#[command(
    name = "phantom-fractal",
    bin_name = "phantom-fractal",
    version,
    arg_required_else_help = true,
    disable_help_subcommand = true
)]
struct Cli {
    /// Output is always the JSON envelope. Accepted anywhere, so a caller
    /// that asks for JSON is not refused; it changes nothing.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Index the Rust, Go, and TypeScript files under PATH. The database is written to the data
    /// directory, never under PATH. On a git root, also store the co-change
    /// of its history, read without running git.
    Index {
        path: PathBuf,
        /// Days of history before HEAD's commit the co-change scan reads,
        /// 1 to 3650.
        #[arg(long, default_value_t = Window::DEFAULT_DAYS,
              value_parser = clap::value_parser!(u32).range(1..=i64::from(Window::MAX_DAYS)))]
        cochange_days: u32,
        /// Most commits the co-change scan reads, 1 to 50000.
        #[arg(long, default_value_t = Window::DEFAULT_COMMITS,
              value_parser = clap::value_parser!(u32).range(1..=i64::from(Window::MAX_COMMITS)))]
        cochange_commits: u32,
    },
    /// Find indexed symbols by name.
    Find {
        query: String,
        /// Tree that was indexed. Defaults to the current directory.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Most estimated tokens the reply may cost, 1 to 100000. List
        /// entries are dropped in a fixed order to fit, and `data.tokens`
        /// says how many.
        #[arg(long, value_parser = max_tokens_range())]
        max_tokens: Option<u64>,
    },
    /// List the resolved calls to one symbol, by bare or qualified name,
    /// or the `path:line` it starts at.
    Callers {
        symbol: String,
        /// Tree that was indexed. Defaults to the current directory.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Most estimated tokens the reply may cost, 1 to 100000. List
        /// entries are dropped in a fixed order to fit, and `data.tokens`
        /// says how many.
        #[arg(long, value_parser = max_tokens_range())]
        max_tokens: Option<u64>,
    },
    /// List the resolved calls one symbol makes, by bare or qualified name.
    Callees {
        symbol: String,
        /// Tree that was indexed. Defaults to the current directory.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Most estimated tokens the reply may cost, 1 to 100000. List
        /// entries are dropped in a fixed order to fit, and `data.tokens`
        /// says how many.
        #[arg(long, value_parser = max_tokens_range())]
        max_tokens: Option<u64>,
    },
    /// Walk the calls into one symbol backwards: what a change to it reaches.
    Impact {
        /// A bare or qualified name, as `callers` takes. Give this or
        /// `--diff`, not both; the `--diff` options need `--diff`.
        #[arg(required_unless_present = "diff", conflicts_with = "diff")]
        symbol: Option<String>,
        /// Walk from every symbol the work tree changed against a base,
        /// HEAD unless `--against` names another, compared by raw bytes.
        #[arg(long)]
        diff: bool,
        /// With `--diff`: the work tree against HEAD, the default.
        #[arg(long, conflicts_with_all = ["symbol", "against"])]
        all: bool,
        /// With `--diff`: the work tree against a branch, a tag, or a commit
        /// id of at least 7 hex digits.
        #[arg(long, value_name = "REF", conflicts_with = "symbol")]
        against: Option<String>,
        /// Refused: a staged diff needs the git index, which is not read.
        #[arg(long, conflicts_with = "symbol")]
        staged: bool,
        /// Refused: an unstaged diff needs the git index, which is not read.
        #[arg(long, conflicts_with = "symbol")]
        unstaged: bool,
        /// Tree that was indexed. Defaults to the current directory.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Deepest level reported, 1 to 5.
        #[arg(long, default_value_t = ImpactOptions::default().max_depth,
              value_parser = clap::value_parser!(u8).range(1..=i64::from(ImpactOptions::MAX_DEPTH)))]
        depth: u8,
        /// Lowest path confidence reported, above 0 and at most 1.
        #[arg(long, default_value_t = ImpactOptions::default().min_confidence,
              value_parser = min_confidence)]
        min_confidence: f64,
        /// Leave tests out of the answer.
        #[arg(long)]
        no_tests: bool,
        /// Counts, reasons, and risk only, without the hits.
        #[arg(long)]
        summary: bool,
        /// Most hits listed over all depths, shallowest first, and most
        /// tests, 1 to 100. A cut group keeps its `total` and sets
        /// `truncated`, and `data.limit` counts what was left out. Above
        /// 100 it is used as 100, and `meta.limit` and `data.truncated` say
        /// so. Not with `--diff`.
        #[arg(long, conflicts_with = "diff", value_parser = limit_range())]
        limit: Option<u64>,
        /// Most estimated tokens the reply may cost, 1 to 100000. List
        /// entries are dropped in a fixed order to fit, and `data.tokens`
        /// says how many.
        #[arg(long, value_parser = max_tokens_range())]
        max_tokens: Option<u64>,
    },

    /// Replace, insert after, or delete one symbol's exact byte span, or
    /// apply a batch spec, behind a checkpoint.
    Edit {
        #[command(subcommand)]
        action: EditAction,
    },
    /// List, show, roll back, or prune this tree's checkpoints.
    Checkpoint {
        #[command(subcommand)]
        action: CheckpointAction,
    },
    /// SQL-capped structural facts for TOPS (seam 1b).
    Facts {
        /// What to return: summary counts or one row stream.
        #[arg(long, default_value = "summary")]
        kind: String,
        /// Limit to one language: rust, go, or ts.
        #[arg(long)]
        lang: Option<String>,
        /// Relative path prefix (boundary-safe; no absolute paths or ..).
        #[arg(long, value_name = "PREFIX")]
        path: Option<String>,
        /// Filter by visibility (Rust and Go only).
        #[arg(long = "visibility", value_name = "VIS")]
        visibility: Vec<String>,
        /// Tree that was indexed. Defaults to the current directory.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Most rows listed, 1 to 1000, default 200. Above 1000 is used as 1000.
        #[arg(long, value_parser = facts_limit_range())]
        limit: Option<u64>,
        /// Most estimated tokens the reply may cost, 1 to 100000.
        #[arg(long, value_parser = max_tokens_range())]
        max_tokens: Option<u64>,
    },
    /// Strongly connected components of the import or call graph.
    Cycles {
        /// Which graph: imports (the default) or calls.
        #[arg(long, default_value = "imports")]
        kind: String,
        /// Lowest call confidence reported, above 0 and at most 1. Calls only.
        #[arg(long, value_parser = min_confidence)]
        min_confidence: Option<f64>,
        /// Leave test symbols out of the call graph.
        #[arg(long)]
        exclude_tests: bool,
        /// Most components listed, 1 to 100. Above 100 is used as 100.
        #[arg(long, value_parser = cycles_limit_range())]
        limit: Option<u64>,
        /// Most estimated tokens the reply may cost, 1 to 100000.
        #[arg(long, value_parser = max_tokens_range())]
        max_tokens: Option<u64>,
        /// Tree that was indexed. Defaults to the current directory.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// Deterministic advisory ordering for the work-tree diff (TOPS seam 1).
    Order {
        /// Walk ordering from the work-tree diff against HEAD, or `--against`.
        #[arg(long)]
        diff: bool,
        /// The work tree against a branch, a tag, or a commit id of at least
        /// 7 hex digits.
        #[arg(long, value_name = "REF")]
        against: Option<String>,
        /// Return ordered lists even when the index is stale or the diff is
        /// incomplete.
        #[arg(long)]
        allow_stale: bool,
        /// Tree that was indexed. Defaults to the current directory.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Deepest level reported, 1 to 5.
        #[arg(long, default_value_t = ImpactOptions::default().max_depth,
              value_parser = clap::value_parser!(u8).range(1..=i64::from(ImpactOptions::MAX_DEPTH)))]
        depth: u8,
        /// Lowest path confidence reported, above 0 and at most 1.
        #[arg(long, default_value_t = ImpactOptions::default().min_confidence,
              value_parser = min_confidence)]
        min_confidence: f64,
        /// Most tests listed, 1 to 1000, default 200. Above 1000 is used as
        /// 1000 and `meta.limit` says so.
        #[arg(long, value_parser = order_limit_range())]
        limit: Option<u64>,
        /// Most estimated tokens the reply may cost, 1 to 100000.
        #[arg(long, value_parser = max_tokens_range())]
        max_tokens: Option<u64>,
    },
    /// Show one symbol's detail, members, callers, and callees, by name or
    /// by stable key.
    Show {
        /// A bare or qualified name, as `callers` takes. Give this or
        /// `--id`, not both.
        #[arg(required_unless_present = "id", conflicts_with = "id")]
        symbol: Option<String>,
        /// The symbol's exact stable key.
        #[arg(long)]
        id: Option<String>,
        /// Tree that was indexed. Defaults to the current directory.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Also return the symbol's source lines.
        #[arg(long)]
        source: bool,
        /// Most estimated tokens the reply may cost, 1 to 100000. List
        /// entries are dropped in a fixed order to fit, and `data.tokens`
        /// says how many.
        #[arg(long, value_parser = max_tokens_range())]
        max_tokens: Option<u64>,
    },
    /// List the best-ranked symbols, or files, of the index.
    Rank {
        /// Rank files instead of symbols.
        #[arg(long, conflicts_with = "symbols")]
        files: bool,
        /// Rank symbols, the default.
        #[arg(long)]
        symbols: bool,
        /// An indexed file, relative to the repo, to personalise the rank
        /// to. Repeatable, at most 100 times.
        #[arg(long = "focus", value_name = "PATH")]
        focus: Vec<String>,
        /// Most hits returned, 1 to 100. Above 100 it is used as 100, and
        /// `meta.limit` says so.
        #[arg(long, default_value_t = ops::rank::DEFAULT_LIMIT, value_parser = limit_range())]
        limit: u64,
        /// Tree that was indexed. Defaults to the current directory.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Most estimated tokens the reply may cost, 1 to 100000. List
        /// entries are dropped in a fixed order to fit, and `data.tokens`
        /// says how many.
        #[arg(long, value_parser = max_tokens_range())]
        max_tokens: Option<u64>,
    },
    /// List the files that tend to change with FILE, from the co-change
    /// `index` stored on a git root. With `--count`, the raw count of
    /// commits each tracked file shared with FILE instead.
    Cochange {
        /// An indexed file, relative to the repo; with `--count`, any
        /// tracked file.
        file: String,
        /// Raw counts: every tracked file, one per shared commit, no decay
        /// and no lift floor, over the stored scan's window.
        #[arg(long, conflicts_with = "min_lift")]
        count: bool,
        /// Lowest lift listed, a number from 0 to 1000.
        #[arg(long, default_value_t = ops::cochange::DEFAULT_MIN_LIFT, value_parser = min_lift)]
        min_lift: f64,
        /// Most partners returned, 1 to 100. Above 100 it is used as 100,
        /// and `meta.limit` says so.
        #[arg(long, default_value_t = ops::cochange::DEFAULT_LIMIT, value_parser = limit_range())]
        limit: u64,
        /// Tree that was indexed. Defaults to the current directory.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Most estimated tokens the reply may cost, 1 to 100000. List
        /// entries are dropped in a fixed order to fit, and `data.tokens`
        /// says how many.
        #[arg(long, value_parser = max_tokens_range())]
        max_tokens: Option<u64>,
    },
    /// Pack a ranked map of the repo into a budget of estimated tokens.
    Map {
        /// The most estimated tokens the map may cost, 1 to 100000.
        #[arg(long,
              value_parser = clap::value_parser!(u64).range(ops::map::BUDGET_MIN..=ops::map::BUDGET_MAX))]
        budget: u64,
        /// An indexed file, relative to the repo, to put first. Repeatable,
        /// at most 100 times.
        #[arg(long = "focus", value_name = "PATH")]
        focus: Vec<String>,
        /// How much of each file to print.
        #[arg(long, default_value = "symbols",
              value_parser = ["files", "symbols", "full"])]
        detail: String,
        /// Tree that was indexed. Defaults to the current directory.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// Export the index as one graph snapshot: nodes are files, or symbols
    /// with their stable keys, and edges are the stored calls, impls and
    /// embeds. `--focus` returns one node's neighbourhood out to `--depth`;
    /// above `--max-nodes` the highest-ranked nodes are kept and
    /// `truncated` is true. A truncated or stale graph is not `exact`.
    Graph {
        /// Granularity: files, the default, or symbols.
        #[arg(long, default_value = "file", value_parser = ["file", "symbol"])]
        kind: String,
        /// An indexed file path, or a symbol as `show` takes it: return only
        /// its neighbourhood out to `--depth`.
        #[arg(long)]
        focus: Option<String>,
        /// Hops in both directions from `--focus`, 1 to 5. Ignored without
        /// one.
        #[arg(long, default_value_t = ops::graph::DEPTH_DEFAULT,
              value_parser = clap::value_parser!(u8).range(1..=i64::from(ops::graph::DEPTH_MAX)))]
        depth: u8,
        /// Most nodes returned, 1 to 20000. Above it the highest-ranked
        /// nodes are kept, `truncated` is true and the reply is not exact.
        #[arg(long, default_value_t = ops::graph::MAX_NODES_DEFAULT,
              value_parser = clap::value_parser!(u64).range(1..=ops::graph::MAX_NODES_MAX))]
        max_nodes: u64,
        /// Tree that was indexed. Defaults to the current directory.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// Say whether the index is stale and why: what an index pass would
    /// change, HEAD now and at the last pass, the stored counts, versions
    /// and epochs, and whether a writer holds the index. Writes nothing.
    Status {
        /// Tree that was indexed. Defaults to the current directory.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// Find a call path from FROM to TO: the shortest over calls and
    /// members, the surest among those, or the farthest symbol FROM
    /// reaches when there is none.
    Path {
        /// A stable key, or a name as `show` takes it.
        from: String,
        /// A stable key, or a name as `show` takes it.
        to: String,
        /// The most edges walked, 1 to 20.
        #[arg(long, default_value_t = PATH_DEFAULT_DEPTH,
              value_parser = clap::value_parser!(u8).range(i64::from(PATH_MIN_DEPTH)..=i64::from(PATH_MAX_DEPTH)))]
        max_depth: u8,
        /// Most estimated tokens the reply may cost, 1 to 100000. No hop is
        /// dropped: a path that does not fit is `budget_too_small`.
        #[arg(long, value_parser = max_tokens_range())]
        max_tokens: Option<u64>,
        /// Tree that was indexed. Defaults to the current directory.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// List the indexes in the data directory by key, or remove one.
    Repos {
        #[command(subcommand)]
        action: Option<ReposAction>,
    },
    /// Check the data directory, the indexes, and this binary, without
    /// writing or repairing anything. Always exits 0; `ok` is the verdict.
    Doctor,
    /// Keep the index of a tree fresh while it is edited: poll it, and
    /// run an index pass each time it settles stale, one envelope line per
    /// pass. Holds the writer lock until killed or until --max-batches
    /// passes have run.
    Watch {
        /// Tree to keep indexed. Defaults to the current directory.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Milliseconds between probes of the tree, 100 to 10000.
        #[arg(long, default_value_t = watch::DEFAULT_INTERVAL_MS,
              value_parser = clap::value_parser!(u64).range(watch::INTERVAL_MS_MIN..=watch::INTERVAL_MS_MAX))]
        interval_ms: u64,
        /// Milliseconds a stale tree must hold still before a pass, 50 to
        /// 5000.
        #[arg(long, default_value_t = watch::DEFAULT_DEBOUNCE_MS,
              value_parser = clap::value_parser!(u64).range(watch::DEBOUNCE_MS_MIN..=watch::DEBOUNCE_MS_MAX))]
        debounce_ms: u64,
        /// Exit 0 after this many passes, 1 to 1000000. Without it, runs
        /// until killed.
        #[arg(long,
              value_parser = clap::value_parser!(u64).range(watch::MAX_BATCHES_MIN..=watch::MAX_BATCHES_MAX))]
        max_batches: Option<u64>,
    },
    /// Print the name, version, and commit of this binary. Needs no index.
    Version,
    /// Serve the read operations to an MCP client: JSON-RPC on stdin and
    /// stdout until stdin closes.
    Mcp {
        /// Also offer the `index_repo` tool, which writes the data directory.
        #[arg(long)]
        allow_index: bool,
        /// Also offer the edit and checkpoint tools, which write the tree.
        #[arg(long)]
        allow_edit: bool,
        /// A tree the tools may read, and `index_repo` may index.
        /// Repeatable. Defaults to the current directory.
        #[arg(long = "root", value_name = "PATH")]
        root: Vec<PathBuf>,
    },
    /// Serve the same operations over HTTP/1.1, on a Unix socket by
    /// default, or on loopback with a bearer token.
    Serve {
        /// The Unix socket to bind. Defaults to `run/api.sock` under the
        /// data directory.
        #[arg(long, value_name = "PATH", conflicts_with = "port")]
        socket: Option<PathBuf>,
        /// Bind 127.0.0.1 on this port instead of the Unix socket, and
        /// require the bearer token in `run/token`.
        #[arg(long, value_name = "PORT")]
        port: Option<u16>,
        /// Offer `POST /v1/repos/{key}/index` and `DELETE
        /// /v1/repos/{key}`, which write the data directory.
        #[arg(long)]
        allow_index: bool,
        /// Offer the edit and checkpoint routes, which write the tree.
        #[arg(long)]
        allow_edit: bool,
        /// The data directory holding `run/` for this server; it also
        /// decides which indexes the routes can reach. Defaults to the
        /// same directory every other command uses.
        #[arg(long, value_name = "PATH")]
        data_dir: Option<PathBuf>,
    },
    /// Print the OpenAPI 3.1 document the HTTP API serves, and nothing else.
    Openapi,
    /// Print, and never write, the MCP server snippet one harness pastes
    /// into its configuration: the canonical binary, read-only, no flags.
    McpConfig {
        /// The harness whose configuration the snippet is shaped for.
        #[arg(long, value_enum)]
        harness: mcp::config::Harness,
    },
}

#[derive(Subcommand)]
enum ReposAction {
    /// List every index: its key, its tree's directory name, whether it is
    /// stale, and its file and symbol counts. The default.
    List,
    /// Delete the index with this key, unless a writer holds it.
    Remove {
        /// A key, as `repos list` prints it.
        key: String,
        /// Remove even a key whose checkpoint is mid-write or mid-rollback.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum EditAction {
    /// Replace a symbol's whole span with a body.
    Replace {
        #[command(flatten)]
        args: BodyArgs,
    },
    /// Insert a body after a symbol's span.
    InsertAfter {
        #[command(flatten)]
        args: BodyArgs,
    },
    /// Delete a symbol's whole span.
    Delete {
        #[command(flatten)]
        args: DeleteArgs,
    },
    /// Apply every edit a spec file lists, as one checkpoint.
    Batch {
        #[command(flatten)]
        args: BatchArgs,
    },
    /// Rename a symbol, previewing every site unless `--apply` is given.
    Rename {
        #[command(flatten)]
        args: RenameArgs,
    },
}

/// The arguments of `edit rename`.
#[derive(Debug, Args)]
struct RenameArgs {
    /// The symbol to rename, by bare or qualified name.
    symbol: String,
    /// The name it becomes.
    new_name: String,
    /// The flags that decide whether and when the rename writes.
    #[command(flatten)]
    write: RenameWriteFlags,
    /// Also rewrite lexical `text_match` sites.
    #[arg(long)]
    include_text: bool,
    /// Lowest edge confidence a reference site may have, above 0 and at
    /// most 1.
    #[arg(long, default_value_t = crate::edit::rename::MIN_CONFIDENCE_DEFAULT,
          value_parser = min_confidence)]
    min_confidence: f64,
    /// Allow a Go rename that changes what the package exports.
    #[arg(long)]
    allow_visibility_change: bool,
    /// Tree that was indexed. Defaults to the current directory.
    #[arg(long, default_value = ".")]
    repo: PathBuf,
}

/// The two flags that decide whether and when `edit rename` writes.
#[derive(Debug, Args)]
struct RenameWriteFlags {
    /// Write the changes; without this the command only previews them.
    #[arg(long)]
    apply: bool,
    /// Reindex the tree before planning, when it is stale, and after
    /// applying.
    #[arg(long)]
    reindex: bool,
}

/// The flags every edit subcommand carries.
#[derive(Debug, Clone, Copy, Args)]
struct EditFlags {
    /// Report what would change, and write nothing.
    #[arg(long)]
    dry_run: bool,
    /// Reindex the tree after the edit.
    #[arg(long)]
    reindex: bool,
}

/// The arguments of an edit that carries a body.
#[derive(Debug, Args)]
struct BodyArgs {
    /// The symbol to edit, by bare or qualified name.
    symbol: String,
    /// The text to write over, or after, the span.
    #[arg(long, conflicts_with = "body_file")]
    body: Option<String>,
    /// A file whose text is written over, or after, the span.
    #[arg(long, value_name = "PATH", conflicts_with = "body")]
    body_file: Option<PathBuf>,
    #[command(flatten)]
    flags: EditFlags,
    /// Tree that was indexed. Defaults to the current directory.
    #[arg(long, default_value = ".")]
    repo: PathBuf,
}

/// The arguments of `edit delete`.
#[derive(Debug, Args)]
struct DeleteArgs {
    /// The symbol to delete, by bare or qualified name.
    symbol: String,
    #[command(flatten)]
    flags: EditFlags,
    /// Tree that was indexed. Defaults to the current directory.
    #[arg(long, default_value = ".")]
    repo: PathBuf,
}

/// The arguments of `edit batch`.
#[derive(Debug, Args)]
struct BatchArgs {
    /// The JSON spec: an `edits` array of `op`, `symbol`, and `body`.
    #[arg(long, value_name = "JSON_PATH")]
    spec: PathBuf,
    #[command(flatten)]
    flags: EditFlags,
    /// Tree that was indexed. Defaults to the current directory.
    #[arg(long, default_value = ".")]
    repo: PathBuf,
}

impl EditAction {
    /// This action's `--repo`.
    fn repo_mut(&mut self) -> &mut PathBuf {
        match self {
            Self::Replace { args } | Self::InsertAfter { args } => &mut args.repo,
            Self::Delete { args } => &mut args.repo,
            Self::Batch { args } => &mut args.repo,
            Self::Rename { args } => &mut args.repo,
        }
    }
}

impl CheckpointAction {
    /// This action's `--repo`.
    fn repo_mut(&mut self) -> &mut PathBuf {
        match self {
            Self::List { repo }
            | Self::Show { repo, .. }
            | Self::Rollback { repo, .. }
            | Self::Prune { repo, .. } => repo,
        }
    }
}

#[derive(Subcommand)]
enum CheckpointAction {
    /// Every checkpoint of this tree's index, newest first.
    List {
        /// Tree that was indexed. Defaults to the current directory.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// One checkpoint, with its files.
    Show {
        /// The checkpoint's id.
        id: String,
        /// Tree that was indexed. Defaults to the current directory.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// Restore one checkpoint's files.
    Rollback {
        /// The checkpoint's id.
        id: String,
        /// Overlook a moved index, drifted bytes, or a no-op checkpoint.
        #[arg(long)]
        force: bool,
        /// Reindex the tree after the restore.
        #[arg(long)]
        reindex: bool,
        /// Tree that was indexed. Defaults to the current directory.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// Drop the oldest checkpoints beyond the limits.
    Prune {
        /// Most checkpoints to keep.
        #[arg(long)]
        max_count: Option<u64>,
        /// Days to keep a checkpoint.
        #[arg(long)]
        max_age_days: Option<u64>,
        /// Tree that was indexed. Defaults to the current directory.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
}

/// Runs one `edit` subcommand: a rename has its own engine and reply
/// shape, and the rest build an edit request and dispatch it.
fn edit_reply(action: EditAction) -> ExitCode {
    match action {
        EditAction::Rename { args } => emit(edit::rename::dispatch_rename(&rename_edit(args))),
        EditAction::Replace { args } => emit(edit::dispatch_edit(&body_edit(
            edit::Operation::Replace,
            args,
        ))),
        EditAction::InsertAfter { args } => emit(edit::dispatch_edit(&body_edit(
            edit::Operation::InsertAfter,
            args,
        ))),
        EditAction::Delete { args } => emit(edit::dispatch_edit(&plain_edit(
            edit::Operation::Delete,
            args,
        ))),
        EditAction::Batch { args } => emit(edit::dispatch_edit(&spec_edit(args))),
    }
}

/// A rename request, which previews unless `--apply` is given.
fn rename_edit(args: RenameArgs) -> edit::rename::RenameRequest {
    edit::rename::RenameRequest {
        symbol: args.symbol,
        new_name: args.new_name,
        apply: args.write.apply,
        lexical: if args.include_text {
            edit::rename::Lexical::Write
        } else {
            edit::rename::Lexical::Skip
        },
        min_confidence: args.min_confidence,
        allow_visibility_change: args.allow_visibility_change,
        reindex: args.write.reindex,
        repo: args.repo,
    }
}

/// A request whose body comes from `--body` or `--body-file`.
fn body_edit(operation: edit::Operation, args: BodyArgs) -> edit::EditRequest {
    edit::EditRequest {
        operation,
        symbol: Some(args.symbol),
        body: args.body,
        body_file: args.body_file,
        spec: None,
        entries: None,
        dry_run: args.flags.dry_run,
        reindex: args.flags.reindex,
        repo: args.repo,
    }
}

/// A request with no body at all.
fn plain_edit(operation: edit::Operation, args: DeleteArgs) -> edit::EditRequest {
    edit::EditRequest {
        operation,
        symbol: Some(args.symbol),
        body: None,
        body_file: None,
        spec: None,
        entries: None,
        dry_run: args.flags.dry_run,
        reindex: args.flags.reindex,
        repo: args.repo,
    }
}

/// A batch request, whose edits a spec file lists.
fn spec_edit(args: BatchArgs) -> edit::EditRequest {
    edit::EditRequest {
        operation: edit::Operation::Batch,
        symbol: None,
        body: None,
        body_file: None,
        spec: Some(args.spec),
        entries: None,
        dry_run: args.flags.dry_run,
        reindex: args.flags.reindex,
        repo: args.repo,
    }
}

/// The request one `checkpoint` subcommand asks for.
fn checkpoint_request(action: CheckpointAction) -> edit::CheckpointRequest {
    match action {
        CheckpointAction::List { repo } => edit::CheckpointRequest {
            action: edit::CheckpointAction::List,
            repo,
        },
        CheckpointAction::Show { id, repo } => edit::CheckpointRequest {
            action: edit::CheckpointAction::Show { id },
            repo,
        },
        CheckpointAction::Rollback {
            id,
            force,
            reindex,
            repo,
        } => edit::CheckpointRequest {
            action: edit::CheckpointAction::Rollback { id, force, reindex },
            repo,
        },
        CheckpointAction::Prune {
            max_count,
            max_age_days,
            repo,
        } => edit::CheckpointRequest {
            action: edit::CheckpointAction::Prune {
                max_count,
                max_age_days,
            },
            repo,
        },
    }
}

impl Command {
    /// The command's `--repo`, when it has one.
    fn repo_mut(&mut self) -> Option<&mut PathBuf> {
        match self {
            Self::Find { repo, .. }
            | Self::Callers { repo, .. }
            | Self::Callees { repo, .. }
            | Self::Impact { repo, .. }
            | Self::Facts { repo, .. }
            | Self::Cycles { repo, .. }
            | Self::Order { repo, .. }
            | Self::Show { repo, .. }
            | Self::Rank { repo, .. }
            | Self::Cochange { repo, .. }
            | Self::Map { repo, .. }
            | Self::Graph { repo, .. }
            | Self::Status { repo }
            | Self::Path { repo, .. }
            | Self::Watch { repo, .. } => Some(repo),
            Self::Edit { action } => Some(action.repo_mut()),
            Self::Checkpoint { action } => Some(action.repo_mut()),
            Self::Index { .. }
            | Self::Repos { .. }
            | Self::Doctor
            | Self::Version
            | Self::Serve { .. }
            | Self::Openapi
            | Self::McpConfig { .. }
            | Self::Mcp { .. } => None,
        }
    }
}

struct ImpactCommand {
    symbol: Option<String>,
    diff: bool,
    against: Option<String>,
    staged: bool,
    unstaged: bool,
    repo: PathBuf,
    depth: u8,
    min_confidence: f64,
    no_tests: bool,
    summary: bool,
    limit: Option<u64>,
    max_tokens: Option<u64>,
}

fn impact_command(args: ImpactCommand) -> ExitCode {
    let options = ImpactOptions {
        max_depth: args.depth,
        min_confidence: args.min_confidence,
        include_tests: !args.no_tests,
    };
    if args.staged || args.unstaged {
        emit::<()>(Err(ops::diff::staged_refusal()))
    } else if args.diff {
        emit(ops::impact_diff(&DiffRequest {
            against: args.against,
            repo: args.repo,
            options,
            summary: args.summary,
            max_tokens: args.max_tokens,
        }))
    } else {
        emit(ops::impact(&ImpactRequest {
            symbol: args.symbol.unwrap_or_default(),
            repo: args.repo,
            options,
            summary: args.summary,
            limit: args.limit,
            max_tokens: args.max_tokens,
        }))
    }
}

/// `cochange`, or with `--count` its raw counts, for the same file, limit,
/// tree and budget.
fn cochange_command(request: CochangeRequest, count: bool) -> ExitCode {
    if count {
        emit(ops::cochange_count(&CountRequest {
            file: request.file,
            limit: request.limit,
            repo: request.repo,
            max_tokens: request.max_tokens,
        }))
    } else {
        emit(ops::cochange(&request))
    }
}

fn main() -> ExitCode {
    let mut cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => return clap_exit(&err),
    };
    resolve_repo_key(&mut cli.command);
    dispatch(cli.command)
}

/// Every command, in five groups so each dispatcher stays under the crate's
/// CRAP ceiling (`rust-tops.yaml`). A group hands back a command it does not
/// own, and only [`dispatch_surface`] is total.
fn dispatch(command: Command) -> ExitCode {
    let mut pending = Some(command);
    dispatch_read(&mut pending)
        .or_else(|| dispatch_show(&mut pending))
        .or_else(|| dispatch_impact(&mut pending))
        .or_else(|| dispatch_order(&mut pending))
        .or_else(|| dispatch_facts_cycles(&mut pending))
        .or_else(|| dispatch_map(&mut pending))
        .or_else(|| dispatch_graph(&mut pending))
        .or_else(|| dispatch_views(&mut pending))
        .or_else(|| dispatch_write(&mut pending))
        .or_else(|| dispatch_process(&mut pending))
        .or_else(|| dispatch_config(&mut pending))
        .unwrap_or_else(|| dispatch_surface(&mut pending))
}

/// The harness config printer: it reads no index and writes nothing.
fn dispatch_config(pending: &mut Option<Command>) -> Option<ExitCode> {
    Some(match pending.take()? {
        Command::McpConfig { harness } => mcp::config::run(harness),
        other => {
            *pending = Some(other);
            return None;
        }
    })
}

/// The name lookups: find, callers and callees.
fn dispatch_read(pending: &mut Option<Command>) -> Option<ExitCode> {
    Some(match pending.take()? {
        Command::Find {
            query,
            repo,
            max_tokens,
        } => emit(ops::find(&FindRequest {
            query,
            repo,
            max_tokens,
        })),
        Command::Callers {
            symbol,
            repo,
            max_tokens,
        } => emit(ops::callers(&CallsRequest {
            symbol,
            repo,
            max_tokens,
        })),
        Command::Callees {
            symbol,
            repo,
            max_tokens,
        } => emit(ops::callees(&CallsRequest {
            symbol,
            repo,
            max_tokens,
        })),
        other => {
            *pending = Some(other);
            return None;
        }
    })
}

/// One symbol in full, and a call path between two.
fn dispatch_show(pending: &mut Option<Command>) -> Option<ExitCode> {
    Some(match pending.take()? {
        Command::Show {
            symbol,
            id,
            repo,
            source,
            max_tokens,
        } => show_command(ShowCommand {
            symbol,
            id,
            repo,
            source,
            max_tokens,
        }),
        Command::Path {
            from,
            to,
            max_depth,
            max_tokens,
            repo,
        } => emit(ops::symbol_path(&PathRequest {
            from,
            to,
            max_depth,
            repo,
            max_tokens,
        })),
        other => {
            *pending = Some(other);
            return None;
        }
    })
}

/// What a change to one symbol reaches, or to the diff.
fn dispatch_impact(pending: &mut Option<Command>) -> Option<ExitCode> {
    Some(match pending.take()? {
        Command::Impact {
            symbol,
            diff,
            all: _,
            against,
            staged,
            unstaged,
            repo,
            depth,
            min_confidence,
            no_tests,
            summary,
            limit,
            max_tokens,
        } => impact_command(ImpactCommand {
            symbol,
            diff,
            against,
            staged,
            unstaged,
            repo,
            depth,
            min_confidence,
            no_tests,
            summary,
            limit,
            max_tokens,
        }),
        other => {
            *pending = Some(other);
            return None;
        }
    })
}

/// The advisory work-tree ordering.
fn dispatch_order(pending: &mut Option<Command>) -> Option<ExitCode> {
    Some(match pending.take()? {
        Command::Order {
            diff,
            against,
            allow_stale,
            repo,
            depth,
            min_confidence,
            limit,
            max_tokens,
        } => emit_order(ops::dispatch_order(
            diff,
            OrderRequest {
                against,
                repo,
                options: ImpactOptions {
                    max_depth: depth,
                    min_confidence,
                    include_tests: true,
                },
                allow_stale,
                limit,
                max_tokens,
            },
        )),
        other => {
            *pending = Some(other);
            return None;
        }
    })
}

/// The SQL-capped facts and the cycle list.
fn dispatch_facts_cycles(pending: &mut Option<Command>) -> Option<ExitCode> {
    Some(match pending.take()? {
        Command::Facts {
            kind,
            lang,
            path,
            visibility,
            repo,
            limit,
            max_tokens,
        } => emit(dispatch_facts_command(
            kind, lang, path, visibility, repo, limit, max_tokens,
        )),
        Command::Cycles {
            kind,
            min_confidence,
            exclude_tests,
            limit,
            max_tokens,
            repo,
        } => emit(dispatch_cycles_command(CyclesCommand {
            kind,
            min_confidence,
            exclude_tests,
            limit,
            max_tokens,
            repo,
        })),
        other => {
            *pending = Some(other);
            return None;
        }
    })
}

/// The budgeted repo map.
fn dispatch_map(pending: &mut Option<Command>) -> Option<ExitCode> {
    Some(match pending.take()? {
        Command::Map {
            budget,
            focus,
            detail,
            repo,
        } => emit(ops::map(&MapRequest {
            budget,
            focus,
            // clap admits only the three names.
            detail: ops::map::detail(&detail).unwrap_or_default(),
            repo,
        })),
        other => {
            *pending = Some(other);
            return None;
        }
    })
}

/// The graph snapshot and the ranked list.
fn dispatch_graph(pending: &mut Option<Command>) -> Option<ExitCode> {
    Some(match pending.take()? {
        Command::Graph {
            kind,
            focus,
            depth,
            max_nodes,
            repo,
        } => emit(ops::graph(&GraphRequest {
            // clap admits only the two names.
            kind: GraphKind::parse(&kind).unwrap_or_default(),
            focus,
            depth,
            max_nodes,
            repo,
        })),
        Command::Rank {
            files,
            symbols: _,
            focus,
            limit,
            repo,
            max_tokens,
        } => emit(ops::rank(&RankRequest {
            kind: if files {
                RankKind::Files
            } else {
                RankKind::Symbols
            },
            focus,
            limit,
            repo,
            max_tokens,
        })),
        other => {
            *pending = Some(other);
            return None;
        }
    })
}

/// Co-change, freshness and the watcher.
fn dispatch_views(pending: &mut Option<Command>) -> Option<ExitCode> {
    Some(match pending.take()? {
        Command::Cochange {
            file,
            count,
            min_lift,
            limit,
            repo,
            max_tokens,
        } => {
            let request = CochangeRequest {
                file,
                min_lift,
                limit,
                repo,
                max_tokens,
            };
            cochange_command(request, count)
        }
        Command::Status { repo } => emit(ops::status(&StatusRequest { repo })),
        Command::Watch {
            repo,
            interval_ms,
            debounce_ms,
            max_batches,
        } => watch::run(&watch::WatchRequest {
            repo,
            interval: Duration::from_millis(interval_ms),
            debounce: Duration::from_millis(debounce_ms),
            max_batches,
        }),
        other => {
            *pending = Some(other);
            return None;
        }
    })
}

/// The commands that write: the index, edits, checkpoints, the registry.
fn dispatch_write(pending: &mut Option<Command>) -> Option<ExitCode> {
    Some(match pending.take()? {
        Command::Index {
            path,
            cochange_days,
            cochange_commits,
        } => emit(ops::index(&IndexRequest {
            path,
            window: Window {
                days: cochange_days,
                max_commits: cochange_commits,
            },
        })),
        Command::Edit { action } => edit_reply(action),
        Command::Checkpoint { action } => {
            emit(edit::dispatch_checkpoint(&checkpoint_request(action)))
        }
        Command::Repos { action } => repos_command(action),
        other => {
            *pending = Some(other);
            return None;
        }
    })
}

/// The MCP server, which reads stdin until it closes.
fn mcp_command(allow: &mcp::Allow, root: &[PathBuf]) -> ExitCode {
    mcp::serve(*allow, root)
}

/// The HTTP server, which runs until the process is killed.
fn serve_command(options: &api::ServeOptions) -> ExitCode {
    api::serve(options)
}

/// The process facts: what this binary is, and what the data directory is.
fn dispatch_process(pending: &mut Option<Command>) -> Option<ExitCode> {
    Some(match pending.take()? {
        Command::Doctor => emit(ops::doctor(&DoctorRequest)),
        Command::Version => emit(ops::version(&VersionRequest)),
        other => {
            *pending = Some(other);
            return None;
        }
    })
}

/// The surfaces that are not an index read: process facts and the servers.
fn dispatch_surface(pending: &mut Option<Command>) -> ExitCode {
    let Some(command) = pending.take() else {
        return emit::<()>(Err(ops::Failure::new(
            phantom_fractal_proto::ErrorKind::Usage,
            "this command has no dispatcher",
        )));
    };
    match command {
        Command::Mcp {
            allow_index,
            allow_edit,
            root,
        } => mcp_command(
            &mcp::Allow {
                index: allow_index,
                edit: allow_edit,
            },
            &root,
        ),
        Command::Serve {
            socket,
            port,
            allow_index,
            allow_edit,
            data_dir,
        } => serve_command(&api::ServeOptions {
            socket,
            port,
            allow_index,
            allow_edit,
            data_dir,
        }),
        Command::Openapi => api::print_document(),
        // The four dispatchers before this one own every other command, so
        // no real command reaches here.
        other => {
            drop(other);
            emit::<()>(Err(ops::Failure::new(
                phantom_fractal_proto::ErrorKind::Usage,
                "this command has no dispatcher",
            )))
        }
    }
}

fn facts_limit_range() -> clap::builder::RangedU64ValueParser<u64> {
    clap::value_parser!(u64).range(ops::facts::FACTS_LIMIT_MIN..)
}

#[allow(clippy::too_many_arguments)]
fn dispatch_facts_command(
    kind: String,
    lang: Option<String>,
    path: Option<String>,
    visibility: Vec<String>,
    repo: PathBuf,
    limit: Option<u64>,
    max_tokens: Option<u64>,
) -> Result<Reply<ops::facts::FactsResult>, Failure> {
    dispatch_facts(FactsRequest {
        kind: parse_facts_kind(&kind)?,
        lang,
        path_prefix: path,
        visibility,
        repo,
        limit,
        max_tokens,
    })
}
fn cycles_limit_range() -> clap::builder::RangedU64ValueParser<u64> {
    clap::value_parser!(u64).range(1..)
}

/// The parsed `cycles` flags, kept as one value so the dispatcher takes no
/// loose booleans.
struct CyclesCommand {
    kind: String,
    min_confidence: Option<f64>,
    exclude_tests: bool,
    limit: Option<u64>,
    max_tokens: Option<u64>,
    repo: PathBuf,
}

fn dispatch_cycles_command(
    command: CyclesCommand,
) -> Result<Reply<ops::cycles::CyclesResult>, Failure> {
    dispatch_cycles(&CyclesRequest {
        kind: ops::cycles::CyclesKind::parse_kind(&command.kind)?,
        min_confidence: command.min_confidence,
        exclude_tests: command.exclude_tests,
        limit: command.limit,
        max_tokens: command.max_tokens,
        repo: command.repo,
    })
}

/// A `--repo` that is an index's key and not a path names that index's tree.
fn resolve_repo_key(command: &mut Command) {
    if let Some(repo) = command.repo_mut()
        && let Some(root) = ops::registry::root_of_key(repo)
    {
        *repo = root;
    }
}

/// The parsed `show` flags, kept as one value so the dispatcher takes no
/// loose booleans.
struct ShowCommand {
    symbol: Option<String>,
    id: Option<String>,
    repo: PathBuf,
    source: bool,
    max_tokens: Option<u64>,
}

/// `show`: clap admits exactly one of SYMBOL and `--id`.
fn show_command(command: ShowCommand) -> ExitCode {
    let target = match command.id {
        Some(key) => Target::Id(key),
        None => Target::Name(command.symbol.unwrap_or_default()),
    };
    emit(ops::show(&ShowRequest {
        target,
        repo: command.repo,
        source: command.source,
        max_tokens: command.max_tokens,
    }))
}

/// `repos`: no action lists, `list` lists, `remove` removes one key.
fn repos_command(action: Option<ReposAction>) -> ExitCode {
    match action {
        None | Some(ReposAction::List) => emit(ops::registry::list()),
        Some(ReposAction::Remove { key, force }) => emit(if force {
            ops::registry::remove_with(&key, ops::registry::Removal::Force)
        } else {
            ops::registry::remove(&key)
        }),
    }
}

fn order_limit_range() -> clap::builder::RangedU64ValueParser<u64> {
    clap::value_parser!(u64).range(ops::order::ORDER_LIMIT_MIN..)
}

fn limit_range() -> clap::builder::RangedU64ValueParser<u64> {
    clap::value_parser!(u64).range(ops::limit::LIMIT_MIN..)
}

/// `--max-tokens`: an integer from 1 to 100000.
fn max_tokens_range() -> clap::builder::RangedU64ValueParser<u64> {
    clap::value_parser!(u64).range(ops::budget::MAX_TOKENS_MIN..=ops::budget::MAX_TOKENS_MAX)
}

/// `--min-lift`: a finite number from 0 to 1000.
fn min_lift(text: &str) -> Result<f64, String> {
    let value: f64 = text
        .parse()
        .map_err(|_| format!("{text} is not a number"))?;
    if ops::cochange::min_lift_in_range(value) {
        Ok(value)
    } else {
        Err(ops::cochange::min_lift_usage())
    }
}

/// `--min-confidence`: a number above 0 and at most 1. NaN is refused.
fn min_confidence(text: &str) -> Result<f64, String> {
    let value: f64 = text
        .parse()
        .map_err(|_| format!("{text} is not a number"))?;
    let options = ImpactOptions {
        min_confidence: value,
        ..ImpactOptions::default()
    };
    if options.in_range() {
        Ok(value)
    } else {
        Err(format!("{text} is not above 0 and at most 1"))
    }
}

/// `order --diff` with a fail-closed exit when lists are withheld.
fn emit_order(outcome: ops::order::OrderEmitted) -> ExitCode {
    let exit = outcome.exit;
    let (json, code) = ops::envelope(outcome.reply);
    let Ok(json) = json else {
        return ExitCode::from(EXIT_ERROR);
    };
    if writeln!(std::io::stdout().lock(), "{json}").is_err() {
        return ExitCode::from(EXIT_ERROR);
    }
    if exit != 0 {
        return ExitCode::from(exit);
    }
    ExitCode::from(u8::try_from(code).unwrap_or(EXIT_ERROR))
}

/// Prints the envelope for `result` and exits with its kind's code.
fn emit<T: Serialize>(result: Result<Reply<T>, Failure>) -> ExitCode {
    let (json, code) = ops::envelope(result);
    let Ok(json) = json else {
        return ExitCode::from(EXIT_ERROR);
    };
    if writeln!(std::io::stdout().lock(), "{json}").is_err() {
        return ExitCode::from(EXIT_ERROR);
    }
    ExitCode::from(u8::try_from(code).unwrap_or(EXIT_ERROR))
}

/// Help and version exit 0. A bare run prints help and exits 1 (usage),
/// not clap's 2. Other usage errors exit 1 as well.
fn clap_exit(err: &clap::Error) -> ExitCode {
    let code = if err.use_stderr() {
        ExitCode::from(EXIT_ERROR)
    } else {
        ExitCode::SUCCESS
    };
    // If printing fails there is no stream left to report it on.
    let _ = err.print();
    code
}
