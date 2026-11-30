mod ast;
mod compat;
mod doctor;
mod guardrails_init;
mod lsp;
mod csharp;
mod drift;
mod event_scaffold;
mod impact;
mod report;
mod scan;
mod agents;
mod bench;
mod hook;
mod plan;
mod rules;
mod verify;
mod docs_provider;
mod generator;
mod manifest;
mod mcp;
mod module_adapter;
mod module_manager;
mod module_wiring;
mod schema;
mod template;
mod topology;
mod upcaster;
mod validator;
mod worker;

use anyhow::Result;
use clap::{Parser, Subcommand};
use generator::Generator;
use manifest::ProjectManifest;
use mcp::McpServer;
use module_adapter::{print_catalog, AdoptMode, ModuleAdapter, ModuleAdoptOptions};
use module_manager::ModuleManager;
use std::path::{Path, PathBuf};
use template::TemplateManager;
use validator::{check_schemas, validate_schemas};
use worker::{WorkerKind, WorkerManager};

#[derive(Parser)]
#[command(name = "clrinf")]
#[command(author = "clrinf Team")]
#[command(version)]
#[command(about = "Polyglot contracts and template catalog (Rust, C#, TypeScript, Elixir)", long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Validate JSON schemas against Draft 2020-12
    Validate {
        /// Directory containing JSON schemas
        #[arg(short, long, default_value = "./tools/clrinf-codegen/schemas")]
        schema_dir: PathBuf,
    },
    /// Generate idiomatic types and models for target languages
    Generate {
        /// Directory containing JSON schemas
        #[arg(short, long, default_value = "./tools/clrinf-codegen/schemas")]
        schema_dir: PathBuf,

        /// Directory containing Tera templates
        #[arg(short, long, default_value = "./tools/clrinf-codegen/templates")]
        templates_dir: PathBuf,

        /// Target programming language (rust, csharp, typescript)
        #[arg(short, long)]
        lang: Option<String>,

        /// Output directory for generated code
        #[arg(short, long)]
        output: PathBuf,
    },
    /// Generate legacy adapter sketches (review required; handlers fail until implemented)
    GenerateSlice {
        /// Schema file or directory containing schemas
        #[arg(short, long, default_value = "./tools/clrinf-codegen/schemas")]
        schema: PathBuf,

        /// Target language stack: 'csharp', 'rust', or 'all'
        #[arg(short, long, default_value = "all")]
        lang: String,

        /// Directory containing Tera templates
        #[arg(short, long, default_value = "./tools/clrinf-codegen/templates")]
        templates_dir: PathBuf,

        /// Output root directory for generated CQRS slice
        #[arg(short, long, default_value = "./generated-slices")]
        output: PathBuf,
    },
    /// Generate event upcasters (v1 -> v2) for Rust, C# and TypeScript
    GenerateUpcasters {
        /// Directory containing YAML upcaster definitions
        #[arg(short, long, default_value = "./tools/clrinf-codegen/schemas")]
        schema_dir: PathBuf,

        /// Target language ('rust', 'csharp', 'typescript' or 'all')
        #[arg(short, long, default_value = "all")]
        lang: String,

        /// Directory containing Tera templates
        #[arg(short, long, default_value = "./tools/clrinf-codegen/templates")]
        templates_dir: PathBuf,

        /// Output directory for upcasters
        #[arg(short, long, default_value = "./generated-upcasters")]
        output: PathBuf,
    },
    /// Generate CloudEvent publisher envelopes and subscriber shells with idempotency enforcement
    GeneratePubsub {
        /// Directory containing JSON schemas
        #[arg(short, long, default_value = "./tools/clrinf-codegen/schemas")]
        schema_dir: PathBuf,

        /// Directory containing Tera templates
        #[arg(short, long, default_value = "./tools/clrinf-codegen/templates")]
        templates_dir: PathBuf,

        /// Target language ('rust', 'csharp', 'typescript', or 'all')
        #[arg(short, long, default_value = "all")]
        lang: String,

        /// Output directory for generated pub/sub code
        #[arg(short, long, default_value = "./generated-pubsub")]
        output: PathBuf,
    },
    /// Generate all declared modules, entities, and security from manifest (clrinf.toml or codegen.toml)
    #[command(alias = "fullstack")]
    GenerateAll {
        /// Path to configuration file (defaults to codegen.toml or clrinf.toml in directory)
        #[arg(short, long)]
        config: Option<PathBuf>,

        /// Directory containing Tera templates
        #[arg(long, default_value = "./templates")]
        templates_dir: PathBuf,

        /// Target project directory (defaults to current directory)
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Validate cross-service pub/sub topology, dead events, and evolution chains
    #[command(subcommand)]
    Topology(TopologyCommands),
    /// Event-first scaffolding: register a service as publisher/subscriber and regenerate shells
    #[command(subcommand)]
    Event(EventCommands),
    /// Check schema validity, unique identities and supported code generation constructs
    Check {
        /// Directory containing JSON schemas
        #[arg(short, long, default_value = "./tools/clrinf-codegen/schemas")]
        schema_dir: PathBuf,
    },
    /// Manage and scaffold manifest-described application templates
    #[command(subcommand)]
    Template(TemplateCommands),
    /// Create a new project (scaffold natively or from template)
    New {
        /// Project directory name to create
        name: String,

        /// Target language ('csharp', 'rust', 'typescript', etc.)
        #[arg(short, long)]
        lang: Option<String>,

        /// Template name (see 'template list')
        #[arg(short, long)]
        template: Option<String>,

        /// Architecture style for C# ('flat', 'layered', 'clean-cqrs')
        #[arg(long, default_value = "clean-cqrs")]
        arch: String,

        /// Programming paradigm for C# ('fp' or 'oop')
        #[arg(long, default_value = "fp")]
        paradigm: String,

        /// Dispatcher framework ('native', 'mediatr', 'mediatornet')
        #[arg(long, default_value = "native")]
        dispatcher: String,

        /// Code generation pattern ('flat', 'aot', 'separated', 'basic')
        #[arg(long, default_value = "flat")]
        pattern: String,

        /// Directory containing templates
        #[arg(long, default_value = "./templates")]
        templates_dir: PathBuf,
    },
    /// Inspect and manage federated language workers (C#, Rust, TypeScript, Elixir)
    #[command(subcommand)]
    Worker(WorkerCommands),
    /// Run architectural linters across language workers (Roslyn, Syn, TS AST, Elixir AST)
    Lint {
        /// Target language: 'csharp', 'rust', 'typescript', 'elixir', or 'all'
        #[arg(short, long, default_value = "all")]
        lang: String,

        /// Optional file or directory path to scan
        #[arg(short, long)]
        path: Option<PathBuf>,
    },
    /// Eject one AOT CRUD operation into physical handler/endpoint files (C# or Rust worker)
    Eject {
        /// Entity name
        entity: String,

        /// Operation: Create, Update, Delete, GetById or GetList
        #[arg(short, long)]
        operation: String,

        /// Project or solution path
        #[arg(short, long)]
        project: Option<PathBuf>,

        /// Optional language worker override ('csharp' or 'rust'; auto-detected when omitted)
        #[arg(long)]
        lang: Option<String>,

        /// Emit machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Show entity -> generated/ejected CRUD operations and lifecycle hooks (C# or Rust worker)
    CrudMap {
        /// Project or source directory (defaults to current directory)
        #[arg(default_value = ".")]
        path: PathBuf,

        /// Optional language worker override ('csharp' or 'rust'; auto-detected when omitted)
        #[arg(long)]
        lang: Option<String>,

        /// Emit machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Manage business rules across language workers
    #[command(subcommand)]
    Rule(RuleCommands),
    /// Scaffold idiomatic application components (e.g. Elixir OTP)
    #[command(subcommand)]
    Scaffold(ScaffoldCommands),
    /// Initialize a clrinf project manifest (clrinf.toml) in the current or target directory
    Init {
        /// Target directory (defaults to current directory)
        #[arg(short, long, default_value = ".")]
        path: PathBuf,

        /// Project name (defaults to detected project name or directory name)
        #[arg(short, long)]
        name: Option<String>,

        /// Target language (defaults to auto-detection from Cargo.toml, package.json, mix.exs, or .csproj)
        #[arg(short, long)]
        lang: Option<String>,

        /// Architecture style
        #[arg(short, long, default_value = "clean-cqrs")]
        arch: String,

        /// Configuration profile: 'minimal' (pure domain, zero concerns), 'standard' (logging + transaction), or 'full' (all 7 concerns enabled)
        #[arg(long, default_value = "standard")]
        profile: String,

        /// Dispatcher framework: 'native', 'mediatr', or 'mediatornet'
        #[arg(long, default_value = "native")]
        dispatcher: String,

        /// Code generation pattern: 'flat', 'aot', 'separated', or 'basic'
        #[arg(long, default_value = "flat")]
        pattern: String,

        /// Configure brownfield AI architecture & event guardrails (clrinf.rules.toml, agents sync, hooks)
        #[arg(long)]
        guardrails: bool,

        /// Agent hooks to install when --guardrails is set ('claude', 'cursor', 'antigravity', 'git', 'all', 'none')
        #[arg(long, default_value = "all")]
        agent: String,

        /// Also generate .github/workflows/clrinf-guardrails.yml when --guardrails is set
        #[arg(long)]
        ci: bool,

        /// Overwrite existing clrinf.rules.toml / CI workflow / foreign git hook when --guardrails is set
        #[arg(long)]
        force: bool,
    },
    /// Manage cross-cutting concern modules
    #[command(subcommand)]
    Module(ModuleCommands),
    /// Adopt and transplant a module into an existing project (alias for 'clrinf module adopt')
    Adopt {
        /// Module name to adopt (e.g. deals, contacts, activities, caching, authz, crm)
        module: String,

        /// Target project file (.csproj, Cargo.toml, package.json) or directory
        #[arg(long)]
        to_project: PathBuf,

        /// Target sub-directory inside project (e.g. src/Features/Sales)
        #[arg(long)]
        target_dir: Option<PathBuf>,

        /// Adoption mode: 'raw' (zero-dependency pure code) or 'wired' (auto-hooked into module tree/DI)
        #[arg(long, default_value = "raw")]
        mode: String,

        /// Optional alias name for the module (e.g. 'Sales' for 'deals')
        #[arg(long = "as")]
        r#as: Option<String>,

        /// Optional source project path to copy module from
        #[arg(long)]
        source_project: Option<PathBuf>,
    },
    /// List all built-in official modules available for adoption (alias for 'clrinf module catalog')
    Catalog,
    /// Add domain modules or entities via language worker
    #[command(subcommand)]
    Add(AddCommands),
    /// Show current project status from clrinf.toml
    Status {
        /// Project directory (defaults to current directory)
        #[arg(short, long, default_value = ".")]
        path: PathBuf,
    },
    /// Show language-specific architectural guides and rules for LLM context optimization
    Docs {
        /// Target language: 'csharp', 'rust', 'typescript', 'elixir', 'cedar', 'cli', or 'all'
        #[arg(short, long)]
        lang: Option<String>,

        /// Optional project directory or file to auto-detect language from (.csproj, Cargo.toml, package.json, mix.exs)
        #[arg(short, long)]
        project: Option<PathBuf>,
    },
    /// Start Model Context Protocol (MCP) JSON-RPC 2.0 stdio server
    Mcp {
        /// Tool profile: full (default), events, or lean. Falls back to CLRINF_MCP_PROFILE, then clrinf.rules.toml [mcp]
        #[arg(long)]
        profile: Option<String>,
    },
    /// Install or run agent hooks that verify architecture after every edit
    #[command(subcommand)]
    Hook(HookCommands),
    /// Verify topology, code-vs-contract drift and dependency rules (clrinf.rules.toml)
    Verify {
        /// Project root
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Only verify files changed relative to git HEAD (plus untracked)
        #[arg(long)]
        changed: bool,
        /// Emit machine-readable JSON (shorthand for --format json)
        #[arg(long)]
        json: bool,
        /// Output format: text (default), json, or sarif
        #[arg(long, value_parser = ["text", "json", "sarif"])]
        format: Option<String>,
        /// Optional file path to write the formatted output (e.g. clrinf.sarif)
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Diagnose clrinf guardrails, hooks, agent sync, schemas, and worker health
    Doctor {
        /// Project root
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Emit machine-readable JSON
        #[arg(long)]
        json: bool,
        /// Automatically sync stale agent instructions and install missing hooks
        #[arg(long)]
        fix: bool,
    },
    /// Start a Language Server Protocol (LSP) stdio server for live editor diagnostics
    Lsp {
        /// Default workspace root when the editor does not pass rootUri
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Measure context cost (tokens) with and without clrinf's targeted slice
    #[command(subcommand)]
    Bench(BenchCommands),
    /// Fill-in-the-blanks plan for an event change (what is left for the agent to implement)
    Plan {
        /// Event type declared by x-event-type
        event_type: String,
        #[arg(long)]
        service: String,
        /// 'subscriber' or 'publisher'
        #[arg(long, default_value = "subscriber")]
        role: String,
        #[arg(short, long)]
        schema_dir: Option<PathBuf>,
        /// Source roots to scan (default: project root)
        #[arg(long = "src")]
        src: Vec<PathBuf>,
        /// Register the service in the schema now instead of previewing
        #[arg(long)]
        apply: bool,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Keep AGENTS.md / CLAUDE.md / GEMINI.md / Cursor rules in sync with clrinf.rules.toml
    #[command(subcommand)]
    Agents(AgentsCommands),
}

#[derive(Subcommand)]
enum TopologyCommands {
    /// Check for dead events, orphan subscribers, and version gap upcaster chains
    Check {
        /// Directory containing JSON schemas
        #[arg(short, long, default_value = "./tools/clrinf-codegen/schemas")]
        schema_dir: PathBuf,

        /// Directory containing YAML upcaster definitions
        #[arg(short, long, default_value = "./tools/clrinf-codegen/schemas")]
        upcasters_dir: PathBuf,

        /// Render ASCII dependency topology graph
        #[arg(long, default_value_t = true)]
        ascii: bool,
    },
    /// Detect drift between declared topology (schemas) and what service source code actually does
    Drift {
        /// Directory containing JSON schemas
        #[arg(short, long, default_value = "./tools/clrinf-codegen/schemas")]
        schema_dir: PathBuf,

        /// Service source mapping as NAME=PATH (repeatable)
        #[arg(long = "service", required = true)]
        services: Vec<String>,

        /// Emit machine-readable JSON instead of text
        #[arg(long)]
        json: bool,
    },
    /// Show which services, versions and source files are affected by changing an event
    Impact {
        /// Event type (e.g. billing.invoice.issued.v1) or schema title
        event: String,

        /// Directory containing JSON schemas
        #[arg(short, long, default_value = "./tools/clrinf-codegen/schemas")]
        schema_dir: PathBuf,

        /// Source roots to scan for affected files (repeatable)
        #[arg(long = "src")]
        src: Vec<PathBuf>,

        /// Emit machine-readable JSON instead of text
        #[arg(long)]
        json: bool,
    },
    /// Produce a PR-friendly topology change report comparing a base schema set to the current one
    Report {
        /// Current (head) schema directory
        #[arg(short, long, default_value = "./tools/clrinf-codegen/schemas")]
        schema_dir: PathBuf,

        /// Base schema directory to compare against
        #[arg(long, conflicts_with = "base_ref")]
        base_dir: Option<PathBuf>,

        /// Git ref (branch, tag, commit) whose schema directory is the baseline
        #[arg(long)]
        base_ref: Option<String>,

        /// Directory containing YAML upcaster definitions
        #[arg(short, long, default_value = "./tools/clrinf-codegen/schemas")]
        upcasters_dir: PathBuf,

        /// Output format: markdown or json
        #[arg(long, default_value = "markdown")]
        format: String,

        /// Exit non-zero when the diff contains breaking or error-level changes
        #[arg(long)]
        fail_on_breaking: bool,
    },
}

#[derive(Subcommand)]
enum HookCommands {
    /// Install the hook (claude: PostToolUse after Write/Edit; git: pre-commit running `verify --changed`)
    Install {
        /// 'claude', 'cursor', 'antigravity', 'git' or 'all'
        #[arg(long, default_value = "claude")]
        agent: String,
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Executable name written into the hook (antigravity resolves it to an absolute path)
        #[arg(long, default_value = "clrinf")]
        command: String,
        /// Replace an existing foreign git pre-commit hook
        #[arg(long)]
        force: bool,
    },
    /// Remove hooks installed by clrinf
    Uninstall {
        #[arg(long, default_value = "all")]
        agent: String,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Hook entry point: reads the agent tool payload on stdin (exit code 2 feeds violations back to the agent)
    Run {
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Feedback dialect: claude (stderr+exit 2), cursor (additional_context JSON), antigravity (decision JSON)
        #[arg(long, default_value = "claude")]
        format: String,
    },
}

#[derive(Subcommand)]
enum BenchCommands {
    /// Context-cost benchmark for an event change plus fixed MCP tool-schema cost per profile
    Context {
        /// Event type or schema title
        event: String,
        #[arg(short, long)]
        schema_dir: Option<PathBuf>,
        /// Source roots to scan (default: project root)
        #[arg(long = "src")]
        src: Vec<PathBuf>,
        #[arg(long, default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum AgentsCommands {
    /// Write/refresh the managed clrinf block in agent instruction files
    Sync {
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// Do not write; exit non-zero when files are out of date (CI)
        #[arg(long)]
        check: bool,
    },
}

#[derive(Subcommand)]
enum EventCommands {
    /// Register SERVICE as a subscriber of EVENT_TYPE and regenerate subscriber shells
    Subscribe {
        /// Event type declared by x-event-type
        event_type: String,
        #[arg(long)]
        service: String,
        #[arg(short, long, default_value = "./tools/clrinf-codegen/schemas")]
        schema_dir: PathBuf,
        #[arg(short, long, default_value = "./tools/clrinf-codegen/templates")]
        templates_dir: PathBuf,
        /// Target language ('rust', 'csharp', 'typescript', or 'all')
        #[arg(short, long, default_value = "all")]
        lang: String,
        #[arg(short, long, default_value = "./generated-pubsub")]
        output: PathBuf,
        /// Only update the schema declaration; skip code generation
        #[arg(long)]
        no_generate: bool,
    },
    /// Register SERVICE as a publisher of EVENT_TYPE and regenerate publisher shells
    Publish {
        event_type: String,
        #[arg(long)]
        service: String,
        #[arg(short, long, default_value = "./tools/clrinf-codegen/schemas")]
        schema_dir: PathBuf,
        #[arg(short, long, default_value = "./tools/clrinf-codegen/templates")]
        templates_dir: PathBuf,
        #[arg(short, long, default_value = "all")]
        lang: String,
        #[arg(short, long, default_value = "./generated-pubsub")]
        output: PathBuf,
        #[arg(long)]
        no_generate: bool,
    },
}

#[derive(Subcommand)]
enum WorkerCommands {
    /// Check availability, path resolution and versions of language workers
    Check,
}

#[derive(Subcommand)]
enum RuleCommands {
    /// Scaffold an isolated, testable business rule in target language(s)
    New {
        /// Name of the rule (e.g. CheckMaxDiscount)
        name: String,

        /// Target language ('csharp', 'rust', 'typescript', 'elixir', or 'all')
        #[arg(short, long, default_value = "all")]
        lang: String,

        /// Target entity or command name (e.g. Order)
        #[arg(short, long)]
        entity: Option<String>,

        /// Canonical error code (e.g. MAX_DISCOUNT_EXCEEDED)
        #[arg(long)]
        error_code: Option<String>,

        /// Entity hook point: before-create, before-update or before-delete (omit for IBusinessRule)
        #[arg(long)]
        on: Option<String>,

        /// Target directory
        #[arg(short, long)]
        target_dir: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum ScaffoldCommands {
    /// Scaffold an idiomatic OTP worker, supervisor and pure handler in Elixir
    Otp {
        /// Module name (e.g. OrderProcessor)
        module: String,

        /// Application or project name (defaults to detected project name or 'app')
        #[arg(short, long)]
        app: Option<String>,

        /// Destination path (defaults to 'lib')
        #[arg(short, long, default_value = "lib")]
        path: PathBuf,

        /// Directory containing templates
        #[arg(long, default_value = "./tools/clrinf-codegen/templates")]
        templates_dir: PathBuf,
    },
}

#[derive(Subcommand)]
enum TemplateCommands {
    /// List available templates and their declared capabilities
    List {
        /// Directory containing templates
        #[arg(long, default_value = "./templates")]
        templates_dir: PathBuf,
    },
    /// Scaffold a new project from an existing template
    New {
        /// Target directory name for the new project
        name: String,

        /// Template name to use (see 'template list')
        #[arg(short, long)]
        template: String,

        /// Directory containing templates
        #[arg(long, default_value = "./templates")]
        templates_dir: PathBuf,
    },
}

#[derive(Subcommand)]
enum ModuleCommands {
    /// Add a cross-cutting concern module to the project
    Add {
        /// Module name (caching, logging, transaction, authentication, authorization, idempotency, outbox)
        module: String,

        /// Provider for the module (e.g., memory, redis, jwt, rbac)
        #[arg(short, long)]
        provider: Option<String>,

        /// Project directory (defaults to current directory)
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Remove a cross-cutting concern module from the project
    Remove {
        /// Module name to remove
        module: String,

        /// Project directory (defaults to current directory)
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// List all modules and their status
    List {
        /// Project directory (defaults to current directory)
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Synchronize manifest modules with project files and language wiring
    Sync {
        /// Project directory (defaults to current directory)
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Adopt and transplant a module into an existing project in raw or wired mode
    Adopt {
        /// Module name to adopt (e.g. deals, contacts, activities, caching, authz, crm)
        module: String,

        /// Target project file (.csproj, Cargo.toml, package.json) or directory
        #[arg(long)]
        to_project: PathBuf,

        /// Target sub-directory inside project (e.g. src/Features/Sales)
        #[arg(long)]
        target_dir: Option<PathBuf>,

        /// Adoption mode: 'raw' (zero-dependency pure code) or 'wired' (auto-hooked into module tree/DI)
        #[arg(long, default_value = "raw")]
        mode: String,

        /// Optional alias name for the module (e.g. 'Sales' for 'deals')
        #[arg(long = "as")]
        r#as: Option<String>,

        /// Optional source project path to copy module from
        #[arg(long)]
        source_project: Option<PathBuf>,
    },
    /// List all built-in official modules available for adoption
    Catalog,
}

#[derive(Subcommand)]
enum AddCommands {
    /// Add a domain feature module with handlers, models, rules and multi-tenant Cedar policy
    Module {
        /// Module name
        name: String,

        /// Code generation pattern: 'flat' (default: multi-file flat layout) or 'basic' (single-file layout)
        #[arg(long, default_value = "flat")]
        pattern: String,

        /// Target project directory (defaults to current directory)
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Add a domain entity with CRUD operations (vertical-slice or separated pattern)
    Entity {
        /// Entity name
        name: String,

        /// Parent module name
        #[arg(short, long)]
        module: String,

        /// Entity properties in name:type format (e.g. -p name:string -p price:f64)
        #[arg(short, long)]
        prop: Vec<String>,

        /// Code generation pattern: 'aot', 'vertical-slice', or 'separated' (defaults to manifest pattern)
        #[arg(long)]
        pattern: Option<String>,

        /// Directory containing Tera templates
        #[arg(long, default_value = "./templates")]
        templates_dir: PathBuf,

        /// Target project directory (defaults to current directory)
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Add security module (JWT, Users, Roles, Claims) to the project
    Security {
        /// Security mode: 'basic' (JWT + Refresh Token) or 'advanced' (JWT + 2FA/OTP/Email)
        #[arg(long, default_value = "basic")]
        mode: String,

        /// Directory containing Tera templates
        #[arg(long, default_value = "./templates")]
        templates_dir: PathBuf,

        /// Target project directory (defaults to current directory)
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
}

pub fn run_main() -> Result<()> {
    // Windows main thread defaults to a 1 MB stack, which unoptimized debug
    // builds of large clap enums + match frames can overflow. Run the CLI on a
    // dedicated 8 MB stack thread.
    let handle = std::thread::Builder::new()
        .name("clrinf-main".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(run_cli)?;
    match handle.join() {
        Ok(res) => res,
        Err(panic_payload) => std::panic::resume_unwind(panic_payload),
    }
}

fn run_cli() -> Result<()> {
    let cli = Box::new(Cli::parse());

    match cli.command {
        Commands::Validate { schema_dir } => {
            println!("🔍 Validating schemas in {} ...", schema_dir.display());
            let count = validate_schemas(&schema_dir)?;
            println!("✅ Successfully validated {} schemas.", count);
        }
        Commands::Check { schema_dir } => {
            let count = check_schemas(&schema_dir)?;
            println!("Checked {count} schemas: valid schemas, unique identities, supported model shapes. This command does not certify runtime adapters or run application tests.");
        }
        Commands::GenerateUpcasters {
            schema_dir,
            lang,
            templates_dir,
            output,
        } => {
            println!(
                "🔄 Generating event upcasters (schema evolution) for {} ...",
                lang
            );
            let codegen = Generator::new(&templates_dir)?;
            let count = codegen.generate_upcasters(&schema_dir, &lang, &output)?;
            println!(
                "✅ Generated {} upcaster(s) at {}",
                count,
                output.display()
            );
        }
        Commands::Topology(TopologyCommands::Check {
            schema_dir,
            upcasters_dir,
            ascii,
        }) => {
            println!("🌐 Validating cross-service pub/sub topology from {} ...", schema_dir.display());
            let report = topology::TopologyValidator::validate(&schema_dir, Some(&upcasters_dir))?;

            if ascii {
                println!("\n{}", report.format_ascii_graph());
            } else {
                println!("{}", report.format_diagnostics());
            }

            if !report.is_valid {
                anyhow::bail!("Topology validation failed with {} fatal error(s).", report.errors_count());
            }
        }
        Commands::Topology(TopologyCommands::Drift {
            schema_dir,
            services,
            json,
        }) => {
            let sources = services
                .iter()
                .map(|s| drift::ServiceSource::parse(s))
                .collect::<Result<Vec<_>>>()?;
            let report = drift::detect(&schema_dir, &sources)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!("{}", report.format_diagnostics());
            }
            if !report.is_valid {
                anyhow::bail!("Drift check failed with {} error(s).", report.errors_count());
            }
        }
        Commands::Topology(TopologyCommands::Impact {
            event,
            schema_dir,
            src,
            json,
        }) => {
            let roots = if src.is_empty() { vec![PathBuf::from(".")] } else { src };
            let report = impact::analyze(&schema_dir, &event, &roots)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!("{}", report.format_text());
            }
        }
        Commands::Topology(TopologyCommands::Report {
            schema_dir,
            base_dir,
            base_ref,
            upcasters_dir,
            format,
            fail_on_breaking,
        }) => {
            let (base, cleanup) = match (base_dir, base_ref) {
                (Some(dir), _) => (dir, None),
                (None, Some(reference)) => {
                    let dir = report::materialize_git_ref(&schema_dir, &reference)?;
                    (dir.clone(), Some(dir))
                }
                (None, None) => anyhow::bail!("Provide --base-dir or --base-ref"),
            };
            let result = report::compare(&base, &schema_dir, Some(&upcasters_dir));
            if let Some(dir) = cleanup {
                let _ = std::fs::remove_dir_all(dir);
            }
            let diff = result?;
            match format.as_str() {
                "json" => println!("{}", serde_json::to_string_pretty(&diff)?),
                "markdown" | "md" => println!("{}", diff.to_markdown()),
                other => anyhow::bail!("Unsupported --format '{other}'; use markdown or json"),
            }
            if fail_on_breaking && diff.has_breaking() {
                anyhow::bail!("Topology report contains breaking or error-level changes.");
            }
        }
        Commands::Event(command) => {
            let (role, event_type, service, schema_dir, templates_dir, lang, output, no_generate) = match command {
                EventCommands::Subscribe { event_type, service, schema_dir, templates_dir, lang, output, no_generate } => {
                    (event_scaffold::Role::Subscriber, event_type, service, schema_dir, templates_dir, lang, output, no_generate)
                }
                EventCommands::Publish { event_type, service, schema_dir, templates_dir, lang, output, no_generate } => {
                    (event_scaffold::Role::Publisher, event_type, service, schema_dir, templates_dir, lang, output, no_generate)
                }
            };
            let outcome = event_scaffold::register(&schema_dir, &event_type, role, &service)?;
            let verb = if role == event_scaffold::Role::Subscriber { "subscriber" } else { "publisher" };
            if outcome.changed {
                println!("✅ Registered '{}' as {} of {} in {}", service, verb, event_type, outcome.schema_file.display());
            } else {
                println!("ℹ️  '{}' is already a {} of {}.", service, verb, event_type);
            }
            if !no_generate {
                let codegen = Generator::new(&templates_dir)?;
                let langs: Vec<&str> = if lang.eq_ignore_ascii_case("all") {
                    vec!["rust", "csharp", "typescript"]
                } else {
                    vec![lang.as_str()]
                };
                for l in langs {
                    let lang_out = if lang.eq_ignore_ascii_case("all") { output.join(l) } else { output.clone() };
                    let count = codegen.generate_pubsub(&schema_dir, l, &lang_out)?;
                    println!("📡 Generated {} pub/sub files for {} in {}", count, l, lang_out.display());
                }
            }
            let report = topology::TopologyValidator::validate(&schema_dir, Some(&schema_dir))?;
            let relevant: Vec<_> = report.issues.iter().filter(|i| i.event_type.starts_with(&event_type) || event_type.contains(&i.event_type)).collect();
            for issue in relevant {
                println!("⚠️  [{}] {}", issue.code, issue.message);
            }
            println!(
                "👉 Next: implement the {} body for '{}' ({}). Business logic only; envelope/idempotency are generated.",
                if role == event_scaffold::Role::Subscriber { "handler" } else { "publish call site" },
                event_type,
                outcome.title
            );
        }
        Commands::GeneratePubsub {
            schema_dir,
            templates_dir,
            lang,
            output,
        } => {
            let codegen = Generator::new(&templates_dir)?;
            let langs: Vec<&str> = if lang.eq_ignore_ascii_case("all") {
                vec!["rust", "csharp", "typescript"]
            } else {
                vec![lang.as_str()]
            };

            let mut total = 0;
            for l in langs {
                let lang_out = if lang.eq_ignore_ascii_case("all") {
                    output.join(l)
                } else {
                    output.clone()
                };
                println!("📡 Generating CloudEvent publisher & subscriber shells for \x1b[1;33m{}\x1b[0m to {} ...", l, lang_out.display());
                let count = codegen.generate_pubsub(&schema_dir, l, &lang_out)?;
                println!("✅ Generated {} pub/sub files for {}.", count, l);
                total += count;
            }
            println!("🎉 Total pub/sub files generated: {}", total);
        }
        Commands::GenerateAll {
            config,
            templates_dir,
            path,
        } => {
            let abs_path = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            let (manifest, manifest_path) = match config {
                Some(ref cfg_path) => {
                    let p = if cfg_path.is_absolute() {
                        cfg_path.clone()
                    } else if cfg_path.exists() {
                        std::fs::canonicalize(cfg_path).unwrap_or_else(|_| cfg_path.clone())
                    } else {
                        abs_path.join(cfg_path)
                    };
                    if p.file_name().and_then(|s| s.to_str()).map(|s| s.contains("codegen")).unwrap_or(false) {
                        (ProjectManifest::load_from_codegen_toml(&p)?, p)
                    } else {
                        (ProjectManifest::load(&p)?, p)
                    }
                }
                None => ProjectManifest::discover(&abs_path)?,
            };

            let tpl_dir = if templates_dir.is_dir() {
                templates_dir.clone()
            } else if let Some(root) = WorkerManager::new().workspace_root() {
                root.join("tools").join("clrinf-codegen").join("templates")
            } else {
                templates_dir.clone()
            };

            println!(
                "🚀 Starting project batch code generation: '{}' ({})\n",
                manifest.project.name,
                manifest_path.display()
            );
            let mut total_created = 0;
            let mut total_modified = 0;

            // 1. Security generation if enabled
            if manifest.project.secured {
                println!("🔐 Generating security module...");
                let sec_opts = csharp::security::AddSecurityOptions {
                    project_path: &abs_path,
                    manifest: &manifest,
                    templates_dir: &tpl_dir,
                    mode: csharp::security::SecurityMode::Basic,
                };
                match csharp::security::add_security(&sec_opts) {
                    Ok(res) => {
                        println!(
                            "  ✅ Security module created ({} file(s) created, {} updated).",
                            res.files_created.len(),
                            res.files_modified.len()
                        );
                        total_created += res.files_created.len();
                        total_modified += res.files_modified.len();
                    }
                    Err(e) => eprintln!("  ⚠️ Failed to generate security module: {}", e),
                }
            }

            if manifest.project.lang == manifest::Lang::CSharp {
                let _ = csharp::project::sync_crud_build_settings(&abs_path, &manifest)?;
            }

            // 2. Iterate declared modules
            for module in &manifest.declared_modules {
                println!("\n📦 Generating module: '{}' ...", module.name);
                let props: Vec<(&str, &str)> = module
                    .properties
                    .iter()
                    .map(|p| (p.name.as_str(), p.prop_type.as_str()))
                    .collect();

                if manifest.project.pattern == manifest::PatternStyle::Aot {
                    let ent_opts = csharp::entity::AddAotEntityOptions {
                        entity_name: &module.name,
                        module_name: &module.name,
                        properties: &props,
                        id_type: Some(module.id_type.as_str()),
                        project_path: &abs_path,
                        manifest: &manifest,
                    };
                    let ent_res = csharp::entity::add_aot_entity(&ent_opts)?;
                    total_created += ent_res.files_created.len();
                    total_modified += ent_res.files_modified.len();
                } else {
                    let mod_opts = csharp::module::AddModuleOptions {
                        module_name: &module.name,
                        project_path: &abs_path,
                        manifest: &manifest,
                        pattern: Some(manifest.project.pattern),
                    };
                    let mod_res = csharp::module::add_module(&mod_opts)?;
                    total_created += mod_res.files_created.len();
                    total_modified += mod_res.files_modified.len();

                    // Entity generation with vertical slices
                    let ent_opts = csharp::entity::AddEntityOptions {
                        entity_name: &module.name,
                        module_name: &module.name,
                        properties: &props,
                        id_type: Some(module.id_type.as_str()),
                        project_path: &abs_path,
                        manifest: &manifest,
                        templates_dir: &tpl_dir,
                    };
                    let ent_res = csharp::entity::add_entity(&ent_opts)?;
                    total_created += ent_res.files_created.len();
                    total_modified += ent_res.files_modified.len();
                }
            }

            println!(
                "\n🎉 Batch code generation complete: {} file(s) created, {} file(s) updated.",
                total_created, total_modified
            );
        }
        Commands::Generate {
            schema_dir,
            templates_dir,
            lang,
            output,
        } => {
            let codegen = Generator::new(&templates_dir)?;

            if let Some(target_lang) = lang {
                println!(
                    "⚙️  Generating {} code from {} to {} ...",
                    target_lang,
                    schema_dir.display(),
                    output.display()
                );
                let count = codegen.generate(&schema_dir, &target_lang, &output)?;
                println!("✅ Generated {} files for {}.", count, target_lang);
            } else {
                for target_lang in &["rust", "csharp", "typescript", "elixir"] {
                    let lang_out = output.join(target_lang);
                    println!(
                        "⚙️  Generating {} code to {} ...",
                        target_lang,
                        lang_out.display()
                    );
                    let count = codegen.generate(&schema_dir, target_lang, &lang_out)?;
                    println!("✅ Generated {} files for {}.", count, target_lang);
                }
            }
        }
        Commands::GenerateSlice {
            schema,
            lang,
            templates_dir,
            output,
        } => {
            eprintln!("Legacy adapter sketches only: not a runnable service. Review adapter dependencies, policies and business behavior; generated handlers deliberately fail until implemented. Use template new for a runnable minimal starter.");
            println!("⚡ Generating full-slice CQRS architecture (Stack: \x1b[1;33m{}\x1b[0m) from '{}' ...", lang, schema.display());
            let codegen = Generator::new(&templates_dir)?;
            let count = codegen.generate_slice(&schema, &lang, &output)?;
            println!("Generated {} review-required adapter sketch files.", count);
            println!("📂 Output directory: {}\n", output.display());
        }
        Commands::Template(TemplateCommands::List { templates_dir }) => {
            let mgr = TemplateManager::new(&templates_dir);
            let templates = mgr.list_templates()?;
            println!("📦 Available clrinf Templates:\n");
            for (name, desc, path) in templates {
                println!("  • \x1b[1;32m{}\x1b[0m", name);
                println!(
                    "    {}\n    \x1b[2mLocation: {}\x1b[0m\n",
                    desc,
                    path.display()
                );
            }
        }
        Commands::Template(TemplateCommands::New {
            name,
            template,
            templates_dir,
        }) => {
            let mgr = TemplateManager::new(&templates_dir);
            let target_path = PathBuf::from(&name);
            mgr.scaffold(&template, &target_path)?;
        }
        Commands::New {
            name,
            lang,
            template,
            arch,
            paradigm,
            dispatcher,
            pattern,
            templates_dir,
        } => {
            if let Some(ref tmpl) = template {
                let mgr = TemplateManager::new(&templates_dir);
                let target_path = PathBuf::from(&name);
                mgr.scaffold(tmpl, &target_path)?;
            } else {
                let target_lang = lang.as_deref().unwrap_or("csharp");
                if target_lang.eq_ignore_ascii_case("csharp") {
                    let arch_style = match arch.to_lowercase().as_str() {
                        "flat" => manifest::ArchStyle::Flat,
                        "layered" => manifest::ArchStyle::Layered,
                        _ => manifest::ArchStyle::CleanCqrs,
                    };
                    let disp = match dispatcher.to_lowercase().as_str() {
                        "mediatr" => manifest::Dispatcher::Mediatr,
                        "mediatornet" => manifest::Dispatcher::MediatorNet,
                        _ => manifest::Dispatcher::Native,
                    };
                    let pattern_style = match pattern.to_lowercase().as_str() {
                        "aot" => manifest::PatternStyle::Aot,
                        "separated" => manifest::PatternStyle::Separated,
                        "basic" => manifest::PatternStyle::Basic,
                        _ => manifest::PatternStyle::Flat,
                    };
                    let target_dir = PathBuf::from(&name);
                    let parent_dir = target_dir.parent().unwrap_or_else(|| Path::new("."));
                    let project_name = target_dir.file_name().and_then(|s| s.to_str()).unwrap_or(&name);

                    let opts = csharp::project::CreateProjectOptions {
                        name: project_name,
                        target_path: parent_dir,
                        arch: arch_style,
                        host_type: manifest::HostType::Api,
                        dispatcher: disp,
                        paradigm: &paradigm,
                        pattern: pattern_style,
                        profile: "standard",
                        db_context: None,
                        skip_dotnet_exec: false,
                    };

                    println!("🏗️  Scaffolding C# project '{}' (arch: {}, paradigm: {}, dispatcher: {})...", project_name, arch, paradigm, dispatcher);
                    let res = csharp::project::create_project(&opts)?;
                    println!("🎉 Project created successfully at: {}\nCreated files:", res.project_dir.display());
                    for f in &res.files_created {
                        println!("  ✅ {}", f.display());
                    }
                } else {
                    anyhow::bail!("Unsupported language: '{}'. Pass '--template <name>' to scaffold from a template.", target_lang);
                }
            }
        }
        Commands::Worker(WorkerCommands::Check) => {
            let mgr = WorkerManager::new();
            let workers = mgr.resolve_all_workers();
            println!("🔧 Federated clrinf Language Workers Status:\n");
            for w in workers {
                let status_icon = if w.is_available { "✅" } else { "❌" };
                println!("{} \x1b[1m{}\x1b[0m ({})", status_icon, w.name, w.kind.as_str());
                if w.is_available {
                    if let Some(ref ver) = w.version {
                        println!("   Version: {}", ver);
                    }
                    println!("   Command: {} {:?}", w.executable, w.args_prefix);
                } else {
                    println!("   \x1b[33mInstall Hint:\x1b[0m {}", w.install_hint);
                }
                println!();
            }
        }
        Commands::Eject {
            entity,
            operation,
            project,
            lang,
            json,
        } => {
            let mgr = WorkerManager::new();
            let res = mgr.eject_crud(&entity, &operation, project.as_deref(), lang.as_deref(), json)?;
            if res.success {
                print!("{}", res.stdout);
                if !res.stderr.trim().is_empty() {
                    eprintln!("{}", res.stderr.trim());
                }
            } else {
                eprintln!("{}", res.stderr.trim());
                std::process::exit(res.exit_code.unwrap_or(1));
            }
        }
        Commands::CrudMap { path, lang, json } => {
            let mgr = WorkerManager::new();
            let res = mgr.crud_map(Some(&path), lang.as_deref(), json)?;
            if res.success {
                print!("{}", res.stdout);
                if !res.stderr.trim().is_empty() {
                    eprintln!("{}", res.stderr.trim());
                }
            } else {
                eprintln!("{}", res.stderr.trim());
                std::process::exit(res.exit_code.unwrap_or(1));
            }
        }
        Commands::Lint { lang, path } => {
            let mgr = WorkerManager::new();
            let kinds: Vec<WorkerKind> = if lang.eq_ignore_ascii_case("all") {
                WorkerKind::all().to_vec()
            } else if let Some(k) = WorkerKind::from_str_loose(&lang) {
                vec![k]
            } else {
                anyhow::bail!("Desteklenmeyen dil: {}. (csharp, rust, typescript, all)", lang);
            };

            let mut all_passed = true;
            for kind in kinds {
                println!("🔍 Running architectural linter for \x1b[1m{}\x1b[0m ...", kind.as_str());
                match mgr.lint(kind, path.as_deref()) {
                    Ok(res) => {
                        if !res.stdout.trim().is_empty() {
                            println!("{}", res.stdout.trim());
                        }
                        if !res.stderr.trim().is_empty() {
                            eprintln!("{}", res.stderr.trim());
                        }
                        if !res.success {
                            all_passed = false;
                            println!("❌ [{}] Architectural lint reported violations or failed.\n", kind.as_str());
                        } else {
                            println!("✅ [{}] Architectural lint passed.\n", kind.as_str());
                        }
                    }
                    Err(e) => {
                        all_passed = false;
                        eprintln!("❌ [{}] Failed to run linter: {}\n", kind.as_str(), e);
                    }
                }
            }

            if !all_passed {
                anyhow::bail!("Architectural violations detected in one or more languages.");
            }
        }
        Commands::Rule(RuleCommands::New {
            name,
            lang,
            entity,
            error_code,
            on,
            target_dir,
        }) => {
            let mgr = WorkerManager::new();
            let kinds: Vec<WorkerKind> = if lang.eq_ignore_ascii_case("all") {
                WorkerKind::all().to_vec()
            } else if let Some(k) = WorkerKind::from_str_loose(&lang) {
                vec![k]
            } else {
                anyhow::bail!("Unsupported language: {}. (csharp, rust, typescript, elixir, all)", lang);
            };

            for kind in kinds {
                println!("⚡ Scaffolding business rule '{}' for \x1b[1m{}\x1b[0m ...", name, kind.as_str());
                match mgr.scaffold_rule(kind, &name, entity.as_deref(), error_code.as_deref(), target_dir.as_deref(), on.as_deref()) {
                    Ok(res) => {
                        if !res.stdout.trim().is_empty() {
                            println!("{}", res.stdout.trim());
                        }
                        if !res.stderr.trim().is_empty() {
                            eprintln!("{}", res.stderr.trim());
                        }
                        if res.success {
                            println!("✅ [{}] Rule and test scaffolded.\n", kind.as_str());
                        } else {
                            eprintln!("❌ [{}] Rule scaffolding failed.\n", kind.as_str());
                        }
                    }
                    Err(e) => {
                        eprintln!("❌ [{}] Failed to scaffold rule: {}\n", kind.as_str(), e);
                    }
                }
            }
        }
        Commands::Scaffold(ScaffoldCommands::Otp {
            module,
            app,
            path,
            templates_dir,
        }) => {
            let app_name = app.unwrap_or_else(|| {
                manifest::detect_project(Path::new("."))
                    .and_then(|d| d.name)
                    .unwrap_or_else(|| "app".to_string())
            });

            println!(
                "⚡ Scaffolding OTP module '{}' for app '{}' into '{}' ...",
                module,
                app_name,
                path.display()
            );
            let codegen = generator::Generator::new(&templates_dir)?;
            let created = codegen.scaffold_otp(&module, &app_name, &path)?;
            println!("✅ Generated {} OTP file(s):", created.len());
            for f in created {
                println!("   • {}", f.display());
            }
        }
        Commands::Init {
            path,
            name,
            lang,
            arch,
            profile,
            dispatcher,
            pattern,
            guardrails,
            agent,
            ci,
            force,
        } => {
            let abs_path = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if guardrails {
                let report = guardrails_init::init_guardrails(&abs_path, &agent, ci, force)?;
                println!(
                    "{} Guardrails initialized in {}",
                    if report.rules_created { "✅" } else { "ℹ️ " },
                    abs_path.display()
                );
                println!("   Rules file: {}", report.rules_path.display());
                if let Some(ref sd) = report.detected_schema_dir {
                    println!("   Detected schemas: {sd}");
                }
                if !report.detected_domains.is_empty() {
                    println!("   Protected domain dirs: {}", report.detected_domains.join(", "));
                }
                if !report.detected_modules.is_empty() {
                    println!("   Isolated modules: {}", report.detected_modules.join(", "));
                }
                if !report.synced_agent_files.is_empty() {
                    println!("   Synced agent files: {}", report.synced_agent_files.join(", "));
                }
                if !report.hooks_installed.is_empty() {
                    println!("   Installed hooks: {}", report.hooks_installed.join(", "));
                }
                for note in &report.hook_notes {
                    println!("   ⚠️  {note}");
                }
                if let Some(ref wf) = report.ci_workflow_path {
                    println!("   CI workflow: {}", wf.display());
                }
                println!(
                    "   Baseline verify: {} error(s) (run `clrinf verify` for details)",
                    report.verify_errors
                );
                return Ok(());
            }
            let detected = manifest::detect_project(&abs_path);
            if let Some(ref d) = detected {
                println!(
                    "🔍 Detected existing project ({}): Language = {}, Name = {:?}",
                    d.source_file,
                    d.lang.as_str(),
                    d.name
                );
            }

            let lang_enum = if let Some(ref l) = lang {
                match l.to_lowercase().as_str() {
                    "csharp" | "cs" | "dotnet" => manifest::Lang::CSharp,
                    "rust" | "rs" => manifest::Lang::Rust,
                    "typescript" | "ts" | "js" => manifest::Lang::TypeScript,
                    "elixir" | "ex" => manifest::Lang::Elixir,
                    _ => anyhow::bail!("Unsupported language: {}. (csharp, rust, typescript, elixir)", l),
                }
            } else if let Some(ref d) = detected {
                d.lang
            } else {
                manifest::Lang::CSharp
            };

            let project_name = name
                .or_else(|| detected.and_then(|d| d.name))
                .unwrap_or_else(|| {
                    abs_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("MyApp")
                        .to_string()
                    });

            let arch_enum = match arch.to_lowercase().as_str() {
                "flat" => manifest::ArchStyle::Flat,
                "layered" => manifest::ArchStyle::Layered,
                "clean-cqrs" | "cleancqrs" => manifest::ArchStyle::CleanCqrs,
                _ => anyhow::bail!("Unsupported architecture: {}. (flat, layered, clean-cqrs)", arch),
            };

            let dispatcher_enum = match dispatcher.to_lowercase().as_str() {
                "mediatr" => manifest::Dispatcher::Mediatr,
                "mediatornet" | "mediator.net" => manifest::Dispatcher::MediatorNet,
                _ => manifest::Dispatcher::Native,
            };

            let pattern_enum = match pattern.to_lowercase().as_str() {
                "aot" => manifest::PatternStyle::Aot,
                "separated" => manifest::PatternStyle::Separated,
                "basic" => manifest::PatternStyle::Basic,
                _ => manifest::PatternStyle::Flat,
            };

            let manifest_path = abs_path.join("clrinf.toml");
            if manifest_path.exists() {
                anyhow::bail!(
                    "clrinf.toml already exists at {}. Use 'clrinf module add' to modify modules.",
                    manifest_path.display()
                );
            }

            let modules_config = match profile.to_lowercase().as_str() {
                "minimal" | "lean" | "pure" => manifest::ModulesConfig::minimal(),
                "full" | "batteries" | "all" => manifest::ModulesConfig::full(),
                _ => manifest::ModulesConfig::standard(),
            };

            let m = ProjectManifest {
                project: manifest::ProjectConfig {
                    name: project_name.clone(),
                    lang: lang_enum,
                    arch: arch_enum,
                    dispatcher: dispatcher_enum,
                    pattern: pattern_enum,
                    ..Default::default()
                },
                modules: modules_config,
                ..Default::default()
            };

            if !abs_path.exists() {
                std::fs::create_dir_all(&abs_path)?;
            }
            m.save(&manifest_path)?;

            if lang_enum == manifest::Lang::CSharp {
                let _ = csharp::project::sync_crud_build_settings(&abs_path, &m)?;
            }

            // If 'full' profile was requested, automatically scaffold and wire all modules
            if profile.eq_ignore_ascii_case("full") || profile.eq_ignore_ascii_case("batteries") || profile.eq_ignore_ascii_case("all") {
                let mgr = ModuleManager::new(None)?;
                let _ = mgr.sync_modules(&m, &abs_path)?;
            }

            println!(
                "✅ Created clrinf.toml at {}\n   Project: {}\n   Language: {}\n   Architecture: {:?}\n   Profile: {}",
                manifest_path.display(),
                project_name,
                lang_enum.as_str(),
                arch_enum,
                profile
            );
        }
        Commands::Status { path } => {
            let abs_path = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            let (m, manifest_path) = ProjectManifest::discover(&abs_path)?;
            println!("📋 clrinf Project Status\n");
            println!("   Manifest: {}", manifest_path.display());
            println!("   Project: {}", m.project.name);
            println!("   Language: {}", m.project.lang.as_str());
            println!("   Architecture: {:?}", m.project.arch);
            println!("   Deployment: {:?}", m.project.deployment);
            println!("   Host: {:?}", m.project.host_type);
            println!("\n   Enabled Modules:");
            let enabled = m.enabled_modules();
            if enabled.is_empty() {
                println!("   (no optional modules enabled)");
            } else {
                for name in &enabled {
                    println!("   ✅ {}", name);
                }
            }
            println!();
        }
        Commands::Module(ModuleCommands::List { path }) => {
            let abs_path = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            let (m, _) = ProjectManifest::discover(&abs_path)?;
            println!("📦 Module Status:\n");

            let modules: Vec<(&str, bool, &str)> = vec![
                ("caching", m.modules.caching.enabled, "Caching"),
                ("logging", m.modules.logging.enabled, "Structured Logging"),
                ("transaction", m.modules.transaction.enabled, "Transaction Management"),
                ("authentication", m.modules.authentication.enabled, "Authentication"),
                ("authorization", m.modules.authorization.enabled, "Authorization"),
                ("error_handling", m.modules.error_handling.enabled, "Error Handling"),
                ("validation", m.modules.validation.enabled, "Input Validation"),
                ("idempotency", m.modules.idempotency.enabled, "Idempotency"),
                ("outbox", m.modules.outbox.enabled, "Transactional Outbox"),
            ];

            for (name, enabled, desc) in modules {
                let icon = if enabled { "✅" } else { "⬜" };
                println!("  {} {:20} — {}", icon, name, desc);
            }
            println!();
        }
        Commands::Module(ModuleCommands::Add {
            module,
            provider,
            path,
        }) => {
            let abs_path = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            let (mut m, manifest_path) = ProjectManifest::discover(&abs_path)?;
            let manager = ModuleManager::new(None)?;
            let created = manager.add_module(&mut m, &manifest_path, &module, provider.as_deref())?;
            println!("✅ Module '{}' added and wired ({} file(s) created).", module, created.len());
            for f in created {
                println!("   • {}", f.display());
            }
        }
        Commands::Module(ModuleCommands::Remove { module, path }) => {
            let abs_path = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            let (mut m, manifest_path) = ProjectManifest::discover(&abs_path)?;
            let manager = ModuleManager::new(None)?;
            let removed = manager.remove_module(&mut m, &manifest_path, &module)?;
            println!("✅ Module '{}' disabled and cleaned ({} file(s) removed).", module, removed.len());
            for f in removed {
                println!("   • {}", f.display());
            }
        }
        Commands::Module(ModuleCommands::Sync { path }) => {
            let abs_path = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            let (m, _) = ProjectManifest::discover(&abs_path)?;
            let manager = ModuleManager::new(None)?;
            let report = manager.sync_modules(&m, &abs_path)?;
            println!("🔄 Module sync complete:");
            println!("   Enabled and wired modules: {:?}", report.synced);
            if !report.cleaned.is_empty() {
                println!("   Cleaned modules: {:?}", report.cleaned);
            }
        }
        Commands::Module(ModuleCommands::Adopt {
            module,
            to_project,
            target_dir,
            mode,
            r#as,
            source_project,
        }) => {
            execute_module_adopt(module, to_project, target_dir, mode, r#as, source_project)?;
        }
        Commands::Adopt {
            module,
            to_project,
            target_dir,
            mode,
            r#as,
            source_project,
        } => {
            execute_module_adopt(module, to_project, target_dir, mode, r#as, source_project)?;
        }
        Commands::Module(ModuleCommands::Catalog) | Commands::Catalog => {
            print_catalog();
        }
        Commands::Add(AddCommands::Module { name, pattern, path }) => {
            let abs_path = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            let (m, _) = ProjectManifest::discover(&abs_path)?;
            match m.project.lang {
                manifest::Lang::CSharp => {
                    println!("🚀 Adding C# module: '{}' (Pattern: {}) ...", name, pattern);
                    let pattern_style = match pattern.to_lowercase().as_str() {
                        "basic" => manifest::PatternStyle::Basic,
                        "separated" => manifest::PatternStyle::Separated,
                        "aot" => manifest::PatternStyle::Aot,
                        _ => manifest::PatternStyle::Flat,
                    };
                    let opts = csharp::module::AddModuleOptions {
                        module_name: &name,
                        project_path: &abs_path,
                        manifest: &m,
                        pattern: Some(pattern_style),
                    };
                    let result = csharp::module::add_module(&opts)?;
                    println!(
                        "\n✅ Created {} file(s), updated {} file(s).",
                        result.files_created.len(),
                        result.files_modified.len()
                    );
                }
                _ => {
                    let worker_mgr = WorkerManager::new();
                    let worker_kind = match m.project.lang {
                        manifest::Lang::CSharp => WorkerKind::CSharp,
                        manifest::Lang::Rust => WorkerKind::Rust,
                        manifest::Lang::TypeScript => WorkerKind::TypeScript,
                        manifest::Lang::Elixir => WorkerKind::Elixir,
                    };
                    println!("🚀 Adding module: '{}' (Language: {}) ...", name, m.project.lang.as_str());
                    let res = worker_mgr.add_module(worker_kind, &name, Some(&abs_path))?;
                    if res.success {
                        println!("{}", res.stdout.trim());
                    } else {
                        eprintln!("{}", res.stderr.trim());
                        std::process::exit(res.exit_code.unwrap_or(1));
                    }
                }
            }
        }
        Commands::Add(AddCommands::Entity {
            name,
            module,
            prop,
            pattern,
            templates_dir,
            path,
        }) => {
            let abs_path = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            let (m, _) = ProjectManifest::discover(&abs_path)?;

            // Resolve templates directory
            let tpl_dir = if templates_dir.is_dir() {
                templates_dir.clone()
            } else if let Some(root) = WorkerManager::new().workspace_root() {
                root.join("tools").join("clrinf-codegen").join("templates")
            } else {
                templates_dir.clone()
            };

            let parsed_props: Vec<(&str, &str)> = prop
                .iter()
                .map(|s| {
                    let mut parts = s.splitn(2, ':');
                    let k = parts.next().unwrap_or("");
                    let v = parts.next().unwrap_or("string");
                    (k, v)
                })
                .collect();

            match m.project.lang {
                manifest::Lang::CSharp => {
                    csharp::project::sync_crud_build_settings(&abs_path, &m)?;
                    let effective_pattern = pattern.as_deref().unwrap_or(match m.project.pattern {
                        manifest::PatternStyle::Aot => "aot",
                        manifest::PatternStyle::Separated => "separated",
                        _ => "vertical-slice",
                    });
                    if effective_pattern.eq_ignore_ascii_case("aot") {
                        println!(
                            "🚀 Adding entity (AOT CRUD): '{}' -> Module: '{}' ...",
                            name, module
                        );
                        let opts = csharp::entity::AddAotEntityOptions {
                            entity_name: &name,
                            module_name: &module,
                            properties: &parsed_props,
                            id_type: None,
                            project_path: &abs_path,
                            manifest: &m,
                        };
                        let result = csharp::entity::add_aot_entity(&opts)?;
                        println!("\n✅ Created {} file(s); synced MSBuild dispatcher settings.",
                            result.files_created.len()
                        );
                    } else if effective_pattern.eq_ignore_ascii_case("vertical-slice") || effective_pattern.eq_ignore_ascii_case("flat") {
                        println!(
                            "🚀 Adding entity (vertical-slice): '{}' -> Module: '{}' ...",
                            name, module
                        );
                        let opts = csharp::entity::AddEntityOptions {
                            entity_name: &name,
                            module_name: &module,
                            properties: &parsed_props,
                            id_type: None,
                            project_path: &abs_path,
                            manifest: &m,
                            templates_dir: &tpl_dir,
                        };
                        let result = csharp::entity::add_entity(&opts)?;
                        println!("\n✅ Created {} file(s), updated {} file(s).",
                            result.files_created.len(),
                            result.files_modified.len()
                        );
                    } else {
                        // Fallback to legacy worker-based generation
                        println!(
                            "🚀 Adding entity (separated): '{}' -> Module: '{}' ...",
                            name, module
                        );
                        let worker_mgr = WorkerManager::new();
                        let res = worker_mgr.add_entity(WorkerKind::CSharp, &name, &module, &parsed_props, Some(&abs_path))?;
                        if res.success {
                            println!("{}", res.stdout.trim());
                        } else {
                            eprintln!("{}", res.stderr.trim());
                            std::process::exit(res.exit_code.unwrap_or(1));
                        }
                    }
                }
                _ => {
                    // Non-C# languages: delegate to language worker
                    let worker_mgr = WorkerManager::new();
                    let worker_kind = match m.project.lang {
                        manifest::Lang::CSharp => WorkerKind::CSharp,
                        manifest::Lang::Rust => WorkerKind::Rust,
                        manifest::Lang::TypeScript => WorkerKind::TypeScript,
                        manifest::Lang::Elixir => WorkerKind::Elixir,
                    };
                    println!(
                        "🚀 Adding entity: '{}' -> Module: '{}' (Language: {}) ...",
                        name, module, m.project.lang.as_str()
                    );
                    let res = worker_mgr.add_entity(worker_kind, &name, &module, &parsed_props, Some(&abs_path))?;
                    if res.success {
                        println!("{}", res.stdout.trim());
                    } else {
                        eprintln!("{}", res.stderr.trim());
                        std::process::exit(res.exit_code.unwrap_or(1));
                    }
                }
            }
        }
        Commands::Add(AddCommands::Security {
            mode,
            templates_dir,
            path,
        }) => {
            let abs_path = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            let (m, _) = ProjectManifest::discover(&abs_path)?;
            let tpl_dir = if templates_dir.is_dir() {
                templates_dir.clone()
            } else if let Some(root) = WorkerManager::new().workspace_root() {
                root.join("tools").join("clrinf-codegen").join("templates")
            } else {
                templates_dir.clone()
            };

            let sec_mode = csharp::security::SecurityMode::from_str(&mode);
            println!("🔐 Adding security module (Mode: {:?}) ...", sec_mode);
            let opts = csharp::security::AddSecurityOptions {
                project_path: &abs_path,
                manifest: &m,
                templates_dir: &tpl_dir,
                mode: sec_mode,
            };
            let res = csharp::security::add_security(&opts)?;
            println!(
                "\n✅ Created {} file(s), updated {} file(s).",
                res.files_created.len(),
                res.files_modified.len()
            );
        }
        Commands::Docs { lang, project } => {
            let docs = docs_provider::get_language_docs(lang.as_deref(), project.as_deref())?;
            println!("{}", docs);
        }
        Commands::Mcp { profile } => {
            let rules = rules::Rules::load(Path::new("."))?;
            let chosen = profile
                .or_else(|| std::env::var("CLRINF_MCP_PROFILE").ok())
                .or_else(|| rules.as_ref().and_then(|r| r.file.mcp.profile.clone()));
            let profile = match chosen {
                Some(name) => mcp::McpProfile::parse(&name)?,
                None => mcp::McpProfile::Full,
            };
            eprintln!(
                "[clrinf-meta-mcp] Starting Model Context Protocol stdio server (profile: {})...",
                profile.name()
            );
            let server = McpServer::new().with_profile(profile);
            server.run_stdio()?;
        }
        Commands::Hook(command) => match command {
            HookCommands::Install { agent, path, command, force } => {
                let all = agent.eq_ignore_ascii_case("all");
                if all || agent.eq_ignore_ascii_case("claude") {
                    if hook::install_claude(&path, &command)? {
                        println!("✅ Claude Code hook installed in {}", path.join(".claude/settings.json").display());
                    } else {
                        println!("ℹ️  Claude Code hook already installed.");
                    }
                }
                if all || agent.eq_ignore_ascii_case("cursor") {
                    if hook::install_cursor(&path, &command)? {
                        println!("✅ Cursor hook installed in {}", path.join(".cursor/hooks.json").display());
                    } else {
                        println!("ℹ️  Cursor hook already installed.");
                    }
                }
                if all || agent.eq_ignore_ascii_case("antigravity") {
                    if hook::install_antigravity(&path, &command)? {
                        println!("✅ Antigravity hook installed in {}", path.join(".agents/hooks.json").display());
                    } else {
                        println!("ℹ️  Antigravity hook already installed.");
                    }
                }
                if all || agent.eq_ignore_ascii_case("git") {
                    let hook_path = hook::install_git(&path, &command, force)?;
                    println!("✅ Git pre-commit hook installed at {}", hook_path.display());
                }
                if !all && !["claude", "cursor", "antigravity", "git"].contains(&agent.to_ascii_lowercase().as_str()) {
                    anyhow::bail!("Unknown --agent '{agent}'; use claude, cursor, antigravity, git or all");
                }
            }
            HookCommands::Uninstall { agent, path } => {
                let all = agent.eq_ignore_ascii_case("all");
                let mut removed = false;
                if all || agent.eq_ignore_ascii_case("claude") {
                    removed |= hook::uninstall_claude(&path)?;
                }
                if all || agent.eq_ignore_ascii_case("cursor") {
                    removed |= hook::uninstall_cursor(&path)?;
                }
                if all || agent.eq_ignore_ascii_case("antigravity") {
                    removed |= hook::uninstall_antigravity(&path)?;
                }
                if all || agent.eq_ignore_ascii_case("git") {
                    removed |= hook::uninstall_git(&path)?;
                }
                println!("{}", if removed { "✅ Hooks removed." } else { "ℹ️  No clrinf hooks found." });
            }
            HookCommands::Run { path, format } => {
                let format = hook::Format::parse(&format)?;
                let stdin = std::io::read_to_string(std::io::stdin()).unwrap_or_default();
                let outcome = hook::run_formatted(&path, &stdin, format);
                if !outcome.stdout.is_empty() {
                    println!("{}", outcome.stdout);
                }
                if !outcome.stderr.is_empty() {
                    eprint!("{}", outcome.stderr);
                }
                if outcome.code != 0 {
                    std::process::exit(outcome.code);
                }
            }
        },
        Commands::Verify { path, changed, json, format, output } => {
            let only = if changed { Some(hook::changed_files(&path)) } else { None };
            let report = verify::run(&path, only.as_deref())?;
            let fmt = format.as_deref().unwrap_or(if json { "json" } else { "text" });
            let rendered = match fmt {
                "json" => format!("{}\n", serde_json::to_string_pretty(&report)?),
                "sarif" => format!("{}\n", serde_json::to_string_pretty(&report.to_sarif())?),
                _ => format!(
                    "{}{} verify: {} check(s) run, {} error(s).\n",
                    report.format_text(false),
                    if report.is_valid { "✅" } else { "❌" },
                    report.checks.len(),
                    report.errors_count()
                ),
            };
            if let Some(out_path) = output {
                if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&out_path, rendered.as_bytes())?;
                eprintln!("Wrote {} verify report to {}", fmt, out_path.display());
            } else {
                print!("{rendered}");
            }
            if !report.is_valid {
                anyhow::bail!("Verification failed with {} error(s).", report.errors_count());
            }
        }
        Commands::Doctor { path, json, fix } => {
            let report = doctor::run_with_fix(&path, fix);
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", report.format_text());
            }
            if !report.ok {
                anyhow::bail!("clrinf doctor found one or more failing checks.");
            }
        }
        Commands::Lsp { path } => {
            lsp::run_stdio(&path)?;
        }
        Commands::Bench(BenchCommands::Context { event, schema_dir, src, path, json }) => {
            let rules = rules::Rules::load(&path)?;
            let schema_dir = schema_dir.unwrap_or_else(|| {
                rules.as_ref().map(|r| r.schema_dir()).unwrap_or_else(|| path.join(rules::DEFAULT_SCHEMA_DIR))
            });
            let roots = if src.is_empty() { vec![path.clone()] } else { src };
            let result = bench::context(&schema_dir, &event, &roots, rules.as_ref())?;
            if json {
                println!("{}", serde_json::to_string_pretty(&result)?);
            } else {
                println!("{}", result.format_text());
            }
        }
        Commands::Plan { event_type, service, role, schema_dir, src, apply, path } => {
            let role = match role.to_ascii_lowercase().as_str() {
                "subscriber" | "subscribe" => event_scaffold::Role::Subscriber,
                "publisher" | "publish" => event_scaffold::Role::Publisher,
                other => anyhow::bail!("Unknown --role '{other}'; use subscriber or publisher"),
            };
            let rules = rules::Rules::load(&path)?;
            let schema_dir = schema_dir.unwrap_or_else(|| {
                rules.as_ref().map(|r| r.schema_dir()).unwrap_or_else(|| path.join(rules::DEFAULT_SCHEMA_DIR))
            });
            let roots = if src.is_empty() { vec![path.clone()] } else { src };
            let plan = plan::plan_event(&schema_dir, &event_type, &service, role, &roots, apply, rules.as_ref())?;
            println!("{}", serde_json::to_string_pretty(&plan)?);
        }
        Commands::Agents(AgentsCommands::Sync { path, check }) => {
            let rules = rules::Rules::load(&path)?;
            let results = agents::sync(&path, rules.as_ref(), check)?;
            let mut stale = 0;
            for (file, status) in &results {
                let label = match status {
                    agents::Status::Created => "created",
                    agents::Status::Updated => "updated",
                    agents::Status::Unchanged => "unchanged",
                };
                if *status != agents::Status::Unchanged {
                    stale += 1;
                }
                println!("{label:>9}  {}", file.display());
            }
            if check && stale > 0 {
                anyhow::bail!("{stale} agent instruction file(s) out of date; run `clrinf agents sync`.");
            }
        }
    }

    Ok(())
}

fn execute_module_adopt(
    module: String,
    to_project: PathBuf,
    target_dir: Option<PathBuf>,
    mode: String,
    r#as: Option<String>,
    source_project: Option<PathBuf>,
) -> Result<()> {
    let adopt_mode = match mode.to_lowercase().as_str() {
        "wired" | "integrated" | "hooked" => AdoptMode::Wired,
        _ => AdoptMode::Raw,
    };
    let opts = ModuleAdoptOptions {
        module: module.clone(),
        to_project,
        target_dir,
        mode: adopt_mode,
        r#as,
        source_project,
    };
    let result = ModuleAdapter::adopt(&opts)?;
    println!("🌿 Adopted module '{}' ({})", result.module_name, result.mode.to_uppercase());
    println!("   Target Language: {}", result.lang);
    println!("   Target Directory: {}", result.target_dir.display());
    if let Some(ref a) = result.alias {
        println!("   Alias: {}", a);
    }
    if !result.files_created.is_empty() {
        println!("   Created Files ({}):", result.files_created.len());
        for f in &result.files_created {
            println!("     • {}", f.display());
        }
    }
    if !result.files_modified.is_empty() {
        println!("   Modified/Wired Files ({}):", result.files_modified.len());
        for f in &result.files_modified {
            println!("     • {}", f.display());
        }
    }
    if let Some(ref p) = result.policy_created {
        println!("   🛡️  Multi-Tenant Cedar Policy:");
        println!("     • {}", p.display());
    }
    for note in &result.notes {
        println!("   💡 {}", note);
    }
    Ok(())
}

