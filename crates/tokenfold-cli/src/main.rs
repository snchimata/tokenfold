mod agent_config;
mod args;
mod codex_doctor;
mod config;
mod diff;
mod doctor_route;
mod doctor_store;
mod documents;
mod format;
mod hook;
mod image_policy;
mod images;
mod inspect_receipt;
mod launch;
mod mcp;
mod output_savings_cmd;
mod proxy_discovery;
mod render;
mod retrieval_maintenance;
mod rtk;
mod select_cmd;
mod service;
mod simulate_cmd;
mod stats_cmd;
mod telemetry;
mod tools;
mod update;
#[cfg(feature = "docs")]
mod xlsx;

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use clap::{CommandFactory, Parser, Subcommand, error::ErrorKind};
use tokenfold_core::report::{
    CommandReport, PipelineReport, PipelineStageReport, RetrievalReport, TransformStatus,
};
use tokenfold_core::retrieval_store::{
    RetrievalMarker, RetrievalQuery, RetrievalStore, RetrievalStrategy,
};
use tokenfold_core::token_estimator::{ByteHeuristicEstimator, TiktokenEstimator, TokenEstimator};
use tokenfold_core::{
    CompressionInput, CompressionPolicy, Fidelity, InputFormat, Representation, TokenFoldError,
};

use args::{DecodeFormatArg, EncodingArg, Input, PresetArg, ReceiptFormatArg, TaskScopeArg};
use config::CliOverrides;
use format::FormatArg;

fn json_pretty(value: &impl serde::Serialize) -> Result<String, TokenFoldError> {
    serde_json::to_string_pretty(value)
        .map_err(|e| TokenFoldError::InternalError(format!("failed to serialize JSON output: {e}")))
}

fn json_compact(value: &impl serde::Serialize) -> Result<String, TokenFoldError> {
    serde_json::to_string(value)
        .map_err(|e| TokenFoldError::InternalError(format!("failed to serialize JSON output: {e}")))
}

#[derive(Parser)]
#[command(
    name = "tokenfold",
    version,
    about = "Token-aware compression for LLM payloads"
)]
struct Cli {
    #[arg(long, global = true, hide = true)]
    json: bool,
    #[arg(long = "no-color", global = true, hide = true)]
    no_color: bool,
    #[arg(long, global = true)]
    quiet: bool,
    #[arg(long, global = true, hide = true)]
    experimental: bool,
    #[arg(long = "task-scope", global = true, hide = true)]
    task_scope: Option<TaskScopeArg>,
    #[arg(long = "enable", global = true, value_delimiter = ',', hide = true)]
    enable: Vec<String>,
    /// Restrict optional compressors to these comma-separated IDs.
    #[arg(long, global = true, value_delimiter = ',')]
    compressors: Vec<String>,
    /// Disable these optional compressors, even if allowlisted.
    #[arg(long, global = true, value_delimiter = ',')]
    disable: Vec<String>,
    /// Keep JSON values directly readable (default), or explicitly fold JSON rows into columns.
    #[arg(long, global = true)]
    representation: Option<Representation>,
    #[arg(long, global = true, value_name = "PATH")]
    config: Option<PathBuf>,
    /// How long a newly stored original is retrievable, in seconds.
    #[arg(long, global = true)]
    retrieval_ttl_secs: Option<u64>,
    #[arg(long = "no-truncate", global = true, hide = true)]
    no_truncate: bool,
    #[command(subcommand)]
    cmd: Command,
}

#[derive(clap::Args, Default)]
struct FidelityArgs {
    /// Authorized compression fidelity (default: lossless).
    #[arg(long)]
    fidelity: Option<Fidelity>,
    /// Explicitly authorize dropping data without a restore marker.
    #[arg(long)]
    allow_unrecoverable: bool,
    /// Keep an entire JSON array inline if pruning would remove a row matching this regex.
    #[arg(long = "preserve-pattern")]
    preserve_patterns: Vec<String>,
}

#[derive(clap::Args)]
struct InstallOptions {
    #[arg(
        long = "1m",
        conflicts_with = "detect",
        help = "Request sonnet[1m] in project-local Claude settings (vscode-claude only)"
    )]
    one_million: bool,
    /// Set Claude tool search: true, auto, auto:N, or false (vscode-claude only).
    #[arg(long, conflicts_with = "detect")]
    tool_search: Option<String>,
    /// Update the user Codex home instead of the project.
    #[arg(long = "global")]
    global_config: bool,
    /// Register Tokenfold's local stdio MCP server.
    #[arg(long, conflicts_with = "output_hook")]
    mcp: bool,
    /// Also register an installed local companion server alongside Tokenfold MCP.
    #[arg(long, value_enum, conflicts_with = "output_hook")]
    companion_mcp: Option<agent_config::Companion>,
    /// Route Codex's built-in OpenAI provider through the local proxy on port 8787.
    #[arg(long)]
    route: bool,
    /// Ask a previously installed Linux service to start on Codex SessionStart.
    #[arg(long)]
    hook: bool,
}

#[derive(Subcommand)]
enum Command {
    /// Project one visible XLSX worksheet to CSV on stdout (requires --experimental).
    #[cfg(feature = "docs")]
    SheetCsv {
        #[arg(long)]
        sheet: String,
        workbook: PathBuf,
    },
    /// Report document counts and optional page-based estimates without forwarding input.
    InspectDocuments(documents::Args),
    /// Experimentally prepare user images from a provider JSON request on stdin.
    PrepareImages(images::Args),
    /// Preview, check or explicitly upgrade this CLI through its install channel.
    Update(update::Options),
    /// Experimental whole-group context selection with an optional approved local scorer.
    Select(select_cmd::SelectArgs),
    /// Print the detected content kind without rewriting the input.
    Detect {
        #[arg(default_value = "-")]
        input: Input,
    },
    /// Estimate lossless savings without emitting a payload or writing state.
    Simulate(simulate_cmd::SimulateArgs),
    /// Preview achievable savings, or read a stored proxy receipt by ID.
    Inspect {
        /// Opaque X-TokenFold-Receipt-Id from a proxy response.
        #[arg(long, value_name = "ID", conflicts_with_all = [
            "input", "format", "target_tokens", "preset", "require_target", "encoding",
            "prune", "keep_ratio", "preserve", "retrieval_store", "retrieval_namespace",
            "receipt_file", "receipt_format", "list_transforms", "fidelity", "allow_unrecoverable",
            "preserve_patterns", "experimental", "task_scope", "enable", "compressors",
            "disable", "representation", "retrieval_ttl_secs", "no_truncate",
        ])]
        request_id: Option<String>,
        /// Private receipt directory (defaults to the proxy's configured receipts_dir).
        #[arg(long, requires = "request_id", value_name = "PATH")]
        receipts_dir: Option<PathBuf>,
        #[command(flatten)]
        fidelity: FidelityArgs,
        #[arg(default_value = "-")]
        input: Input,
        #[arg(long)]
        format: Option<FormatArg>,
        #[arg(long)]
        target_tokens: Option<usize>,
        #[arg(long)]
        preset: Option<PresetArg>,
        #[arg(long)]
        require_target: bool,
        #[arg(long)]
        encoding: Option<EncodingArg>,
        #[arg(long)]
        prune: bool,
        #[arg(long)]
        keep_ratio: Option<f64>,
        #[arg(long)]
        preserve: Vec<String>,
        #[arg(long)]
        retrieval_store: Option<PathBuf>,
        #[arg(long = "retrieval-namespace")]
        retrieval_namespace: Option<String>,
        #[arg(long)]
        receipt_file: Option<PathBuf>,
        #[arg(long, default_value = "json")]
        receipt_format: ReceiptFormatArg,
        #[arg(long, hide = true)]
        list_transforms: bool,
    },
    /// Compress; payload -> stdout, receipt -> stderr.
    Compress {
        #[command(flatten)]
        fidelity: FidelityArgs,
        #[arg(default_value = "-")]
        input: Input,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        format: Option<FormatArg>,
        #[arg(long)]
        target_tokens: Option<usize>,
        #[arg(long)]
        preset: Option<PresetArg>,
        #[arg(long)]
        require_target: bool,
        #[arg(long)]
        encoding: Option<EncodingArg>,
        /// Enable recoverable JSON array-item pruning. Requires a target or keep ratio.
        #[arg(long)]
        prune: bool,
        /// Token-weighted lower retention boundary across eligible candidates (0.0 < R <= 1.0).
        #[arg(long = "keep-ratio")]
        keep_ratio: Option<f64>,
        /// Dot-separated path (e.g. `items` or `data.results`) whose array must never be
        /// pruned; repeatable. Requires a pruning fidelity. Pruning never looks inside an array it's
        /// already decided to consider, so a path naming something INSIDE another prunable
        /// array (e.g. `groups.users` when `groups` itself has 2+ items) protects the nearest
        /// enclosing array (`groups`) rather than matching nothing.
        #[arg(long = "preserve")]
        preserve: Vec<String>,
        #[arg(long)]
        retrieval_store: Option<PathBuf>,
        #[arg(long = "retrieval-namespace")]
        retrieval_namespace: Option<String>,
        #[arg(long)]
        receipt_file: Option<PathBuf>,
        #[arg(long, default_value = "json")]
        receipt_format: ReceiptFormatArg,
    },
    /// Reverse TOON, Tokenfold frames, and line-block references in provider requests.
    Decode {
        #[arg(default_value = "-")]
        input: Input,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long = "from", default_value = "auto")]
        from: DecodeFormatArg,
    },
    /// Compression-aware diff of two payloads.
    #[command(hide = true)]
    Diff { raw: Input, compressed: Input },
    /// Run a command and compress its captured output. `shell` is a visible alias.
    #[command(visible_alias = "shell", alias = "exec", hide = true)]
    Wrap {
        /// Persist the captured output to the reversible evidence store.
        #[arg(long = "store-originals")]
        store_originals: bool,
        /// Namespace stored originals are keyed under (see `tokenfold retrieve`).
        #[arg(long = "retrieve-namespace")]
        retrieve_namespace: Option<String>,
        /// Route command output through an external RTK before tokenfold's generic
        /// pipeline. Falls open to the tokenfold-only path if RTK is missing/incompatible.
        #[arg(long = "rtk")]
        rtk: bool,
        /// Opt into CCR â€” hand RTK a permission-restricted per-run tee dir, ingest the
        /// pre-RTK raw capture through redaction/persistence, then delete it. Requires `--rtk`.
        #[arg(long = "rtk-capture-raw", requires = "rtk")]
        rtk_capture_raw: bool,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        argv: Vec<String>,
    },
    /// Compress each fixture and report before/after tokens.
    #[command(hide = true)]
    Benchmark {
        fixtures: Vec<PathBuf>,
        #[arg(long)]
        format: Option<FormatArg>,
    },
    /// Install a durable agent/host integration.
    #[command(hide = true)]
    Init {
        #[command(flatten)]
        options: InstallOptions,
        /// List hosts with a project config or CLI on PATH, without running them.
        #[arg(long, conflicts_with_all = ["global_config", "output_hook", "hook", "route", "companion_mcp", "mcp"])]
        detect: bool,
        #[arg(long, required_unless_present_any = ["companion_mcp", "detect"])]
        agent: Option<String>,
        #[arg(long)]
        dry_run: bool,
        /// Install the project-local Claude Code Bash output hook instead of MCP.
        #[arg(long)]
        output_hook: bool,
    },
    /// Remove a durable agent/host integration.
    #[command(hide = true)]
    Uninit {
        /// Remove the user-level Codex integration.
        #[arg(long = "global", conflicts_with = "all")]
        global_config: bool,
        #[arg(long, required_unless_present = "all", conflicts_with = "all")]
        agent: Option<String>,
        /// Remove supported integrations owned by Tokenfold in this project.
        #[arg(long)]
        all: bool,
        /// Remove the owned Claude Code Bash output hook instead of MCP.
        #[arg(long, conflicts_with = "all")]
        output_hook: bool,
    },
    /// List dashboard URLs for verified local proxies without opening a browser.
    Dashboard,
    /// Verify estimator availability, config validity, and host integration status.
    Doctor {
        /// Inspect Claude Code or Codex routing without changing the agent configuration.
        #[arg(long)]
        agent: Option<String>,
        /// Check both supported launch targets.
        #[arg(long, conflicts_with = "agent")]
        all: bool,
    },
    /// Model Context Protocol server surface.
    Mcp {
        #[command(subcommand)]
        action: McpAction,
    },
    /// Process native agent hook events.
    Hook {
        #[command(subcommand)]
        action: HookAction,
    },
    /// Restore an original payload stored by `--store-originals` or recoverable lossy pruning.
    #[command(subcommand_negates_reqs = true, args_conflicts_with_subcommands = true)]
    Retrieve {
        /// A raw SHA-256 hash, legacy `[tokenfold:retrieve ...]` marker, serialized JSON
        /// `$tf_ref` marker, a `CompressionReport` path, `-` for a reversible text frame on
        /// stdin, or `gc` to collect the local store.
        #[arg(required = true)]
        reference: Option<String>,
        /// Namespace to look the hash up under; defaults to the resolved `[retrieval]`
        /// namespace, or the marker's embedded namespace when present.
        #[arg(long = "retrieval-namespace")]
        retrieval_namespace: Option<String>,
        #[arg(long = "retrieval-store")]
        retrieval_store: Option<PathBuf>,
        /// Require a case-insensitive whole-word match without truncating the original.
        #[arg(long)]
        query: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[command(subcommand)]
        maintenance: Option<retrieval_maintenance::Operation>,
    },
    /// Inspect effective host settings without starting a service.
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Inspect which compression features the resolved policy permits.
    Features {
        #[command(subcommand)]
        action: FeaturesAction,
    },
    /// Show local analytics settings or write an explicitly requested coarse report.
    Telemetry {
        #[command(subcommand)]
        action: telemetry::Action,
    },
    /// Inspect optional external code tools.
    Tools {
        #[command(subcommand)]
        action: tools::Action,
    },
    #[cfg(windows)]
    #[command(hide = true)]
    ServiceSupervisor { generation: String },
    /// Manage a native user service or a local Docker or Podman proxy.
    Service {
        /// Use a local container manager instead of the native user service.
        #[arg(long, global = true, value_enum)]
        runtime: Option<service::Runtime>,
        #[command(subcommand)]
        action: service::Action,
    },
    /// Aggregate ad-hoc `CompressionReport` JSON files and/or the local ledger.
    #[command(hide = true)]
    Stats {
        /// Glob(s) matching `CompressionReport` JSON files (e.g. `reports/*.json`). A bare
        /// existing file path also works. Aggregation always additionally includes the local
        /// ledger when `[analytics].enabled` is true.
        report_globs: Vec<String>,
        /// Print one local proxy savings line from the retained ledger.
        #[arg(long, conflicts_with_all = ["csv", "report_globs", "scope", "window"])]
        statusline: bool,
        #[arg(long)]
        csv: bool,
        #[arg(long)]
        scope: Option<String>,
        #[arg(long)]
        window: Option<String>,
        /// Overrides the resolved `[analytics].ledger_db` path for this run only.
        #[arg(long)]
        ledger: Option<PathBuf>,
    },
    /// Show p50 and p95 latency from measured local ledger samples.
    Perf {
        /// Recency window, e.g. "30d", "24h" or "90m".
        #[arg(long, default_value = "30d")]
        since: String,
    },
    /// Realized token savings from the local ledger or an offline snapshot rollup.
    #[command(group(clap::ArgGroup::new("breakdown")
        .args(["by_model", "by_client", "by_provider", "by_project", "by_tag", "by_agent", "by_session"])
        .conflicts_with_all(["scope", "series", "merge", "csv", "html", "markdown", "reset"])))]
    Gain {
        /// Limit the report to today, starting at midnight UTC.
        #[arg(long, conflicts_with_all = ["days", "since", "reset", "merge"])]
        today: bool,
        /// Show aggregate savings by recorded model label only.
        #[arg(long)]
        by_model: bool,
        /// Show aggregate savings by client or ledger surface only.
        #[arg(long)]
        by_client: bool,
        /// Show aggregate savings by provider label only.
        #[arg(long)]
        by_provider: bool,
        /// Show aggregate savings by opaque project ID only.
        #[arg(long)]
        by_project: bool,
        /// Show aggregate savings by tag only.
        #[arg(long)]
        by_tag: bool,
        /// Show aggregate savings by opaque agent ID only.
        #[arg(long)]
        by_agent: bool,
        /// Show aggregate savings by opaque session ID only.
        #[arg(long)]
        by_session: bool,
        #[arg(long)]
        scope: Option<String>,
        /// A duration shorthand like "30d", "24h", "90m"; defaults to "30d".
        #[arg(long)]
        since: Option<String>,
        /// Use a rolling window of N days instead of --since.
        #[arg(long, value_name = "N", conflicts_with_all = ["since", "reset"])]
        days: Option<std::num::NonZeroU64>,
        /// Print one CSV row per UTC date with local activity.
        #[arg(long, value_parser = ["daily"], requires = "csv", conflicts_with_all = ["scope", "merge", "reset", "html", "markdown"])]
        series: Option<String>,
        #[arg(long)]
        csv: bool,
        /// Print a standalone HTML savings report.
        #[arg(long, conflicts_with_all = ["markdown", "csv", "reset"])]
        html: bool,
        /// Print a Markdown savings report.
        #[arg(long, conflicts_with_all = ["csv", "reset"])]
        markdown: bool,
        /// Roll up two or more JSON gain snapshots without reading the local ledger.
        #[arg(long, value_name = "FILE", num_args = 2..)]
        merge: Vec<PathBuf>,
        /// Clear the local savings ledger. Requires --yes.
        #[arg(long, requires = "yes", conflicts_with_all = ["scope", "since", "csv", "merge"])]
        reset: bool,
        /// Confirm the irreversible local ledger reset.
        #[arg(long, requires = "reset")]
        yes: bool,
    },
    /// Host-session command-wrapping coverage from the local ledger.
    #[command(hide = true)]
    Session {
        #[arg(long)]
        recent: Option<usize>,
    },
    /// Declarative command-output filter registry.
    #[command(hide = true)]
    Filters {
        #[command(subcommand)]
        action: FiltersAction,
    },
    /// Compare output text or report measured conversation holdout savings from a log.
    OutputSavings {
        #[arg(required_unless_present = "from_log")]
        baseline: Option<Input>,
        shaped: Option<Input>,
        #[arg(long)]
        ratio: Option<f64>,
        /// Read externally recorded output-holdout JSONL (use '-' for stdin).
        #[arg(long, conflicts_with_all = ["baseline", "shaped", "ratio"])]
        from_log: Option<Input>,
    },
    /// Phase 6: mine the local ledger for policy-change proposals. Never silently changes
    /// tokenfold.toml -- prints proposals only, unless --apply is passed.
    #[command(visible_alias = "discover", hide = true)]
    Learn {
        /// Write the first proposed change into tokenfold.toml instead of only printing it.
        #[arg(long)]
        apply: bool,
    },
    /// Launch a coding agent through a local proxy, or preview its route.
    Launch(launch::LaunchArgs),
    #[command(external_subcommand)]
    External(Vec<OsString>),
}

#[derive(Subcommand)]
enum ConfigAction {
    /// Show effective local and proxy settings and their sources, without sensitive values.
    Show(config::show::ShowArgs),
}

#[derive(Subcommand)]
enum FeaturesAction {
    /// Show the feature registry, reasons and portable policy digest.
    Status {
        #[command(flatten)]
        fidelity: FidelityArgs,
        #[arg(long)]
        preset: Option<PresetArg>,
        #[arg(long)]
        target_tokens: Option<usize>,
        #[arg(long)]
        require_target: bool,
        #[arg(long)]
        prune: bool,
        #[arg(long)]
        keep_ratio: Option<f64>,
        #[arg(long)]
        preserve: Vec<String>,
        #[arg(long)]
        encoding: Option<EncodingArg>,
        #[arg(long)]
        retrieval_namespace: Option<String>,
    },
}

#[derive(Subcommand)]
enum McpAction {
    /// Start the MCP stdio server: newline-delimited JSON-RPC 2.0, blocking until stdin closes.
    Serve,
}

#[derive(Subcommand)]
enum HookAction {
    /// Fold eligible Bash output from one Claude Code PostToolUse event on stdin.
    ClaudePosttool,
}

#[derive(Subcommand)]
enum FiltersAction {
    /// List built-in, project, and user filters with their trust status.
    List,
    /// Validate schema, regex safety, and inline fixtures for every discovered filter pack.
    Verify {
        /// CI contract: any failure becomes a non-zero exit (without it, failures still exit 0).
        #[arg(long = "require-all")]
        require_all: bool,
    },
    /// Record a filter pack's canonical path + SHA-256 + schema_version into the trust store.
    Trust { path: PathBuf },
}

struct GlobalFlags {
    json: bool,
    no_color: bool,
    quiet: bool,
    experimental: bool,
    task_scope: Option<TaskScopeArg>,
    enable: Vec<String>,
    compressors: Vec<String>,
    disable: Vec<String>,
    representation: Representation,
    representation_explicit: bool,
    config: Option<PathBuf>,
    retrieval_ttl_secs: Option<u64>,
    no_truncate: bool,
}

impl GlobalFlags {
    fn from_cli(cli: &Cli) -> Self {
        GlobalFlags {
            json: cli.json,
            no_color: cli.no_color,
            quiet: cli.quiet,
            experimental: cli.experimental,
            task_scope: cli.task_scope,
            enable: cli.enable.clone(),
            compressors: cli.compressors.clone(),
            disable: cli.disable.clone(),
            representation: cli.representation.unwrap_or_default(),
            representation_explicit: cli.representation.is_some(),
            config: cli.config.clone(),
            retrieval_ttl_secs: cli.retrieval_ttl_secs,
            no_truncate: cli.no_truncate,
        }
    }
}

fn main() {
    let cli = Cli::parse();
    if let Err(err) =
        tokenfold_core::config::CompressorControls::validate_flags(&cli.compressors, &cli.disable)
            .and_then(|()| {
                tokenfold_core::config::CompressorControls::validate_flags(&cli.enable, &[])
            })
    {
        if matches!(
            &cli.cmd,
            Command::Config {
                action: ConfigAction::Show(_)
            }
        ) {
            eprintln!("error: invalid compressor flag for config show");
        } else {
            eprintln!("error: {err}");
        }
        std::process::exit(err.exit_code());
    }
    let global = GlobalFlags::from_cli(&cli);
    let result = match cli.cmd {
        Command::InspectDocuments(args) => documents::run(args),
        #[cfg(feature = "docs")]
        Command::SheetCsv { sheet, workbook } => sheet_csv(global.experimental, &workbook, &sheet),
        Command::PrepareImages(args) => images::run(args, &global),
        Command::Update(options) => update::run(options, global.json),
        Command::Simulate(args) => simulate_cmd::run(args, &global),
        Command::Detect { input } => read_input(&input, "detect").map(|bytes| {
            println!("{}", tokenfold_core::router::detect(&bytes));
            0
        }),
        Command::Inspect {
            request_id: Some(id),
            receipts_dir,
            ..
        } => inspect_receipt::run(&id, receipts_dir, global.config.as_deref()),
        Command::Inspect {
            fidelity,
            input,
            format,
            target_tokens,
            preset,
            require_target,
            encoding,
            prune,
            keep_ratio,
            preserve,
            retrieval_store,
            retrieval_namespace,
            receipt_file,
            receipt_format,
            list_transforms,
            ..
        } => cmd_inspect(
            &global,
            fidelity,
            input,
            format,
            target_tokens,
            preset,
            require_target,
            encoding,
            prune,
            keep_ratio,
            &preserve,
            retrieval_store,
            retrieval_namespace,
            receipt_file,
            receipt_format,
            list_transforms,
        ),
        Command::Compress {
            fidelity,
            input,
            output,
            format,
            target_tokens,
            preset,
            require_target,
            encoding,
            prune,
            keep_ratio,
            preserve,
            retrieval_store,
            retrieval_namespace,
            receipt_file,
            receipt_format,
        } => cmd_compress(
            &global,
            fidelity,
            input,
            output,
            format,
            target_tokens,
            preset,
            require_target,
            encoding,
            prune,
            keep_ratio,
            preserve,
            retrieval_store,
            retrieval_namespace,
            receipt_file,
            receipt_format,
        ),
        Command::Select(args) => {
            select_cmd::run(args, global.experimental, &*default_estimator()).map(|()| 0)
        }
        Command::Decode {
            input,
            output,
            from,
        } => cmd_decode(input, output, from),
        Command::Diff { raw, compressed } => cmd_diff(&global, raw, compressed),
        Command::Wrap {
            store_originals,
            retrieve_namespace,
            rtk,
            rtk_capture_raw,
            argv,
        } => cmd_wrap(
            &global,
            argv,
            store_originals,
            retrieve_namespace,
            rtk,
            rtk_capture_raw,
        ),
        Command::Benchmark { fixtures, format } => cmd_benchmark(&global, fixtures, format),
        Command::Init {
            detect: true,
            agent,
            ..
        } => detect_agents(&global, agent.as_deref()),
        Command::Init {
            detect: false,
            options,
            agent,
            dry_run,
            output_hook,
        } => cmd_init(
            &global,
            agent.unwrap_or_else(|| "claude-code".into()),
            dry_run,
            output_hook,
            options,
        ),
        Command::Uninit {
            global_config,
            agent,
            all,
            output_hook,
        } => cmd_uninit(
            &global,
            agent.unwrap_or_else(|| "claude-code".into()),
            all,
            output_hook,
            global_config,
        ),
        Command::Dashboard => cmd_dashboard(&global),
        Command::Doctor { agent, all } => cmd_doctor(&global, agent, all),
        Command::Tools {
            action: tools::Action::Doctor,
        } => {
            tools::doctor(global.json);
            Ok(0)
        }
        Command::Retrieve {
            reference,
            retrieval_namespace,
            retrieval_store,
            query,
            output,
            maintenance,
        } => match maintenance {
            Some(operation) => retrieval_maintenance::run(&global, operation),
            None => cmd_retrieve(
                &global,
                reference.expect("retrieve requires an original or a maintenance command"),
                retrieval_namespace,
                retrieval_store,
                query,
                output,
            ),
        },
        Command::Config {
            action: ConfigAction::Show(args),
        } => config::show::run(&global, args),
        Command::Features { action } => cmd_features(&global, action),
        Command::Telemetry { action } => telemetry::run(&global, action),
        #[cfg(windows)]
        Command::ServiceSupervisor { generation } => service::windows::supervise(&generation),
        Command::Service { action, runtime } => service::run(
            action,
            runtime,
            global.config.as_deref(),
            global.json,
            global.quiet,
        ),
        Command::Mcp {
            action: McpAction::Serve,
        } => mcp::serve(
            global.config.as_deref(),
            &overrides_for(&global, None, None, None, false, None),
            global.representation,
        ),
        Command::Hook {
            action: HookAction::ClaudePosttool,
        } => Ok(hook::claude_posttool()),
        Command::Stats {
            report_globs,
            statusline,
            csv,
            scope,
            window,
            ledger,
        } => cmd_stats(
            &global,
            report_globs,
            csv,
            scope,
            window,
            ledger,
            statusline,
        ),
        Command::Perf { since } => cmd_perf(&global, &since),
        Command::Gain {
            today,
            by_model,
            by_client,
            by_provider,
            by_project,
            by_tag,
            by_agent,
            by_session,
            days,
            series,
            scope,
            since,
            csv,
            html,
            markdown,
            merge,
            reset,
            yes: _,
        } => {
            use tokenfold_core::stats::Breakdown;
            let since = since.or_else(|| days.map(|n| format!("{n}d")));
            let window = (!today).then_some(since.as_deref().unwrap_or("30d"));
            let dimension = [
                (by_model, Breakdown::Model),
                (by_client, Breakdown::Client),
                (by_provider, Breakdown::Provider),
                (by_project, Breakdown::Project),
                (by_tag, Breakdown::Tag),
                (by_agent, Breakdown::Agent),
                (by_session, Breakdown::Session),
            ]
            .into_iter()
            .find_map(|(enabled, dimension)| enabled.then_some(dimension));
            if reset {
                cmd_gain_reset(&global)
            } else if series.is_some() {
                cmd_daily_gain(&global, window)
            } else if let Some(dimension) = dimension {
                cmd_gain_groups(&global, window, dimension)
            } else {
                cmd_gain(&global, scope, window, csv, html, markdown, &merge)
            }
        }
        Command::Session { recent } => cmd_session(&global, recent),
        Command::Filters { action } => cmd_filters(&global, action),
        Command::OutputSavings {
            baseline,
            shaped,
            ratio,
            from_log,
        } => match (from_log, baseline) {
            (Some(input), _) => output_savings_cmd::from_log(input),
            (None, Some(input)) => cmd_output_savings(&global, input, shaped, ratio),
            (None, None) => Err(TokenFoldError::InvalidInput(
                "output-savings needs a baseline file or --from-log".into(),
            )),
        },
        Command::Learn { apply } => cmd_learn(&global, apply),
        Command::Launch(args) => launch::run(args, global.config.as_deref()),
        #[cfg(not(feature = "docs"))]
        Command::External(argv) if argv.first().is_some_and(|s| s == "sheet-csv") => {
            Err(TokenFoldError::ConfigError(
                "document commands require a build with the docs feature".into(),
            ))
        }
        Command::External(argv) => Ok(run_extension(&argv)),
    };
    match result {
        Ok(code) => std::process::exit(code),
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(err.exit_code());
        }
    }
}

fn read_provider_stdin() -> Result<Vec<u8>, TokenFoldError> {
    use std::io::Read;
    const LIMIT: usize = 16 * 1024 * 1024;
    let mut raw = Vec::new();
    std::io::stdin()
        .lock()
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut raw)?;
    if raw.len() > LIMIT
        || raw
            .iter()
            .filter(|&&b| matches!(b, b'[' | b'{' | b','))
            .count()
            > 65536
    {
        return Err(TokenFoldError::InvalidInput(
            "provider request exceeds size or complexity limits".into(),
        ));
    }
    Ok(raw)
}

#[cfg(feature = "docs")]
fn sheet_csv(experimental: bool, path: &Path, sheet: &str) -> Result<i32, TokenFoldError> {
    use std::io::{Read, Write};

    if !experimental {
        return Err(TokenFoldError::ConfigError(
            "sheet-csv requires --experimental".into(),
        ));
    }
    const MAX_BYTES: u64 = 16 * 1024 * 1024;
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.len() > MAX_BYTES || sheet.is_empty() {
        return Err(TokenFoldError::InvalidInput(
            "expected a named sheet in a regular XLSX file up to 16 MiB".into(),
        ));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(TokenFoldError::InvalidInput(
            "workbook exceeds 16 MiB".into(),
        ));
    }
    let csv = xlsx::to_csv(&bytes, sheet)
        .map_err(|reason| TokenFoldError::InvalidInput(reason.into()))?;
    if tokenfold_core::transforms::redaction::contains_secret(csv.as_bytes()) {
        return Err(TokenFoldError::SafetyViolation(
            "refusing to export sensitive worksheet values".into(),
        ));
    }
    std::io::stdout().lock().write_all(csv.as_bytes())?;
    Ok(0)
}

fn run_extension(argv: &[OsString]) -> i32 {
    let (name, args) = argv
        .split_first()
        .expect("Clap supplies the subcommand name");
    let Some(name) = name.to_str().filter(|name| {
        name.as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    }) else {
        Cli::command()
            .error(
                ErrorKind::InvalidSubcommand,
                "invalid extension command name",
            )
            .exit();
    };
    let Some(path) = find_extension(name) else {
        Cli::command()
            .error(
                ErrorKind::InvalidSubcommand,
                format!("unrecognized subcommand '{name}'"),
            )
            .exit();
    };
    let mut child = std::process::Command::new(path);
    child.args(args);
    // Replacing this process on Unix also preserves termination by signal.
    #[cfg(unix)]
    let error = {
        use std::os::unix::process::CommandExt;
        child.exec()
    };
    #[cfg(not(unix))]
    let error = match child.status() {
        Ok(status) => return status.code().unwrap_or(1),
        Err(error) => error,
    };
    eprintln!("error: could not start extension '{name}': {error}");
    126
}

fn find_extension(name: &str) -> Option<PathBuf> {
    // An explicit .exe on Windows avoids Command's implicit batch-file shell quoting.
    let filename = format!("tokenfold-{name}{}", std::env::consts::EXE_SUFFIX);
    find_on_path(&filename)
}

fn find_on_path(filename: &str) -> Option<PathBuf> {
    let search = std::env::var_os("PATH")?;
    std::env::split_paths(&search)
        .filter(|dir| !dir.as_os_str().is_empty())
        .find_map(|dir| {
            let dir = if dir.is_absolute() {
                dir
            } else {
                std::env::current_dir().ok()?.join(dir)
            };
            let candidate = dir.join(filename);
            if !candidate.is_absolute() {
                return None;
            }
            let meta = candidate.metadata().ok()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if meta.permissions().mode() & 0o111 == 0 {
                    return None;
                }
            }
            meta.is_file().then_some(candidate)
        })
}

fn overrides_for(
    global: &GlobalFlags,
    preset: Option<PresetArg>,
    target_tokens: Option<usize>,
    format: Option<FormatArg>,
    store_originals: bool,
    retrieve_namespace: Option<String>,
) -> CliOverrides {
    CliOverrides {
        preset,
        target_tokens,
        format,
        compressors: global.compressors.clone(),
        disable: global.disable.clone(),
        json: global.json,
        no_color: global.no_color,
        quiet: global.quiet,
        experimental: global.experimental,
        task_scope: global.task_scope,
        enable: global.enable.clone(),
        store_originals,
        retrieve_namespace,
        retrieval_ttl_seconds: global.retrieval_ttl_secs,
    }
}

fn validate_enable_requires_experimental(
    effective: &config::Effective,
) -> Result<(), TokenFoldError> {
    for id in &effective.enable {
        if let Some(entry) = tokenfold_core::modes::ALL_ENTRIES
            .iter()
            .find(|e| e.transform_id.as_str() == id)
            && entry.experimental
            && !effective.experimental
        {
            return Err(TokenFoldError::InvalidInput(format!(
                "{id} is experimental; also pass --experimental"
            )));
        }
    }
    Ok(())
}

/// `lossy`/`lossy_ratio`/`lossy_preserve` are CLI-only for now (unlike every other field here,
/// which flows through `config::resolve`'s flag/env/`tokenfold.toml` precedence chain) â€”
/// deliberately a smaller surface for a brand-new, still-Phase-1 feature; `dry_run` is the
/// existing precedent for a `Compress`-only flag that skips the config layer entirely. Extend
/// `config.rs` with a `[lossy]` section if/when this graduates the same way `[retrieval]` did.
#[allow(clippy::too_many_arguments)]
fn build_policy(
    effective: &config::Effective,
    prune: bool,
    keep_ratio: Option<f64>,
    preserve: &[String],
    preview: bool,
    encoding: Option<EncodingArg>,
    retrieval_store: Option<PathBuf>,
    representation: Representation,
    args: FidelityArgs,
    require_target: bool,
) -> Result<CompressionPolicy, TokenFoldError> {
    let mut builder = CompressionPolicy::builder()
        .representation(representation)
        .require_target(require_target)
        .preview(preview)
        .preset(effective.preset)
        .task_scope(effective.task_scope)
        .preserve_latest_user_message(effective.preserve_latest_user_message)
        .thresholds(effective.thresholds)
        .reserve_output_tokens(effective.reserve_output_tokens)
        .role_policy(effective.role_policy)
        .excluded_tools(effective.tool_policy.excluded_tools.clone())
        .protection_rules(effective.tool_policy.protection_rules.clone())
        .protect_reads(effective.tool_policy.protect_reads.unwrap_or(true))
        .read_lifecycle(effective.tool_policy.read_lifecycle.unwrap_or(false))
        .protect_recent_turns(effective.tool_policy.protect_recent_turns)
        .tool_pruning(effective.tool_policy.pruning.clone())
        .experimental(effective.experimental)
        .store_originals(effective.retrieval_store_originals)
        .retrieval_namespace(effective.retrieval_namespace.clone())
        .retrieval_ttl_seconds(effective.retrieval_ttl_seconds)
        .retrieval_max_store_bytes(effective.retrieval_max_store_bytes)
        .retrieval_backend(effective.retrieval_backend.clone())
        .retrieval_store_path(effective.retrieval_store_path.clone());
    if let Some(encoding) = encoding {
        builder = builder.encoding(encoding.to_core());
    }
    if retrieval_store.is_some() {
        builder = builder.retrieval_store_path(retrieval_store.clone());
    }
    if let Some(t) = effective.target_tokens {
        builder = builder.target_tokens(t);
    }
    if let Some(deadline_ms) = effective.deadline_ms {
        builder = builder.deadline_ms(deadline_ms);
    }
    for id in &effective.disabled {
        builder = builder.disable(id.clone());
    }
    for id in &effective.enable {
        builder = builder.enable(id.clone());
    }
    let fidelity = args.fidelity.unwrap_or(if prune {
        Fidelity::Reversible
    } else {
        Fidelity::Lossless
    });
    if prune && fidelity != Fidelity::Reversible {
        return Err(TokenFoldError::ConfigError(
            "--prune is an alias for reversible fidelity".into(),
        ));
    }
    if fidelity == Fidelity::Lossless && (keep_ratio.is_some() || !preserve.is_empty()) {
        return Err(TokenFoldError::ConfigError(
            "keep-ratio and preserve require a pruning fidelity".into(),
        ));
    }
    let keep_ratio = if fidelity == Fidelity::Lossless {
        None
    } else {
        keep_ratio.or(effective.default_keep_ratio).or_else(|| {
            (effective.target_tokens.is_none() && !effective.tool_policy.pruning.is_empty())
                .then_some(1.0)
        })
    };
    validate_compression_request(effective.target_tokens, require_target, prune, keep_ratio)?;
    let prune = prune
        || (fidelity != Fidelity::Lossless
            && (keep_ratio.is_some() || effective.target_tokens.is_some() || !preserve.is_empty()));
    builder = builder
        .fidelity(fidelity)
        .allow_unrecoverable(args.allow_unrecoverable)
        .preserve_patterns(&args.preserve_patterns)?;
    if prune {
        if fidelity == Fidelity::Reversible
            && !effective.retrieval_authorized_namespaces.is_empty()
            && !effective
                .retrieval_authorized_namespaces
                .contains(&effective.retrieval_namespace)
        {
            return Err(TokenFoldError::ConfigError(
                "pruning namespace is unauthorized".into(),
            ));
        }
        builder = builder.pruning(tokenfold_core::PruningPolicy {
            keep_ratio,
            preserve_paths: preserve.to_vec(),
            retrieval_store: retrieval_store.clone(),
            retrieval_namespace: None,
        });
    }
    builder.build()
}

fn write_payload(output: Option<&std::path::Path>, bytes: &[u8]) -> Result<(), TokenFoldError> {
    if let Some(path) = output {
        std::fs::write(path, bytes)?;
    } else {
        use std::io::Write;
        std::io::stdout().write_all(bytes)?;
    }
    Ok(())
}

fn print_human_report(
    report: &tokenfold_core::report::CompressionReport,
    target_tokens: Option<usize>,
    is_inspect: bool,
    no_color: bool,
    no_truncate: bool,
) {
    let colors = render::stderr_colors(no_color);
    eprintln!(
        "{}",
        render::render_verdict(report, target_tokens, is_inspect, &colors)
    );
    eprintln!();
    eprint!(
        "{}",
        render::render_transform_table(report, &colors, no_truncate)
    );
    eprintln!("{}", render::render_totals(report));
    let warnings = render::render_warnings(report, &colors);
    if !warnings.is_empty() {
        eprintln!();
        eprint!("{warnings}");
    }
}

fn default_estimator() -> Box<dyn TokenEstimator> {
    if let Ok(est) = TiktokenEstimator::o200k_base() {
        return Box::new(est);
    }
    Box::new(ByteHeuristicEstimator)
}

fn read_input(input: &Input, label: &str) -> Result<Vec<u8>, TokenFoldError> {
    input
        .read()
        .map_err(|e| TokenFoldError::InvalidInput(format!("failed to read {label}: {e}")))
}

#[allow(clippy::too_many_arguments)]
fn validate_compression_request(
    target_tokens: Option<usize>,
    require_target: bool,
    prune: bool,
    keep_ratio: Option<f64>,
) -> Result<(), TokenFoldError> {
    if target_tokens == Some(0) {
        return Err(TokenFoldError::ConfigError(
            "target_tokens must be positive".to_string(),
        ));
    }
    if require_target && target_tokens.is_none() {
        return Err(TokenFoldError::ConfigError(
            "--require-target requires a target token budget".to_string(),
        ));
    }
    if prune && target_tokens.is_none() && keep_ratio.is_none() {
        return Err(TokenFoldError::ConfigError(
            "--prune requires a target token budget or keep ratio".to_string(),
        ));
    }
    if let Some(ratio) = keep_ratio
        && !(0.0 < ratio && ratio <= 1.0)
    {
        return Err(TokenFoldError::ConfigError(format!(
            "keep_ratio must be greater than 0 and at most 1, got {ratio}"
        )));
    }
    Ok(())
}

fn receipt_bytes(
    report: &tokenfold_core::report::CompressionReport,
    format: ReceiptFormatArg,
) -> Result<Vec<u8>, TokenFoldError> {
    let mut bytes = match format {
        ReceiptFormatArg::Json => json_pretty(report)?.into_bytes(),
        ReceiptFormatArg::Text => format!(
            "status: {:?}\nbudget: {:?}\noriginal_tokens: {}\ncompressed_tokens: {}\nsaved_tokens: {}\nsavings_pct: {:.1}\npreset: {}\nencoding: {}",
            report.status,
            report.budget.as_ref().map(|b| b.status),
            report.original_tokens,
            report.compressed_tokens,
            report.saved_tokens,
            report.savings_pct,
            report.preset,
            report.output_encoding,
        ).into_bytes(),
    };
    if matches!(format, ReceiptFormatArg::Text)
        && let Some(fidelity) = report.fidelity
    {
        bytes.extend_from_slice(format!("\nfidelity: {fidelity}").as_bytes());
    }
    if matches!(format, ReceiptFormatArg::Text)
        && let Some(digest) = &report.feature_digest
    {
        bytes.extend_from_slice(format!("\nfeature_digest: {digest}").as_bytes());
    }
    if matches!(format, ReceiptFormatArg::Text)
        && let (Some(hash), Some(score)) = (&report.stable_prefix_sha256, report.prefix_alignment)
    {
        bytes.extend_from_slice(
            format!("\nstable_prefix_sha256: {hash}\nprefix_alignment: {score}").as_bytes(),
        );
    }
    bytes.push(b'\n');
    Ok(bytes)
}

fn emit_receipt(
    report: &tokenfold_core::report::CompressionReport,
    format: ReceiptFormatArg,
    file: Option<&Path>,
    inspect: bool,
) -> Result<(), TokenFoldError> {
    use std::io::Write;
    let bytes = receipt_bytes(report, format)?;
    if let Some(path) = file {
        std::fs::write(path, bytes)?;
    } else if inspect {
        std::io::stdout().write_all(&bytes)?;
    } else {
        std::io::stderr().write_all(&bytes)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn cmd_inspect(
    global: &GlobalFlags,
    fidelity: FidelityArgs,
    input: Input,
    format: Option<FormatArg>,
    target_tokens: Option<usize>,
    preset: Option<PresetArg>,
    require_target: bool,
    encoding: Option<EncodingArg>,
    prune: bool,
    keep_ratio: Option<f64>,
    preserve: &[String],
    retrieval_store: Option<PathBuf>,
    retrieval_namespace: Option<String>,
    receipt_file: Option<PathBuf>,
    receipt_format: ReceiptFormatArg,
    list_transforms: bool,
) -> Result<i32, TokenFoldError> {
    if list_transforms {
        match receipt_format {
            ReceiptFormatArg::Json => {
                println!("{}", json_pretty(&render::render_transform_list_json())?)
            }
            ReceiptFormatArg::Text => print!("{}", render::render_transform_list()),
        }
        return Ok(0);
    }
    let overrides = overrides_for(
        global,
        preset,
        target_tokens,
        format,
        false,
        retrieval_namespace,
    );
    let resolved = config::resolve(&overrides, global.config.as_deref())?;
    let policy = build_policy(
        &resolved.effective,
        prune,
        keep_ratio,
        preserve,
        true,
        encoding,
        retrieval_store,
        global.representation,
        fidelity,
        require_target,
    )?;
    let bytes = read_input(&input, "input")?;
    let output = tokenfold_adapters::observation::compress_local(
        CompressionInput {
            format: resolved.effective.format.unwrap_or(InputFormat::Auto),
            bytes,
        },
        &policy,
        "cli",
    )?;
    emit_receipt(
        &output.report,
        receipt_format,
        receipt_file.as_deref(),
        true,
    )?;
    Ok(if require_target && !output.report.meets_exact_target() {
        7
    } else {
        0
    })
}

#[allow(clippy::too_many_arguments)]
fn cmd_compress(
    global: &GlobalFlags,
    fidelity: FidelityArgs,
    input: Input,
    output_path: Option<PathBuf>,
    format: Option<FormatArg>,
    target_tokens: Option<usize>,
    preset: Option<PresetArg>,
    require_target: bool,
    encoding: Option<EncodingArg>,
    prune: bool,
    keep_ratio: Option<f64>,
    preserve: Vec<String>,
    retrieval_store: Option<PathBuf>,
    retrieval_namespace: Option<String>,
    receipt_file: Option<PathBuf>,
    receipt_format: ReceiptFormatArg,
) -> Result<i32, TokenFoldError> {
    let overrides = overrides_for(
        global,
        preset,
        target_tokens,
        format,
        false,
        retrieval_namespace,
    );
    let resolved = config::resolve(&overrides, global.config.as_deref())?;
    let policy = build_policy(
        &resolved.effective,
        prune,
        keep_ratio,
        &preserve,
        false,
        encoding,
        retrieval_store,
        global.representation,
        fidelity,
        require_target,
    )?;
    maintain_ledger(&resolved.effective);
    let bytes = read_input(&input, "input")?;
    if policy.fidelity == Some(Fidelity::Reversible)
        && policy.pruning.is_some()
        && !policy.enable.is_empty()
        && matches!(
            resolved.effective.format,
            None | Some(
                InputFormat::Auto
                    | InputFormat::PlainText
                    | InputFormat::CommandOutput
                    | InputFormat::GitDiff
            )
        )
    {
        if resolved.project_retrieval_settings {
            return Err(TokenFoldError::ConfigError(
                "reversible selection requires trusted retrieval settings".into(),
            ));
        }
        if resolved
            .effective
            .retrieval_max_restore_bytes
            .is_some_and(|limit| bytes.len() > limit)
        {
            return Err(TokenFoldError::ConfigError(
                "input exceeds the configured restore limit".into(),
            ));
        }
    }
    let output = tokenfold_adapters::observation::compress_local(
        CompressionInput {
            format: resolved.effective.format.unwrap_or(InputFormat::Auto),
            bytes,
        },
        &policy,
        "cli",
    )?;

    if require_target && !output.report.meets_exact_target() {
        emit_receipt(
            &output.report,
            receipt_format,
            receipt_file.as_deref(),
            false,
        )?;
        let reason = if output.report.estimator.is_exact {
            "budget unmet"
        } else {
            "budget cannot be verified with an estimated token count"
        };
        eprintln!(
            "tokenfold: {reason}: counted {} tokens; target {}. Output suppressed (--require-target).",
            output.report.compressed_tokens,
            output
                .report
                .budget
                .as_ref()
                .and_then(|budget| budget.target_tokens)
                .or(target_tokens)
                .expect("validated above"),
        );
        return Ok(7);
    }

    write_payload(output_path.as_deref(), &output.bytes)?;
    let input_path = match &input {
        Input::Path(path) => Some(path.as_path()),
        Input::Stdin => None,
    };
    record_to_ledger(&resolved.effective, &output.report, input_path, "stdin");
    emit_receipt(
        &output.report,
        receipt_format,
        receipt_file.as_deref(),
        false,
    )?;
    Ok(0)
}

fn cmd_decode(
    input: Input,
    output: Option<PathBuf>,
    from: DecodeFormatArg,
) -> Result<i32, TokenFoldError> {
    use tokenfold_adapters::AdapterFormat;
    use tokenfold_core::DecodeFormat;

    let bytes = read_input(&input, "encoded input")?;
    let provider = |format| {
        tokenfold_adapters::dedup::expand_line_blocks(format, &bytes).map_err(|error| {
            TokenFoldError::InvalidInput(format!("cannot expand provider line blocks: {error:?}"))
        })
    };
    let decoded = match from {
        DecodeFormatArg::Auto => tokenfold_core::decode(&bytes, DecodeFormat::Auto),
        DecodeFormatArg::Json => tokenfold_core::decode(&bytes, DecodeFormat::Json),
        DecodeFormatArg::Toon => tokenfold_core::decode(&bytes, DecodeFormat::Toon),
        DecodeFormatArg::Text => tokenfold_core::decode(&bytes, DecodeFormat::Text),
        DecodeFormatArg::OpenAiChat => provider(AdapterFormat::OpenAiChat),
        DecodeFormatArg::OpenAiResponses => provider(AdapterFormat::OpenAiResponses),
        DecodeFormatArg::AnthropicMessages => provider(AdapterFormat::AnthropicMessages),
    }?;
    write_payload(output.as_deref(), &decoded)?;
    Ok(0)
}
fn cmd_diff(global: &GlobalFlags, raw: Input, compressed: Input) -> Result<i32, TokenFoldError> {
    let raw_bytes = read_input(&raw, "raw input")?;
    let compressed_bytes = read_input(&compressed, "compressed input")?;

    let estimator = default_estimator();
    let raw_tokens = estimator.count_bytes(&raw_bytes);
    let compressed_tokens = estimator.count_bytes(&compressed_bytes);
    let info = estimator.info();
    let savings_pct = if raw_tokens == 0 {
        0.0
    } else {
        raw_tokens.saturating_sub(compressed_tokens) as f64 / raw_tokens as f64 * 100.0
    };

    let raw_text = String::from_utf8_lossy(&raw_bytes);
    let compressed_text = String::from_utf8_lossy(&compressed_bytes);
    let lines = diff::diff_lines(&raw_text, &compressed_text);

    if global.json {
        let payload = serde_json::json!({
            "raw_tokens": raw_tokens,
            "compressed_tokens": compressed_tokens,
            "saved_tokens": raw_tokens.saturating_sub(compressed_tokens),
            "savings_pct": savings_pct,
            "estimator": { "backend": info.backend, "model": info.model, "is_exact": info.is_exact },
            "hunks": diff::to_json(&lines),
        });
        println!("{}", json_pretty(&payload)?);
    } else {
        let colors = render::stdout_colors(global.no_color);
        println!(
            "{}",
            diff::render_header(raw_tokens, compressed_tokens, savings_pct, info.is_exact)
        );
        print!("{}", diff::render_body(&lines, &colors));
    }
    Ok(0)
}

fn cmd_output_savings(
    global: &GlobalFlags,
    baseline: Input,
    shaped: Option<Input>,
    ratio: Option<f64>,
) -> Result<i32, TokenFoldError> {
    let baseline_bytes = read_input(&baseline, "baseline output")?;
    let estimator = default_estimator();

    let report = if let Some(shaped_input) = shaped {
        let shaped_bytes = read_input(&shaped_input, "shaped output")?;
        tokenfold_output::measure_output_savings(&baseline_bytes, &shaped_bytes, &*estimator)
    } else if let Some(ratio) = ratio {
        let hint = estimator.count_bytes(&baseline_bytes);
        tokenfold_output::estimate_output_savings(ratio, hint)
    } else {
        return Err(TokenFoldError::InvalidInput(
            "output-savings requires either a SHAPED file argument or --ratio <f64>".to_string(),
        ));
    };

    if global.json {
        println!("{}", json_pretty(&report)?);
    } else {
        println!("profile: {}", report.profile);
        if let Some(n) = report.measured_output_tokens_saved {
            println!("measured_output_tokens_saved: {n}");
        }
        if let Some(n) = report.estimated_output_tokens_saved {
            println!("estimated_output_tokens_saved: {n}");
        }
        println!("provenance: {}", report.provenance);
    }
    Ok(0)
}

fn cmd_learn(global: &GlobalFlags, apply: bool) -> Result<i32, TokenFoldError> {
    let overrides = overrides_for(global, None, None, None, false, None);
    let resolved = config::resolve(&overrides, global.config.as_deref())?;

    let records = if resolved.effective.analytics_enabled {
        let store =
            tokenfold_core::stats::LedgerStore::new(resolved.effective.analytics_ledger_path);
        store.read_all()?
    } else {
        Vec::new()
    };

    let proposals = tokenfold_learn::propose_policy_changes(&records);

    if global.json {
        let payload: Vec<_> = proposals
            .iter()
            .map(|p| {
                serde_json::json!({
                    "scope": p.scope,
                    "observation": p.observation,
                    "suggestion": p.suggestion,
                    "confidence": p.confidence,
                    "sample_size": p.sample_size,
                })
            })
            .collect();
        println!("{}", json_pretty(&payload)?);
    } else if proposals.is_empty() {
        println!(
            "No policy changes proposed (not enough ledger history yet, or current settings already perform well)."
        );
    } else {
        for p in &proposals {
            println!("[{}] {}", p.scope, p.observation);
            println!(
                "  suggestion: {} (confidence {:.0}%, n={})",
                p.suggestion,
                p.confidence * 100.0,
                p.sample_size
            );
        }
        if !apply {
            println!(
                "\nNo changes written. Re-run with --apply to write the first proposal into tokenfold.toml."
            );
        }
    }

    if apply {
        match proposals.first() {
            Some(proposal) if proposal.scope == "conservative" => {
                apply_mode_change(global, resolved.config_path.as_deref(), "balanced")?;
                if !global.json {
                    println!(
                        "Applied: [compression] preset = \"balanced\" written to tokenfold.toml"
                    );
                }
            }
            _ => {
                if !global.json {
                    println!("Nothing to apply.");
                }
            }
        }
    }

    Ok(0)
}

/// Writes `[compression].preset = preset` into the resolved config file (or a new `tokenfold.toml`
/// in the current directory if none exists yet), preserving every other key already there.
/// Round-trips through `toml::Value` rather than a comment-preserving editor -- this is a
/// single local config file, not a shared document, so losing comments on a `--apply` write is
/// an acceptable trade for not adding a TOML-editing dependency.
fn apply_mode_change(
    global: &GlobalFlags,
    config_path: Option<&Path>,
    preset: &str,
) -> Result<(), TokenFoldError> {
    let target = config_path
        .map(Path::to_path_buf)
        .or_else(|| global.config.clone())
        .unwrap_or_else(|| PathBuf::from("tokenfold.toml"));

    let mut doc: toml::Value = if target.exists() {
        let text = std::fs::read_to_string(&target)?;
        text.parse().map_err(|e| {
            TokenFoldError::ConfigError(format!("{} is not valid TOML: {e}", target.display()))
        })?
    } else {
        toml::Value::Table(toml::map::Map::new())
    };

    let table = doc.as_table_mut().ok_or_else(|| {
        TokenFoldError::ConfigError(format!(
            "{} is not a TOML table at its root",
            target.display()
        ))
    })?;
    let compression = table
        .entry("compression")
        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
    let compression_table = compression
        .as_table_mut()
        .ok_or_else(|| TokenFoldError::ConfigError("[compression] is not a table".to_string()))?;
    compression_table.insert(
        "preset".to_string(),
        toml::Value::String(preset.to_string()),
    );

    let rendered = toml::to_string_pretty(&doc).map_err(|e| {
        TokenFoldError::InternalError(format!("failed to serialize tokenfold.toml: {e}"))
    })?;
    std::fs::write(&target, rendered)?;
    Ok(())
}

/// `(combined_output, exit_code, duration_ms, stdout_bytes, stderr_bytes)` from a wrapped child.
type ChildRun = (Vec<u8>, Option<i32>, u64, usize, usize);

/// Runs a child command directly (the tokenfold-only path).
fn run_child(program: &str, args: &[String]) -> Result<ChildRun, TokenFoldError> {
    let start = std::time::Instant::now();
    let child_output = std::process::Command::new(program)
        .args(args)
        .output()
        .map_err(|e| TokenFoldError::InvalidInput(format!("failed to launch `{program}`: {e}")))?;
    let duration_ms = start.elapsed().as_millis() as u64;
    // ponytail: combines stdout+stderr by concatenation (stdout then stderr), not true
    // chronological interleaving. Good enough for compression; upgrade to a real merged pipe
    // (or add `--passthrough-stderr` to skip the merge) if interleaving order ever matters.
    let mut raw = child_output.stdout.clone();
    raw.extend_from_slice(&child_output.stderr);
    Ok((
        raw,
        child_output.status.code(),
        duration_ms,
        child_output.stdout.len(),
        child_output.stderr.len(),
    ))
}

fn is_git_status(program: &str, args: &[String]) -> bool {
    if !Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            name.eq_ignore_ascii_case("git") || name.eq_ignore_ascii_case("git.exe")
        })
    {
        return false;
    }
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
            | "--super-prefix" => {
                args.next();
            }
            "status" => return true,
            arg if !arg.starts_with('-') => return false,
            _ => {}
        }
    }
    false
}

fn stored_wrap_preview(
    strategy: &str,
    raw: &[u8],
    mut candidate: Vec<u8>,
    config: &config::Effective,
    expired: impl Fn() -> bool,
) -> Option<(Vec<u8>, RetrievalMarker)> {
    let namespace = &config.retrieval_namespace;
    let ttl = config
        .retrieval_ttl_seconds
        .unwrap_or(tokenfold_core::retrieval_store::DEFAULT_TTL_SECONDS);
    if config.retrieval_backend != "filesystem"
        || ttl < tokenfold_core::budget::MIN_LOSSY_TTL_SECONDS
        || (!config.retrieval_authorized_namespaces.is_empty()
            && !config.retrieval_authorized_namespaces.contains(namespace))
        || config
            .retrieval_max_restore_bytes
            .is_some_and(|limit| raw.len() > limit)
        || candidate.len() >= raw.len()
    {
        return None;
    }
    let hash = tokenfold_core::retrieval_store::hex_sha256(raw);
    let marker = format!(
        "[tokenfold:retrieve hash={hash} alg=sha256 namespace={namespace} bytes={} ttl={ttl}]\n",
        raw.len()
    );
    if tokenfold_core::transforms::redaction::contains_secret(marker.as_bytes()) {
        return None;
    }
    if !candidate.is_empty() && !candidate.ends_with(b"\n") {
        candidate.push(b'\n');
    }
    candidate.extend_from_slice(marker.as_bytes());
    if tokenfold_core::pipeline::wrap_candidate_baseline_tokens(
        raw,
        &candidate,
        InputFormat::CommandOutput,
        &expired,
    )
    .is_none()
        || expired()
    {
        return None;
    }
    let store = RetrievalStore::filesystem(
        config
            .retrieval_store_path
            .clone()
            .unwrap_or_else(tokenfold_core::retrieval_store::default_store_path),
    );
    // The store screens the entire raw original before creating any files, including the omitted bytes.
    let marker = store
        .store_batch_with_strategy_until(
            &[(raw, namespace.as_str(), Some(ttl))],
            config.retrieval_max_store_bytes,
            Some(&RetrievalStrategy::new(strategy, "1.0.0")),
            expired,
        )
        .ok()??
        .pop()?;
    Some((candidate, marker))
}

/// Inputs to [`build_pipeline_report`]. Grouped into a struct because there are too many for a
/// readable positional signature.
struct BuildPipeline<'a> {
    rtk_ran: bool,
    rtk_version: Option<&'a str>,
    rtk_duration_ms: Option<f64>,
    rtk_stage_status: &'a str,
    rtk_bypass_reason: Option<&'a str>,
    rtk_capture_raw: bool,
    raw_capture_completeness: Option<&'a str>,
    raw_input_bytes: Option<usize>,
    raw_input_tokens: Option<usize>,
    raw_stored: bool,
    rtk_evidence_ref: Option<String>,
    /// Bytes actually entering `compress()` (post-RTK on the RTK path, post-filter on the
    /// fail-open path). Must match what `report.original_tokens` was counted over, so the
    /// tokenfold stage's byte and token savings stay consistent and RTK/filter reductions are
    /// never credited to tokenfold_core.
    compress_input_bytes: usize,
    final_output_bytes: usize,
    store_originals: bool,
    compress_ms: f64,
    report: &'a tokenfold_core::report::CompressionReport,
}

/// Assembles the staged `raw -> RTK -> tokenfold` receipt. RTK's savings live only in the
/// RTK stage and in `total_saved_tokens`; they are never folded into the top-level
/// `saved_tokens`, which stays scoped to tokenfold_core.
fn build_pipeline_report(p: BuildPipeline) -> PipelineReport {
    let report = p.report;

    // --- RTK stage ---
    // The effective result of the RTK stage is the input to compression; after
    // a rollback this is the captured original rather than RTK's filtered output.
    let (rtk_output_bytes, rtk_output_tokens) = if p.rtk_ran {
        (Some(p.compress_input_bytes), Some(report.original_tokens))
    } else {
        (None, None)
    };
    let rtk_saved_bytes = match (p.raw_input_bytes, rtk_output_bytes) {
        (Some(i), Some(o)) => Some(i.saturating_sub(o)),
        _ => None,
    };
    let rtk_saved_tokens = match (p.raw_input_tokens, rtk_output_tokens) {
        (Some(i), Some(o)) => Some(i.saturating_sub(o)),
        _ => None,
    };
    let rtk_recoverability = if p.raw_stored {
        "full"
    } else if p.rtk_ran && p.rtk_capture_raw {
        "none"
    } else {
        "not_applicable"
    };
    let rtk_stage = PipelineStageReport {
        id: "rtk".to_string(),
        version: p.rtk_version.map(str::to_string),
        input_bytes: p.raw_input_bytes,
        output_bytes: rtk_output_bytes,
        saved_bytes: rtk_saved_bytes,
        input_tokens: p.raw_input_tokens,
        output_tokens: rtk_output_tokens,
        saved_tokens: rtk_saved_tokens,
        estimator: p.raw_input_tokens.map(|_| report.estimator.clone()),
        status: p.rtk_stage_status.to_string(),
        duration_ms: p.rtk_duration_ms,
        bypass_reason: p.rtk_bypass_reason.map(str::to_string),
        provenance: match p.rtk_version {
            Some(v) => format!("external:rtk@{v}"),
            None => "external:rtk".to_string(),
        },
        recoverability: rtk_recoverability.to_string(),
        evidence_ref: p.rtk_evidence_ref,
    };

    // --- tokenfold stage ---
    let tf_status = if report.compressed_tokens < report.original_tokens {
        "applied"
    } else {
        "passthrough"
    };
    let tf_stage = PipelineStageReport {
        id: "tokenfold".to_string(),
        version: Some(env!("CARGO_PKG_VERSION").to_string()),
        input_bytes: Some(p.compress_input_bytes),
        output_bytes: Some(p.final_output_bytes),
        saved_bytes: Some(p.compress_input_bytes.saturating_sub(p.final_output_bytes)),
        input_tokens: Some(report.original_tokens),
        output_tokens: Some(report.compressed_tokens),
        saved_tokens: Some(report.saved_tokens),
        estimator: Some(report.estimator.clone()),
        status: tf_status.to_string(),
        duration_ms: Some(p.compress_ms),
        bypass_reason: None,
        provenance: "tokenfold_core".to_string(),
        recoverability: if p.store_originals { "full" } else { "none" }.to_string(),
        evidence_ref: None,
    };

    let raw_capture = if !p.rtk_ran || !p.rtk_capture_raw {
        "not_applicable"
    } else {
        p.raw_capture_completeness.unwrap_or("unavailable")
    };
    let upstream_recoverability = if !p.rtk_ran {
        "not_applicable"
    } else if p.raw_stored {
        "full"
    } else if p.store_originals {
        "tokenfold_only"
    } else {
        "none"
    };

    PipelineReport {
        raw_input_bytes: p.raw_input_bytes,
        raw_input_tokens: p.raw_input_tokens,
        final_output_bytes: p.final_output_bytes,
        final_output_tokens: report.compressed_tokens,
        // Same estimator across raw and final (estimator_for mirrors report.estimator).
        total_saved_tokens: p
            .raw_input_tokens
            .map(|r| r.saturating_sub(report.compressed_tokens)),
        raw_capture: raw_capture.to_string(),
        upstream_recoverability: upstream_recoverability.to_string(),
        stages: vec![rtk_stage, tf_stage],
    }
}

#[allow(clippy::too_many_arguments)]
fn cmd_wrap(
    global: &GlobalFlags,
    argv: Vec<String>,
    store_originals: bool,
    retrieve_namespace: Option<String>,
    use_rtk: bool,
    rtk_capture_raw: bool,
) -> Result<i32, TokenFoldError> {
    let Some((program, args)) = argv.split_first() else {
        return Err(TokenFoldError::InvalidInput(
            "wrap requires a command after `--`, e.g. `tokenfold wrap -- git diff`".to_string(),
        ));
    };
    let preserve_git_status = is_git_status(program, args);

    let overrides = overrides_for(
        global,
        None,
        None,
        None,
        store_originals,
        retrieve_namespace,
    );
    let resolved = config::resolve(&overrides, global.config.as_deref())?;
    validate_enable_requires_experimental(&resolved.effective)?;
    let mut policy = build_policy(
        &resolved.effective,
        false,
        None,
        &[],
        false,
        None,
        None,
        global.representation,
        FidelityArgs::default(),
        false,
    )?;
    let wrap_limit = std::time::Duration::from_millis(policy.deadline_ms.unwrap_or(250));
    policy.deadline_ms = Some(wrap_limit.as_millis() as u64);
    policy.store_originals &= !resolved.project_retrieval_settings;
    let feature_digest = tokenfold_core::features::snapshot(&policy).feature_digest;
    maintain_ledger(&resolved.effective);

    // --- Stage 1: acquire command output, RTK-composed or direct. ---
    // RTK preflight runs *before* the child. If RTK is missing/incompatible we fail open
    // to the tokenfold-only path here, before any side-effectful command has started. Once RTK
    // (or the child) has been spawned we never rerun it â€” its output and exit code are final.
    let mut rtk_ran = false;
    let mut rtk_version: Option<String> = None;
    let mut rtk_duration_ms: Option<f64> = None;
    let mut rtk_raw_capture: Option<rtk::RawCapture> = None;
    let mut rtk_stage_status = "not_applicable".to_string();
    let mut rtk_bypass_reason: Option<String> = None;

    let (mut raw, child_exit_code, duration_ms, mut stdout_bytes, stderr_bytes) =
        if use_rtk && !preserve_git_status {
            match rtk::preflight() {
                rtk::Preflight::Ready { path, version } => {
                    let run = rtk::run(&path, &version, &argv, rtk_capture_raw)?;
                    rtk_ran = true;
                    rtk_version = Some(run.version.clone());
                    rtk_duration_ms = Some(run.duration_ms);
                    rtk_raw_capture = run.raw_capture;
                    rtk_stage_status = run.stage_status.clone();
                    if !rtk_capture_raw {
                        rtk_bypass_reason = Some(
                            "pre-RTK output was not captured; external rewrite not verified".into(),
                        );
                    }
                    let n = run.output.len();
                    (run.output, run.exit_code, run.duration_ms as u64, n, 0)
                }
                rtk::Preflight::FailOpen { status, note } => {
                    rtk_stage_status = status;
                    rtk_bypass_reason = Some(note);
                    run_child(program, args)?
                }
            }
        } else {
            run_child(program, args)?
        };

    let requested_format = resolved.effective.format.unwrap_or(InputFormat::Auto);
    if !matches!(
        requested_format,
        InputFormat::Auto | InputFormat::OpenAiJson | InputFormat::AnthropicJson
    ) || !raw.trim_ascii_start().starts_with(b"{")
    {
        // Core needs the default counter even on fallback; first load is not optional work.
        tokenfold_core::pipeline::configured_estimator();
    }
    let budget_start = std::time::Instant::now();
    let remaining = || wrap_limit.saturating_sub(budget_start.elapsed());
    let mut rtk_baseline_tokens = None;
    let mut rtk_never_worse_reverted = false;
    if let Some(capture) = rtk_raw_capture
        .as_ref()
        .filter(|capture| capture.completeness == "complete")
    {
        let reason = if tokenfold_core::router::json_is_invalid(requested_format, &capture.bytes) {
            Some("invalid JSON in complete RTK raw capture")
        } else if tokenfold_core::router::has_workflow_tags(&capture.bytes) {
            Some("workflow tag in complete RTK raw capture")
        } else if capture.bytes != raw {
            rtk_baseline_tokens = tokenfold_core::pipeline::wrap_candidate_baseline_tokens(
                &capture.bytes,
                &raw,
                requested_format,
                || remaining().is_zero(),
            );
            rtk_never_worse_reverted = rtk_baseline_tokens.is_none() || remaining().is_zero();
            rtk_never_worse_reverted
                .then_some("RTK rewrite grew or could not be verified within budget")
        } else {
            None
        };
        if let Some(reason) = reason {
            raw.clone_from(&capture.bytes);
            stdout_bytes = raw.len();
            rtk_stage_status = "rolled_back".into();
            rtk_bypass_reason = Some(reason.into());
        }
    }
    let protect_workflow = tokenfold_core::router::has_workflow_tags(&raw);
    let invalid_json =
        !preserve_git_status && tokenfold_core::router::json_is_invalid(requested_format, &raw);

    // Check for a trusted filter pack matching the invoked argv *before* the generic
    // compress() pipeline runs. Composition choice (a command filter may run either before
    // or alongside generic log_compaction): the filter stage-pipeline runs first, its own
    // candidate guard ensures it never hands compress() growth over the true raw
    // bytes, and its (possibly reduced) output is simply what compress() then sees as its
    // input â€” no special bypass path in `pipeline.rs`. One side effect of this choice:
    // `CompressionReport.original_tokens`/`saved_tokens` reflect the post-filter input to
    // compress(), not the true pre-filter raw size â€” `CommandReport.raw_output_bytes` below
    // still reports the true raw byte count for that visibility.
    //
    // Double-filtering avoidance: when RTK ran, it already owns command-specific
    // filtering, so tokenfold's overlapping filter pack is skipped. Mandatory redaction,
    // generic compression, safety rollback, and the compress-level never_worse guard still run
    // (they live inside compress()).
    let mut preview_bypass = None;
    let mut wrap_marker = None;
    let thresholds = policy.thresholds;
    let (pipeline_input, filter_pack_id, filter_version, filter_never_worse_reverted) = if rtk_ran
        || preserve_git_status
        || protect_workflow
        || invalid_json
        || remaining().is_zero()
    {
        (raw.clone(), None, None, false)
    } else {
        let mut raw_tokens = None;
        let mut enough_tokens = |minimum: usize| {
            minimum == 0
                || raw_tokens
                    .get_or_insert_with(|| {
                        tokenfold_core::pipeline::configured_estimator()
                            .count_bytes_until(&raw, &mut || remaining().is_zero())
                    })
                    .is_some_and(|tokens| tokens >= minimum)
        };
        let filter_match = tokenfold_core::filters::resolve_matching_filter(
            &tokenfold_core::filters::FilterLookup {
                argv: &argv,
                raw_output: &raw,
                enabled: resolved.effective.filters_enabled,
                project_filters_path: Some(&resolved.effective.filters_project_filters_path),
                user_filters_path: Some(&resolved.effective.filters_user_filters_path),
                trust_store_path: &resolved.effective.filters_trust_store_path,
                trust_project_filters: resolved.effective.filters_trust_project_filters,
            },
        );
        match &filter_match {
            Some(matched)
                if !remaining().is_zero()
                    && enough_tokens(thresholds.min_unit_tokens)
                    && (!matched.filter.stages.iter().any(|stage| {
                        use tokenfold_core::filters::Stage;
                        matches!(
                            stage,
                            Stage::MaxLines { .. }
                                | Stage::Truncate { .. }
                                | Stage::Head { .. }
                                | Stage::Tail { .. }
                        )
                    }) || (enough_tokens(thresholds.min_lossy_tokens)
                        && thresholds.shell_size_allowed(&raw)))
                    && !remaining().is_zero() =>
            {
                let (filtered, truncated) = matched
                    .filter
                    .apply_with_truncation_until(&raw, || remaining().is_zero())?
                    .unwrap_or_else(|| (raw.clone(), false));
                // Storing the post-filter pipeline input cannot recover removed styling or lines.
                let (bytes, reverted) = if truncated || (policy.store_originals && raw != filtered)
                {
                    let (strategy, bypass) = if truncated {
                        ("wrap_truncation", "truncation_not_stored")
                    } else {
                        ("wrap_filter", "filter_not_stored")
                    };
                    preview_bypass = Some(bypass);
                    let eligible = truncated
                        || (matches!(
                            requested_format,
                            InputFormat::Auto | InputFormat::CommandOutput
                        ) && !tokenfold_core::router::plausible_json_container(&raw)
                            && !tokenfold_core::router::plausible_json_container(&filtered)
                            && thresholds.shell_size_allowed(&raw)
                            && enough_tokens(thresholds.min_lossy_tokens));
                    let stored = if policy.store_originals && eligible && !remaining().is_zero() {
                        stored_wrap_preview(strategy, &raw, filtered, &resolved.effective, || {
                            remaining().is_zero()
                        })
                    } else {
                        None
                    };
                    match stored {
                        Some((bytes, marker)) => {
                            wrap_marker = Some(marker);
                            (bytes, false)
                        }
                        None => (raw.clone(), false),
                    }
                } else {
                    let verified = raw != filtered
                        && tokenfold_core::pipeline::wrap_candidate_baseline_tokens(
                            &raw,
                            &filtered,
                            requested_format,
                            || remaining().is_zero(),
                        )
                        .is_some();
                    if verified && !remaining().is_zero() {
                        (filtered, false)
                    } else {
                        (raw.clone(), true)
                    }
                };
                (
                    bytes,
                    Some(matched.pack_id.clone()),
                    Some(matched.filter.version.clone()),
                    reverted,
                )
            }
            _ => (raw.clone(), None, None, false),
        }
    };

    let preserve_output = preserve_git_status || preview_bypass.is_some() || invalid_json;
    let format = if invalid_json {
        InputFormat::CommandOutput
    } else if preserve_output {
        // Pass the full fallback, or the marked preview, through mandatory redaction only.
        policy.disabled.extend(
            tokenfold_core::modes::ALL_ENTRIES
                .iter()
                .map(|entry| entry.transform_id.as_str().to_owned()),
        );
        if preview_bypass.is_some() {
            policy.store_originals = false;
        }
        InputFormat::CommandOutput
    } else {
        requested_format
    };
    let compress_input_bytes = pipeline_input.len();
    let compression_input = CompressionInput {
        format,
        bytes: pipeline_input.clone(),
    };
    let compress_start = std::time::Instant::now();
    let mut output = if invalid_json {
        tokenfold_core::pipeline::compress_invalid_json(compression_input, &policy, "wrap")
    } else {
        tokenfold_core::pipeline::compress_wrapped(compression_input, &policy, budget_start)
    }?;
    output.report.feature_digest = Some(feature_digest);
    let compress_ms = compress_start.elapsed().as_secs_f64() * 1000.0;
    let deadline_elapsed = || remaining().is_zero();
    if !invalid_json && deadline_elapsed() && !preserve_git_status {
        tokenfold_core::pipeline::note_deadline(&mut output.report);
    }

    let redaction_applied =
        output.report.transforms.iter().any(|entry| {
            entry.id == "secret_redaction" && entry.status == TransformStatus::Applied
        });
    let compress_never_worse =
        !redaction_applied && output.report.compressed_tokens > output.report.original_tokens;
    if compress_never_worse || (preserve_output && !redaction_applied) {
        output.bytes = pipeline_input;
    }
    if let Some(marker) = &wrap_marker {
        output.report.retrieval = Some(RetrievalReport {
            store_namespace: marker.namespace.clone(),
            hash_algorithm: marker.alg.into(),
            marker_count: 1,
            ttl_seconds: marker.ttl_seconds,
            persisted_original_bytes: marker.bytes,
            skipped_original_bytes: 0,
        });
    }
    let never_worse_applied =
        filter_never_worse_reverted || compress_never_worse || rtk_never_worse_reverted;

    // --- Stage 2 accounting: CCR raw-capture ingestion. ---
    // The transient tee file was already deleted by rtk::run's RAII guard once its bytes were
    // read into memory; here we only persist those in-memory bytes through the normal
    // redaction/persistence gate. `RetrievalStore::store` refuses secret-matched bytes, so a
    // secret capture is never persisted.
    let mut raw_input_bytes: Option<usize> = None;
    let mut raw_input_tokens: Option<usize> = None;
    let mut rtk_evidence_ref: Option<String> = None;
    let mut raw_stored = false;
    if let Some(cap) = &rtk_raw_capture {
        if cap.completeness == "complete" {
            raw_input_bytes = Some(cap.bytes.len());
            raw_input_tokens = if cap.bytes == raw {
                Some(output.report.original_tokens)
            } else {
                rtk_baseline_tokens
            };
        }
        if invalid_json {
            rtk_bypass_reason
                .get_or_insert_with(|| "raw capture not persisted after invalid JSON".into());
        } else if rtk_stage_status == "rolled_back" {
            // The complete capture is already the Core input; no duplicate RTK evidence is needed.
        } else if deadline_elapsed()
            || output
                .report
                .bypass
                .as_ref()
                .is_some_and(|bypass| bypass.reason == "deadline")
        {
            tokenfold_core::pipeline::note_deadline(&mut output.report);
            rtk_bypass_reason = Some("raw capture not persisted after compression deadline".into());
        } else if cap.completeness == "complete" {
            let store = tokenfold_core::retrieval_store::RetrievalStore::open(
                &resolved.effective.retrieval_backend,
                "sha256",
                resolved.effective.retrieval_store_path.clone(),
            )?;
            match store.store_batch_within_until(
                &[(
                    &cap.bytes,
                    &resolved.effective.retrieval_namespace,
                    resolved.effective.retrieval_ttl_seconds,
                )],
                None,
                deadline_elapsed,
            ) {
                Ok(Some(mut markers)) => {
                    raw_stored = true;
                    rtk_evidence_ref = markers.pop().map(|marker| marker.hash);
                    if deadline_elapsed() {
                        tokenfold_core::pipeline::note_deadline(&mut output.report);
                    }
                }
                Ok(None) => {
                    tokenfold_core::pipeline::note_deadline(&mut output.report);
                    rtk_bypass_reason =
                        Some("raw capture not persisted after compression deadline".into());
                }
                Err(TokenFoldError::SafetyViolation(_)) => {
                    // Never persisted; the receipt labels the pre-RTK stage unrecoverable.
                    rtk_bypass_reason = Some(
                        "pre-RTK raw capture matched a secret pattern and was not persisted"
                            .to_string(),
                    );
                }
                Err(e) => {
                    rtk_bypass_reason = Some(format!("failed to persist pre-RTK raw capture: {e}"));
                }
            }
        } else {
            rtk_bypass_reason = Some(format!(
                "pre-RTK raw capture is {}; upstream detail is unrecoverable",
                cap.completeness
            ));
        }
    }

    if use_rtk {
        let final_output_bytes = output.bytes.len();
        let pipeline = build_pipeline_report(BuildPipeline {
            rtk_ran,
            rtk_version: rtk_version.as_deref(),
            rtk_duration_ms,
            rtk_stage_status: &rtk_stage_status,
            rtk_bypass_reason: rtk_bypass_reason.as_deref(),
            rtk_capture_raw,
            raw_capture_completeness: rtk_raw_capture.as_ref().map(|c| c.completeness.as_str()),
            raw_input_bytes,
            raw_input_tokens,
            raw_stored,
            rtk_evidence_ref,
            // What compress() actually sees: post-RTK bytes on the RTK path, post-filter bytes on
            // the fail-open path (pipeline_input == raw.clone() when rtk ran). The true pre-filter
            // raw byte count stays visible via CommandReport.raw_output_bytes.
            compress_input_bytes,
            final_output_bytes,
            store_originals: store_originals && !invalid_json,
            compress_ms,
            report: &output.report,
        });
        output.report.pipeline = Some(pipeline);
    }

    output.report.command = Some(CommandReport {
        command_family: None,
        child_exit_code,
        duration_ms,
        raw_output_bytes: raw.len(),
        stdout_bytes,
        stderr_bytes,
        stderr_mode: "captured".to_string(),
        stderr_truncated: false,
        compressed_output_bytes: output.bytes.len(),
        filter_pack_id,
        filter_version,
        never_worse_applied,
        bypass_reason: if invalid_json {
            Some("invalid_json".into())
        } else if let Some(bypass) = &output.report.bypass {
            Some(bypass.reason.clone())
        } else {
            preview_bypass
                .filter(|_| wrap_marker.is_none())
                .map(str::to_owned)
        },
    });

    write_payload(None, &output.bytes)?;

    // Record redacted ledger metadata for this run, best-effort (see `record_to_ledger`).
    // Wrapped commands have no file-path attribution to hash, hence the "wrap" placeholder.
    record_to_ledger(&resolved.effective, &output.report, None, "wrap");

    if resolved.effective.json {
        eprintln!("{}", json_pretty(&output.report)?);
    } else if !resolved.effective.quiet {
        print_human_report(
            &output.report,
            resolved.effective.target_tokens,
            false,
            resolved.effective.no_color,
            global.no_truncate,
        );
    }

    Ok(child_exit_code.unwrap_or(1))
}

fn cmd_benchmark(
    global: &GlobalFlags,
    fixtures: Vec<PathBuf>,
    format: Option<FormatArg>,
) -> Result<i32, TokenFoldError> {
    if fixtures.is_empty() {
        return Err(TokenFoldError::InvalidInput(
            "benchmark requires at least one fixture path".to_string(),
        ));
    }
    let policy = CompressionPolicy::builder()
        .representation(global.representation)
        .fidelity(Fidelity::Lossless)
        .build()?;

    let mut rows = Vec::new();
    for path in &fixtures {
        let bytes = std::fs::read(path)?;
        let start = std::time::Instant::now();
        let output = tokenfold_core::compress(
            CompressionInput {
                format: format.map_or(InputFormat::Auto, FormatArg::to_input_format),
                bytes,
            },
            &policy,
        )?;
        rows.push((path.clone(), output.report, start.elapsed()));
    }

    if global.json {
        let arr: Vec<_> = rows
            .iter()
            .map(|(path, report, elapsed)| {
                serde_json::json!({
                    "fixture": path.display().to_string(),
                    "report": report,
                    "elapsed_micros": elapsed.as_micros() as u64,
                })
            })
            .collect();
        println!("{}", json_pretty(&arr)?);
    } else {
        println!(
            "{:<32} {:>10} {:>10} {:>9} {:>8} {:>10}",
            "FIXTURE", "BEFORE", "AFTER", "SAVED", "%", "ELAPSED"
        );
        for (path, report, elapsed) in &rows {
            println!(
                "{:<32} {:>10} {:>10} {:>9} {:>7.1}% {:>10?}",
                path.display(),
                report.original_tokens,
                report.compressed_tokens,
                report.saved_tokens,
                report.savings_pct,
                elapsed
            );
        }
    }
    Ok(0)
}

fn detect_agents(global: &GlobalFlags, filter: Option<&str>) -> Result<i32, TokenFoldError> {
    let agents = agent_config::detected(&std::env::current_dir()?, filter)?;
    if global.json {
        println!("{}", serde_json::json!({"agents": agents}));
    } else {
        for name in agents {
            println!("{name}");
        }
    }
    Ok(0)
}

fn cmd_init(
    global: &GlobalFlags,
    agent: String,
    dry_run: bool,
    output_hook: bool,
    options: InstallOptions,
) -> Result<i32, TokenFoldError> {
    use agent_config::Integration;
    let InstallOptions {
        one_million,
        tool_search,
        global_config,
        mcp,
        companion_mcp,
        route,
        hook,
    } = options;
    let mut change = Vec::new();
    if agent != "vscode-claude" && (one_million || tool_search.is_some()) {
        return Err(TokenFoldError::ConfigError(
            "init --1m and --tool-search require --agent vscode-claude".into(),
        ));
    }
    let integration = match agent.as_str() {
        "vscode-claude" => {
            if global_config || mcp || companion_mcp.is_some() || route || hook || output_hook {
                return Err(TokenFoldError::ConfigError(
                    "vscode-claude supports project routing only".into(),
                ));
            }
            if tool_search
                .as_deref()
                .is_some_and(|value| !launch::valid_tool_search(value))
            {
                return Err(TokenFoldError::ConfigError(
                    "--tool-search expects true, auto, auto:N (0-100), or false".into(),
                ));
            }
            let tool_search = tool_search
                .as_deref()
                .filter(|_| std::env::var_os("ENABLE_TOOL_SEARCH").is_none());
            change.push("+ env.ANTHROPIC_BASE_URL = http://127.0.0.1:8787");
            if one_million {
                change.push("+ env.ANTHROPIC_MODEL = sonnet[1m]");
            }
            if tool_search.is_some() {
                change.push("+ env.ENABLE_TOOL_SEARCH");
            }
            Integration::VscodeClaude {
                one_million,
                tool_search,
            }
        }
        "codex" if !output_hook => {
            if route && !global_config {
                return Err(TokenFoldError::ConfigError(
                    "Codex ignores project provider overrides; use launch codex or explicitly select --global --route".into()
                ));
            }
            let mcp = mcp || companion_mcp.is_some() || !(route || hook);
            if mcp {
                change.push("+ mcp_servers.tokenfold");
            }
            if route {
                change.push("+ openai_base_url = http://127.0.0.1:8787/v1");
            }
            if hook {
                change.push("+ hooks.SessionStart");
            }
            if companion_mcp.is_some() {
                change.push("+ mcp_servers.serena");
            }
            Integration::Codex {
                mcp,
                route,
                hook,
                companion: companion_mcp,
            }
        }
        "claude" | "claude-code" if !(global_config || route || hook) => {
            if output_hook {
                change.push("+ hooks.PostToolUse");
                Integration::ClaudeOutputHook
            } else {
                change.push("+ mcpServers.tokenfold");
                if companion_mcp.is_some() {
                    change.push("+ mcpServers.serena");
                }
                Integration::Mcp(companion_mcp)
            }
        }
        "codex" | "claude" | "claude-code" => {
            return Err(TokenFoldError::ConfigError(
                "unsupported integration options for this agent".into(),
            ));
        }
        _ => {
            let Some(host) = agent_config::host(&agent) else {
                return unsupported_agent(global, &agent, dry_run, false);
            };
            if (!mcp && agent != "grok-build")
                || global_config
                || output_hook
                || hook
                || route
                || companion_mcp.is_some()
            {
                return Err(TokenFoldError::ConfigError(
                    "this host requires project --mcp only".into(),
                ));
            }
            change.push(host.change());
            Integration::Host(host)
        }
    };
    let path = if global_config {
        agent_config::codex_global()?
    } else {
        integration.path(&std::env::current_dir()?)
    };
    let changed = agent_config::install(&path, integration, dry_run)?;
    if agent == "vscode-claude" {
        eprintln!(
            "Project route affects Claude Code in both VS Code and the CLI. Only use while a trusted Anthropic proxy owns 127.0.0.1:8787; uninit before stopping it."
        );
    }
    let message = if dry_run {
        format!("would configure tokenfold in {}", path.display())
    } else {
        format!("configured tokenfold in {}", path.display())
    };
    if global.json {
        println!(
            "{}",
            serde_json::json!({ "agent": agent, "supported": true, "dry_run": dry_run, "path": path, "message": message, "changes": if changed { &change[..] } else { &[] } })
        );
    } else {
        println!("{message}");
        if dry_run && changed {
            for item in change {
                println!("{item}");
            }
        }
    }
    Ok(0)
}

fn cmd_uninit(
    global: &GlobalFlags,
    agent: String,
    all: bool,
    output_hook: bool,
    global_config: bool,
) -> Result<i32, TokenFoldError> {
    use agent_config::Integration;
    let host = agent_config::host(&agent);
    if agent != "codex" && global_config
        || (matches!(agent.as_str(), "codex" | "vscode-claude") || host.is_some()) && output_hook
    {
        return Err(TokenFoldError::ConfigError(
            "unsupported integration options for this agent".into(),
        ));
    }
    if host.is_none()
        && !matches!(
            agent.as_str(),
            "claude" | "claude-code" | "codex" | "vscode-claude"
        )
    {
        return unsupported_agent(global, &agent, false, true);
    }
    let project = std::env::current_dir()?;
    let hook = Integration::ClaudeOutputHook;
    let codex = Integration::CODEX;
    let integration = if let Some(host) = host {
        Integration::Host(host)
    } else if agent == "vscode-claude" {
        Integration::VSCODE
    } else if agent == "codex" {
        codex
    } else if output_hook {
        hook
    } else {
        Integration::Mcp(None)
    };
    let path = if global_config {
        agent_config::codex_global()?
    } else {
        integration.path(&project)
    };
    let mut removed_paths = Vec::new();
    if all {
        for extra in [hook, codex, Integration::VSCODE]
            .into_iter()
            .chain(agent_config::HOSTS.iter().map(Integration::Host))
        {
            let extra_path = extra.path(&project);
            if agent_config::owns(&extra_path, extra)?
                && agent_config::uninstall(&extra_path, extra)?
            {
                removed_paths.push(extra_path);
            }
        }
    }
    if (!all || agent_config::owns(&path, integration)?)
        && agent_config::uninstall(&path, integration)?
    {
        removed_paths.push(path.clone());
    }
    let removed = !removed_paths.is_empty();
    let reported_path = removed_paths.last().unwrap_or(&path);
    let message = if removed {
        format!(
            "removed tokenfold from {}",
            removed_paths
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(" and ")
        )
    } else {
        format!("tokenfold was not configured in {}", path.display())
    };
    if global.json {
        println!(
            "{}",
            serde_json::json!({ "agent": agent, "supported": true, "removed": removed, "path": reported_path, "message": message })
        );
    } else {
        println!("{message}");
    }
    Ok(0)
}

fn unsupported_agent(
    global: &GlobalFlags,
    agent: &str,
    dry_run: bool,
    uninit: bool,
) -> Result<i32, TokenFoldError> {
    let message = if uninit {
        format!("agent '{agent}' is not a supported host; nothing to remove")
    } else {
        let names = agent_config::HOSTS
            .iter()
            .map(|h| h.id)
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "agent '{agent}' is not a supported host; supported: claude-code, codex, vscode-claude, {names}"
        )
    };
    if global.json {
        println!(
            "{}",
            serde_json::json!({ "agent": agent, "supported": false, "dry_run": dry_run, "message": message })
        );
    } else {
        eprintln!("{message}");
    }
    Ok(2)
}

fn cmd_dashboard(global: &GlobalFlags) -> Result<i32, TokenFoldError> {
    let urls: Vec<_> = proxy_discovery::discover()
        .into_iter()
        .filter(|proxy| proxy.dashboard)
        .map(|proxy| format!("http://{}/dashboard", proxy.bind))
        .collect();
    if global.json {
        println!("{}", json_pretty(&urls)?);
    } else if urls.is_empty() {
        if !global.quiet {
            eprintln!("No verified local dashboard found.");
        }
    } else {
        for url in urls {
            println!("{url}");
        }
    }
    Ok(0)
}

fn cmd_doctor(
    global: &GlobalFlags,
    agent: Option<String>,
    all: bool,
) -> Result<i32, TokenFoldError> {
    let tiktoken_available = TiktokenEstimator::o200k_base().is_ok();
    let (proxies, sessions) = proxy_discovery::discover_with_status();
    let (store_status, store_reason) = doctor_store::check(global.config.as_deref());
    let resolved = config::resolve(&CliOverrides::default(), global.config.as_deref());
    let config_path = resolved.as_ref().ok().and_then(|r| r.config_path.as_ref());
    let config_error = resolved.as_ref().err().map(ToString::to_string);

    // Additive RTK health. RTK is optional, so `missing` is a warning, never a failure.
    let rtk = rtk::doctor_probe();
    let agents: Vec<_> = if all {
        ["claude-code", "codex"]
            .into_iter()
            .map(|name| doctor_route::inspect(name, &proxies))
            .collect()
    } else {
        agent
            .iter()
            .map(|name| {
                let mut result = doctor_route::inspect(name, &proxies);
                // Preserve the original single-agent JSON contract.
                if name != "codex" {
                    result["path"] = serde_json::json!(
                        std::env::current_dir()
                            .ok()
                            .map(|dir| dir.join(".mcp.json").display().to_string())
                    );
                }
                result
            })
            .collect()
    };

    if global.json {
        // Project config is useful to display but cannot authorize probing files.
        let trusted = config::resolve_trusted(global.config.as_deref()).ok();
        let effective = trusted.as_ref();
        let store = effective.and_then(|config| {
            RetrievalStore::open(
                &config.retrieval_backend,
                "sha256",
                config.retrieval_store_path.clone(),
            )
            .ok()
        });
        let default_ledger = tokenfold_core::stats::LedgerStore::default_path();
        let ledger = effective.map_or(default_ledger.as_path(), |config| {
            config.analytics_ledger_path.as_path()
        });
        let local = tokenfold_adapters::checks::local(
            &tokenfold_core::paths::data_dir(),
            store.as_ref(),
            ledger,
            tiktoken_available,
        );
        let mut result = serde_json::json!({
            "estimator": { "tiktoken_available": tiktoken_available },
            "config_path": config_path.map(|p| p.display().to_string()),
            "config_error": config_error,
            "agent": if all {None} else {agents.first()},
            "sessions": sessions,
            "mcp_store": {"status":store_status,"reason":store_reason},
            "proxies": proxies,
            "local": local,
            "rtk": {
                "status": rtk.status,
                "path": rtk.path,
                "version": rtk.version,
                "compatible": rtk.compatible,
                "raw_capture": rtk.raw_capture,
                "notes": rtk.notes,
            },
        });
        if all {
            result["agents"] = agents.into();
        }
        println!("{result}");
    } else {
        println!("tokenfold doctor");
        println!(
            "  estimator: tiktoken {}",
            if tiktoken_available {
                "OK"
            } else {
                "UNAVAILABLE (falling back to heuristic)"
            }
        );
        match &config_path {
            Some(p) => println!("  config: {}", p.display()),
            None => println!("  config: none (using built-in defaults)"),
        }
        if let Some(e) = &config_error {
            println!("  config error: {e}");
        }
        if store_status == "mismatch" {
            println!(
                "  warning: separate stdio MCP and proxy retrieval stores differ ({store_reason}); use the same filesystem root or the proxy's HTTP MCP endpoint"
            );
        }
        if proxies.is_empty() {
            println!("  proxy: no verified local proxies");
        }
        for proxy in proxies {
            let version = if proxy.version_matches {
                "same version as CLI"
            } else {
                "different version from CLI"
            };
            println!("  proxy: {} ({:?}; {version})", proxy.bind, proxy.preset);
        }
        if !agents.is_empty() {
            println!(
                "  sessions: {} verified, {} stale, {} unverified",
                sessions["verified"], sessions["stale"], sessions["unverified"]
            );
            for status in agents {
                doctor_route::print(&status);
            }
        }
        match rtk.version {
            Some(v) => println!("  rtk: {} ({})", rtk.status, v),
            None => println!("  rtk: {} (optional)", rtk.status),
        }
        println!("  rtk raw-capture: {}", rtk.raw_capture);
        for note in &rtk.notes {
            println!("    - {note}");
        }
    }
    Ok(if config_error.is_some() { 5 } else { 0 })
}

fn cmd_features(global: &GlobalFlags, action: FeaturesAction) -> Result<i32, TokenFoldError> {
    let FeaturesAction::Status {
        fidelity,
        preset,
        target_tokens,
        require_target,
        prune,
        keep_ratio,
        preserve,
        encoding,
        retrieval_namespace,
    } = action;
    let overrides = overrides_for(
        global,
        preset,
        target_tokens,
        None,
        false,
        retrieval_namespace,
    );
    let resolved = config::resolve(&overrides, global.config.as_deref())?;
    let policy = build_policy(
        &resolved.effective,
        prune,
        keep_ratio,
        &preserve,
        false,
        encoding,
        None,
        global.representation,
        fidelity,
        require_target,
    )?;
    let snapshot = tokenfold_core::features::snapshot(&policy);
    if global.json {
        println!("{}", json_pretty(&snapshot)?);
    } else {
        println!("Feature digest: {}", snapshot.feature_digest);
        for feature in snapshot.features {
            let state = if feature.enabled { "on" } else { "off" };
            println!("{:<20} {state:<3} {:?}", feature.id, feature.reason);
        }
    }
    Ok(0)
}

/// `tokenfold retrieve <hash-or-marker-or-report-path>`.
fn cmd_retrieve(
    global: &GlobalFlags,
    reference: String,
    namespace_flag: Option<String>,
    retrieval_store: Option<PathBuf>,
    query: Option<String>,
    output: Option<PathBuf>,
) -> Result<i32, TokenFoldError> {
    let overrides = overrides_for(global, None, None, None, false, None);
    let resolved = config::resolve(&overrides, global.config.as_deref())?;
    let open_store = || {
        RetrievalStore::open(
            &resolved.effective.retrieval_backend,
            "sha256",
            retrieval_store
                .clone()
                .or_else(|| resolved.effective.retrieval_store_path.clone()),
        )
    };
    if reference == "-" {
        use std::io::Read;
        use tokenfold_core::retrieval_store::{MarkerKind, RetrievalOutcome, resolve_markers};
        if query.is_some() || resolved.project_retrieval_settings {
            return Err(TokenFoldError::ConfigError(
                "frame retrieval refuses --query and untrusted project retrieval settings".into(),
            ));
        }
        let cfg = &resolved.effective;
        let namespace = namespace_flag
            .as_deref()
            .unwrap_or(&cfg.retrieval_namespace);
        if !cfg.retrieval_authorized_namespaces.is_empty()
            && !cfg
                .retrieval_authorized_namespaces
                .iter()
                .any(|n| n == namespace)
        {
            return Err(TokenFoldError::ConfigError(
                "unauthorized frame namespace".into(),
            ));
        }
        let limit = tokenfold_core::sdk::MAX_RESTORE_BYTES;
        let mut frame = Vec::new();
        std::io::stdin()
            .lock()
            .take(limit as u64 + 1)
            .read_to_end(&mut frame)?;
        if frame.len() > limit {
            return Err(TokenFoldError::InvalidInput(
                "text frame exceeds restore limit".into(),
            ));
        }
        let store = open_store()?;
        match resolve_markers(
            &frame,
            Some(&store),
            namespace,
            &[namespace.to_owned()],
            Some(cfg.retrieval_max_restore_bytes.unwrap_or(limit).min(limit)),
        )? {
            RetrievalOutcome::Found(restored)
                if restored.kind == Some(MarkerKind::Text) && restored.marker_count > 0 =>
            {
                write_payload(output.as_deref(), &restored.bytes)?;
                return Ok(0);
            }
            _ => {
                eprintln!("tokenfold: cannot restore complete text frame");
                return Ok(8);
            }
        }
    }

    if reference == "gc" {
        if query.is_some() {
            return Err(TokenFoldError::InvalidInput(
                "retrieve gc does not accept --query".into(),
            ));
        }
        if namespace_flag.is_some() {
            return Err(TokenFoldError::InvalidInput(
                "retrieve gc operates on the whole store, not one namespace".into(),
            ));
        }
        if resolved.project_retrieval_settings {
            return Err(TokenFoldError::ConfigError(
                "retrieve gc refuses auto-discovered project retrieval settings; pass a trusted --config".into(),
            ));
        }
        let result = open_store()?.gc(resolved.effective.retrieval_max_store_bytes)?;
        let text = if global.json {
            format!("{}\n", json_pretty(&result)?)
        } else {
            format!(
                "Expired originals removed: {}\nEvicted originals: {}\nExpired originals protected by leases: {}\nEviction candidates skipped (protected): {}\n",
                result.expired_removed,
                result.evicted_removed,
                result.retained_protected,
                result.eviction_skipped_protected,
            )
        };
        write_payload(output.as_deref(), text.as_bytes())?;
        return Ok(0);
    }

    // A path to an existing `CompressionReport` JSON file: this pass's `RetrievalReport`
    // shape has no per-entry content hash, so there is nothing to recover from a report alone
    // (see `report.rs::RetrievalReport`) â€” say so clearly instead of guessing.
    let path = std::path::Path::new(&reference);
    if path.is_file() {
        let bytes = std::fs::read(path)?;
        return if serde_json::from_slice::<tokenfold_core::report::CompressionReport>(&bytes)
            .is_ok()
        {
            eprintln!(
                "{} is a CompressionReport, but this report has no storable hash in the \
                 current schema (RetrievalReport does not carry a per-entry content hash yet); \
                 retrieve by the original hash or `[tokenfold:retrieve ...]` marker instead",
                path.display()
            );
            Ok(8)
        } else {
            Err(TokenFoldError::InvalidInput(format!(
                "{} is not a valid CompressionReport JSON file",
                path.display()
            )))
        };
    }

    let parsed = tokenfold_core::retrieval_store::parse_retrieval_reference(&reference)?;
    let namespace = namespace_flag
        .or(parsed.namespace)
        .unwrap_or_else(|| resolved.effective.retrieval_namespace.clone());
    let hash = parsed.hash;
    let query = query.as_deref().map(RetrievalQuery::new).transpose()?;

    let store = open_store()?;

    match store
        .retrieve_with_metadata_authorized(
            &hash,
            &namespace,
            &resolved.effective.retrieval_authorized_namespaces,
            resolved.effective.retrieval_max_restore_bytes,
        )
        .filtered_by(query.as_ref())
    {
        tokenfold_core::retrieval_store::RetrievalOutcome::Found(entry) => {
            write_payload(output.as_deref(), &entry.bytes)?;
            if global.json {
                eprintln!(
                    "{}",
                    json_pretty(&serde_json::json!({
                        "status": "found",
                        "strategies": entry.strategies,
                    }))?
                );
            }
            Ok(0)
        }
        tokenfold_core::retrieval_store::RetrievalOutcome::Missing => {
            eprintln!("no stored original found for hash {hash} in namespace {namespace:?}");
            Ok(8)
        }
        tokenfold_core::retrieval_store::RetrievalOutcome::Expired => {
            eprintln!("stored original for hash {hash} in namespace {namespace:?} has expired");
            Ok(8)
        }
        // Same exit code as missing/expired (8) but a distinct message: telling an operator they
        // lack access is more useful than implying the entry is absent, and the message still
        // discloses nothing about whether the hash exists.
        tokenfold_core::retrieval_store::RetrievalOutcome::Unauthorized => {
            eprintln!(
                "not authorized to retrieve from namespace {namespace:?}; add it to \
                 [retrieval].authorized_namespaces to grant access"
            );
            Ok(8)
        }
        // Reports the size so the operator can decide whether to raise the budget deliberately,
        // rather than receiving a truncated row they might mistake for the original.
        tokenfold_core::retrieval_store::RetrievalOutcome::OverBudget { bytes, limit_bytes } => {
            eprintln!(
                "stored original for hash {hash} is {bytes} bytes, over the configured \
                 [retrieval].max_restore_bytes limit of {limit_bytes} bytes; it is not returned \
                 truncated -- raise the limit or lower the target budget to retrieve it whole"
            );
            Ok(8)
        }
    }
}

fn maintain_ledger(effective: &config::Effective) {
    if effective.analytics_enabled {
        let store =
            tokenfold_core::stats::LedgerStore::new(effective.analytics_ledger_path.clone());
        let _ = store.gc_if_due(effective.analytics_retention_days);
    }
}

/// Appends redacted ledger metadata for one successful compress/wrap run when
/// `[analytics].enabled` is true. Best-effort â€” a ledger write failure must never fail the
/// command it's recording, so errors are silently dropped here (the compression itself already
/// succeeded by the time this is called).
fn record_to_ledger(
    effective: &config::Effective,
    report: &tokenfold_core::report::CompressionReport,
    project_source: Option<&std::path::Path>,
    placeholder: &str,
) {
    if !effective.analytics_enabled {
        return;
    }
    let project_hash = Some(project_attribution(
        project_source,
        effective.analytics_hash_project_paths,
        placeholder,
    ));
    let request_id = tokenfold_core::stats::generate_request_id();
    let timestamp = tokenfold_core::stats::format_unix_timestamp(tokenfold_core::stats::now_unix());
    let record =
        tokenfold_core::stats::record_from_report(report, request_id, timestamp, project_hash);
    let store = tokenfold_core::stats::LedgerStore::new(effective.analytics_ledger_path.clone());
    let _ = store.append(&record);
}

/// Hashes a project/path attribution rather than storing it raw when `hash_project_paths` is
/// true (the default). There is no project-name flag anywhere else in this CLI yet, so the only
/// thing to attribute is the input file path (`compress <path>`), or a stable placeholder when
/// there is none (`stdin` for `compress -`, `wrap` for wrapped commands).
fn project_attribution(
    path: Option<&std::path::Path>,
    hash_project_paths: bool,
    placeholder: &str,
) -> String {
    match path {
        Some(p) => {
            let raw = p.to_string_lossy().to_string();
            if hash_project_paths {
                format!(
                    "sha256:{}",
                    tokenfold_core::retrieval_store::hex_sha256(raw.as_bytes())
                )
            } else {
                raw
            }
        }
        None => placeholder.to_string(),
    }
}

/// `tokenfold stats [report-glob...] [--json|--csv] [--scope] [--window]`. Aggregates
/// ad-hoc `CompressionReport` JSON files matched by `report_globs` plus the local ledger (when
/// `[analytics].enabled`), through the one shared `tokenfold_core::stats::aggregate` path.
fn cmd_stats(
    global: &GlobalFlags,
    report_globs: Vec<String>,
    csv: bool,
    scope: Option<String>,
    window: Option<String>,
    ledger_override: Option<PathBuf>,
    statusline: bool,
) -> Result<i32, TokenFoldError> {
    if statusline && global.json {
        return Err(TokenFoldError::InvalidInput(
            "--statusline cannot be combined with --json".into(),
        ));
    }
    let overrides = overrides_for(global, None, None, None, false, None);
    let resolved = config::resolve(&overrides, global.config.as_deref())?;

    let mut records = Vec::new();
    let mut retrieval_markers = 0usize;
    for pattern in &report_globs {
        for path in stats_cmd::expand_glob(pattern)? {
            let (record, markers) = stats_cmd::record_from_report_file(&path)?;
            retrieval_markers += markers;
            records.push(record);
        }
    }

    if resolved.effective.analytics_enabled {
        let ledger_path = ledger_override
            .clone()
            .unwrap_or(resolved.effective.analytics_ledger_path.clone());
        let store = tokenfold_core::stats::LedgerStore::new(ledger_path);
        records.extend(store.read_all()?);
    }

    if statusline {
        records.retain(|row| row.surface == "proxy");
        if !resolved.effective.analytics_enabled {
            println!("Tokenfold: analytics off");
        } else if records.is_empty() {
            println!("Tokenfold: no proxy data");
        } else {
            let exact = records.iter().all(|r| r.estimator_is_exact == Some(true));
            let prefix = if exact { "" } else { "~" };
            let saved = tokenfold_core::stats::aggregate(&records).saved_tokens;
            println!("Tokenfold proxy: {prefix}{saved} tokens saved");
        }
        return Ok(0);
    }

    let mut summary = tokenfold_core::stats::aggregate(&records);
    summary.scope = scope.unwrap_or_else(|| "project".to_string());
    summary.window = window.unwrap_or_else(|| "all".to_string());
    // ponytail: real per-request retrieval hit/miss/expiry data doesn't exist yet (see
    // `tokenfold_core::stats` module doc) â€” only the store-time marker count, summed here
    // straight from each ad-hoc report file's own `CompressionReport.retrieval`.
    summary.retrieval.markers = retrieval_markers;

    stats_cmd::print_summary(&summary, global.json, csv)?;
    Ok(0)
}

// None selects the current UTC day. Capture the clock once for filtering and the window label.
fn recent_ledger(
    global: &GlobalFlags,
    since: Option<&str>,
) -> Result<(Vec<tokenfold_core::stats::LedgerRecord>, String), TokenFoldError> {
    use tokenfold_core::stats::{
        LedgerStore, filter_since, filter_today, now_unix, parse_duration_secs,
    };

    let overrides = overrides_for(global, None, None, None, false, None);
    let resolved = config::resolve(&overrides, global.config.as_deref())?;
    let seconds = since.map(parse_duration_secs).transpose()?;
    let all = if resolved.effective.analytics_enabled {
        LedgerStore::new(resolved.effective.analytics_ledger_path).read_all()?
    } else {
        Vec::new()
    };
    let now = now_unix();
    Ok(match since.zip(seconds) {
        Some((label, secs)) => (filter_since(&all, now, secs), label.to_owned()),
        None => (filter_today(&all, now), format!("{}s", now % 86_400)),
    })
}

fn cmd_gain_groups(
    global: &GlobalFlags,
    since: Option<&str>,
    dimension: tokenfold_core::stats::Breakdown,
) -> Result<i32, TokenFoldError> {
    let (records, _) = recent_ledger(global, since)?;
    let groups = tokenfold_core::stats::breakdown(&records, dimension);
    if global.json {
        println!("{}", json_pretty(&groups)?);
    } else if groups.is_empty() {
        println!("No requests in this window.");
    } else {
        for group in groups {
            println!(
                "{}: requests: {}  tokens: {} -> {} (saved {})",
                group.label,
                group.requests,
                group.raw_tokens,
                group.compressed_tokens,
                group.saved_tokens
            );
        }
    }
    Ok(0)
}

fn cmd_perf(global: &GlobalFlags, since: &str) -> Result<i32, TokenFoldError> {
    let perf = tokenfold_core::stats::performance(&recent_ledger(global, Some(since))?.0);
    if global.json {
        println!("{}", json_pretty(&perf)?);
    } else {
        for (label, timing) in [
            ("Transform", perf.transform_ms),
            ("Upstream TTFB", perf.upstream_ttfb_ms),
            ("Total", perf.total_ms),
        ] {
            if timing.samples == 0 {
                println!("{label}: unavailable");
            } else {
                println!(
                    "{label}: p50 {:.3} ms, p95 {:.3} ms (n={})",
                    timing.p50_ms, timing.p95_ms, timing.samples
                );
            }
        }
    }
    Ok(0)
}

fn cmd_daily_gain(global: &GlobalFlags, since: Option<&str>) -> Result<i32, TokenFoldError> {
    if global.json {
        return Err(TokenFoldError::InvalidInput(
            "--json cannot be combined with --series".into(),
        ));
    }
    let days = tokenfold_core::stats::bucket(&recent_ledger(global, since)?.0);
    println!("date,requests,raw_tokens,compressed_tokens,saved_tokens");
    for day in days {
        println!(
            "{},{},{},{},{}",
            day.date, day.requests, day.raw_tokens, day.compressed_tokens, day.saved_tokens
        );
    }
    Ok(0)
}

/// `tokenfold gain [--scope project|user] [--since 30d] [--json|--csv]`. Summarizes
/// realized token savings from the local ledger over a recency window.
fn cmd_gain(
    global: &GlobalFlags,
    scope: Option<String>,
    since: Option<&str>,
    csv: bool,
    html: bool,
    markdown: bool,
    merge: &[PathBuf],
) -> Result<i32, TokenFoldError> {
    if global.json && (html || markdown) {
        return Err(TokenFoldError::InvalidInput(
            "--json cannot be combined with --html or --markdown".into(),
        ));
    }
    let print = |summary: &_| {
        if html || markdown {
            stats_cmd::print_static_gain(summary, html)
        } else {
            stats_cmd::print_summary(summary, global.json, csv)
        }
    };
    if !merge.is_empty() {
        let summary = tokenfold_core::stats::merge_gain_snapshots(
            merge,
            scope.as_deref().unwrap_or("project"),
            since.unwrap_or("30d"),
            tokenfold_core::stats::now_unix(),
        )?;
        print(&summary)?;
        return Ok(0);
    }
    let (records, since_arg) = recent_ledger(global, since)?;
    let mut summary = tokenfold_core::stats::aggregate(&records);
    // `scope` is a framing label only: there is no multi-project/user attribution registry to
    // filter by yet, only per-record project hashes (see module doc).
    summary.scope = scope.unwrap_or_else(|| "project".to_string());
    summary.window = since_arg;

    print(&summary)?;
    Ok(0)
}

fn cmd_gain_reset(global: &GlobalFlags) -> Result<i32, TokenFoldError> {
    let ledger = config::resolve_ledger_reset_path(global.config.as_deref())?;
    let store = tokenfold_core::stats::LedgerStore::new(ledger);
    let removed = store.reset()?;
    if global.json {
        println!(
            "{}",
            serde_json::json!({"reset": true, "removed_records": removed})
        );
    } else {
        println!("Ledger records removed: {removed}");
    }
    Ok(0)
}

/// `tokenfold session [--recent N] [--json]`. Host-session command-wrapping coverage:
/// total/wrapped/raw commands, bypasses, and `coverage_pct`.
fn cmd_session(global: &GlobalFlags, recent: Option<usize>) -> Result<i32, TokenFoldError> {
    let overrides = overrides_for(global, None, None, None, false, None);
    let resolved = config::resolve(&overrides, global.config.as_deref())?;

    let records = if resolved.effective.analytics_enabled {
        let store =
            tokenfold_core::stats::LedgerStore::new(resolved.effective.analytics_ledger_path);
        store.read_all()?
    } else {
        Vec::new()
    };

    let mut summary = tokenfold_core::stats::aggregate(&records);
    summary.scope = "session".to_string();
    summary.window = "all".to_string();
    if let Some(n) = recent {
        summary.recent_requests.truncate(n);
    }

    stats_cmd::print_summary(&summary, global.json, false)?;
    Ok(0)
}

/// `tokenfold filters list|verify|trust`.
fn cmd_filters(global: &GlobalFlags, action: FiltersAction) -> Result<i32, TokenFoldError> {
    let overrides = overrides_for(global, None, None, None, false, None);
    let resolved = config::resolve(&overrides, global.config.as_deref())?;
    match action {
        FiltersAction::List => cmd_filters_list(global, &resolved.effective),
        FiltersAction::Verify { require_all } => {
            cmd_filters_verify(global, &resolved.effective, require_all)
        }
        FiltersAction::Trust { path } => cmd_filters_trust(global, &resolved.effective, &path),
    }
}

/// Every discovered filter across all three tiers, alongside whether it's currently trusted. A
/// project/user pack file that's missing is silently absent from the list; one that exists but
/// fails to parse is still listed, with its parse error, so `list` doubles as a quick diagnostic.
fn discovered_filter_rows(effective: &config::Effective) -> Vec<serde_json::Value> {
    use tokenfold_core::filters::{self, FilterTier};

    let trust_store = filters::TrustStore::load(&effective.filters_trust_store_path);
    let mut rows = Vec::new();

    let tiers: [(FilterTier, &std::path::Path, bool); 2] = [
        (
            FilterTier::Project,
            effective.filters_project_filters_path.as_path(),
            effective.filters_trust_project_filters,
        ),
        (
            FilterTier::User,
            effective.filters_user_filters_path.as_path(),
            false,
        ),
    ];

    for (tier, path, bypass_trust) in tiers {
        if !path.is_file() {
            continue;
        }
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        match filters::FilterPack::parse(&String::from_utf8_lossy(&bytes)) {
            Ok(pack) => {
                let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
                let trusted = bypass_trust
                    || trust_store.is_trusted(&canonical, &bytes, &pack.schema_version);
                for filter in &pack.filters {
                    rows.push(serde_json::json!({
                        "tier": tier.as_str(),
                        "pack_id": pack.pack.id,
                        "pack_version": pack.pack.version,
                        "filter_id": filter.id,
                        "filter_version": filter.version,
                        "match_command": filter.match_command,
                        "path": path.display().to_string(),
                        "trusted": trusted,
                    }));
                }
            }
            Err(e) => {
                rows.push(serde_json::json!({
                    "tier": tier.as_str(),
                    "path": path.display().to_string(),
                    "error": e.to_string(),
                }));
            }
        }
    }

    for pack in filters::built_in_packs() {
        for filter in &pack.filters {
            rows.push(serde_json::json!({
                "tier": FilterTier::BuiltIn.as_str(),
                "pack_id": pack.pack.id,
                "pack_version": pack.pack.version,
                "filter_id": filter.id,
                "filter_version": filter.version,
                "match_command": filter.match_command,
                "path": serde_json::Value::Null,
                "trusted": true,
            }));
        }
    }

    rows
}

fn cmd_filters_list(
    global: &GlobalFlags,
    effective: &config::Effective,
) -> Result<i32, TokenFoldError> {
    let rows = discovered_filter_rows(effective);

    if global.json {
        println!("{}", json_pretty(&rows)?);
        return Ok(0);
    }

    println!(
        "{:<10} {:<16} {:<24} {:<8} MATCH_COMMAND",
        "TIER", "PACK", "FILTER", "TRUSTED"
    );
    for row in &rows {
        if let Some(err) = row.get("error").and_then(|v| v.as_str()) {
            println!(
                "{:<10} parse error at {}: {err}",
                row["tier"].as_str().unwrap_or("?"),
                row["path"].as_str().unwrap_or("?"),
            );
            continue;
        }
        let match_command = row["match_command"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        println!(
            "{:<10} {:<16} {:<24} {:<8} {match_command}",
            row["tier"].as_str().unwrap_or("?"),
            row["pack_id"].as_str().unwrap_or("?"),
            row["filter_id"].as_str().unwrap_or("?"),
            row["trusted"].as_bool().unwrap_or(false),
        );
    }
    Ok(0)
}

/// Validates schema + regex safety + inline fixtures for every discovered filter pack
/// (built-in, project, user â€” regardless of trust: `verify` is the pre-trust CI check, not a
/// report on what's currently applied). `--require-all` is the CI contract: any
/// failure becomes a non-zero exit; without it, failures are still
/// reported but the command exits `0`.
fn cmd_filters_verify(
    global: &GlobalFlags,
    effective: &config::Effective,
    require_all: bool,
) -> Result<i32, TokenFoldError> {
    use tokenfold_core::filters::{self, FilterTier};

    let mut packs: Vec<(
        FilterTier,
        Option<PathBuf>,
        Result<filters::FilterPack, TokenFoldError>,
    )> = Vec::new();

    for (tier, path) in [
        (FilterTier::Project, &effective.filters_project_filters_path),
        (FilterTier::User, &effective.filters_user_filters_path),
    ] {
        if path.is_file() {
            packs.push((tier, Some(path.clone()), filters::parse_pack_file(path)));
        }
    }
    for pack in filters::built_in_packs() {
        packs.push((FilterTier::BuiltIn, None, Ok(pack.clone())));
    }

    let mut any_failed = false;
    let mut results = Vec::new();

    for (tier, path, parsed) in packs {
        let pack = match parsed {
            Ok(pack) => pack,
            Err(e) => {
                any_failed = true;
                results.push(serde_json::json!({
                    "tier": tier.as_str(),
                    "path": path.as_ref().map(|p| p.display().to_string()),
                    "ok": false,
                    "error": e.to_string(),
                }));
                continue;
            }
        };
        if let Err(e) = pack.validate() {
            any_failed = true;
            results.push(serde_json::json!({
                "tier": tier.as_str(),
                "pack_id": pack.pack.id,
                "ok": false,
                "error": e.to_string(),
            }));
            continue;
        }
        let fixture_checks = pack.run_fixtures()?;
        let pack_ok = fixture_checks.iter().all(|c| c.passed());
        any_failed |= !pack_ok;
        results.push(serde_json::json!({
            "tier": tier.as_str(),
            "pack_id": pack.pack.id,
            "pack_version": pack.pack.version,
            "ok": pack_ok,
            "fixtures": fixture_checks.iter().map(|c| serde_json::json!({
                "filter_id": c.filter_id,
                "fixture": c.fixture_name,
                "output_matches": c.output_matches,
                "expected_token_delta": c.expected_token_delta,
                "actual_token_delta": c.actual_token_delta,
                "passed": c.passed(),
            })).collect::<Vec<_>>(),
        }));
    }

    if global.json {
        println!("{}", json_pretty(&results)?);
    } else {
        for r in &results {
            println!("{}", json_compact(r)?);
        }
        println!(
            "{}",
            if any_failed {
                "FAIL: one or more filters failed verification"
            } else {
                "OK: all filters passed verification"
            }
        );
    }

    Ok(if require_all && any_failed { 1 } else { 0 })
}

/// Records `path`'s canonical form + current SHA-256 + `schema_version` into the trust store.
/// Refuses to trust a pack that doesn't even parse/validate â€” an explicit `trust` action should
/// never mark a malformed filter as safe to run.
fn cmd_filters_trust(
    global: &GlobalFlags,
    effective: &config::Effective,
    path: &Path,
) -> Result<i32, TokenFoldError> {
    use tokenfold_core::filters;

    let canonical = std::fs::canonicalize(path).map_err(|e| {
        TokenFoldError::InvalidInput(format!("failed to canonicalize {}: {e}", path.display()))
    })?;
    let bytes = std::fs::read(&canonical)?;
    let pack = filters::FilterPack::parse(&String::from_utf8_lossy(&bytes))?;
    pack.validate()?;

    let mut store = filters::TrustStore::load(&effective.filters_trust_store_path);
    store.trust(&canonical, &bytes, &pack.schema_version);
    store.save(&effective.filters_trust_store_path)?;

    if global.json {
        println!(
            "{}",
            serde_json::json!({
                "trusted": true,
                "path": canonical.display().to_string(),
                "schema_version": pack.schema_version,
                "pack_id": pack.pack.id,
                "pack_version": pack.pack.version,
            })
        );
    } else {
        println!(
            "trusted {} (pack {} v{})",
            canonical.display(),
            pack.pack.id,
            pack.pack.version
        );
    }
    Ok(0)
}
