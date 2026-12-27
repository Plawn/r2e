use colored::Colorize;
use dialoguer::{MultiSelect, Select};
use std::fs;
use std::path::Path;

use super::templates;

/// Supported database backends for project scaffolding.
#[derive(Debug, Clone)]
pub enum DbKind {
    Sqlite,
    Postgres,
    Mysql,
}

/// Resolved project options after CLI flag parsing or interactive prompts.
pub struct ProjectOptions {
    pub name: String,
    pub db: Option<DbKind>,
    pub auth: bool,
    pub openapi: bool,
    pub metrics: bool,
    pub scheduler: bool,
    pub events: bool,
    pub grpc: bool,
}

/// Raw CLI flags for `r2e new`, before resolution into [`ProjectOptions`].
pub struct CliNewOpts {
    pub db: Option<String>,
    pub auth: bool,
    pub openapi: bool,
    pub metrics: bool,
    pub grpc: bool,
    pub full: bool,
    pub no_interactive: bool,
}

impl CliNewOpts {
    fn has_any_flag(&self) -> bool {
        self.db.is_some() || self.auth || self.openapi || self.metrics || self.grpc
    }
}

/// Create a new R2E project.
///
/// Resolves feature flags from `cli_opts`:
/// - `--full` enables all features (SQLite, auth, openapi, scheduler, events, gRPC).
/// - `--no-interactive` or any explicit flag uses provided values.
/// - Otherwise, prompts interactively with `dialoguer`.
///
/// Creates the project directory and all scaffold files (Cargo.toml, app.rs,
/// env.rs, lib.rs, main.rs, hello controller, application.yaml, etc.).
pub fn run(name: &str, cli_opts: CliNewOpts) -> Result<(), Box<dyn std::error::Error>> {
    let opts = if cli_opts.full {
        ProjectOptions {
            name: name.to_string(),
            db: Some(DbKind::Sqlite),
            auth: true,
            openapi: true,
            metrics: true,
            scheduler: true,
            events: true,
            grpc: true,
        }
    } else if cli_opts.no_interactive || cli_opts.has_any_flag() {
        let db = cli_opts.db.as_deref().map(|d| match d {
            "sqlite" => DbKind::Sqlite,
            "postgres" | "pg" => DbKind::Postgres,
            "mysql" => DbKind::Mysql,
            _ => DbKind::Sqlite,
        });
        ProjectOptions {
            name: name.to_string(),
            db,
            auth: cli_opts.auth,
            openapi: cli_opts.openapi,
            metrics: cli_opts.metrics,
            scheduler: false,
            events: false,
            grpc: cli_opts.grpc,
        }
    } else {
        prompt_options(name)?
    };

    generate_project(&opts)
}

fn prompt_options(name: &str) -> Result<ProjectOptions, Box<dyn std::error::Error>> {
    println!(
        "{} Creating a new R2E project: {}",
        "->".blue(),
        name.green()
    );
    println!();

    // Database selection
    let db_choices = &["None", "SQLite", "PostgreSQL", "MySQL"];
    let db_idx = Select::new()
        .with_prompt("Database")
        .items(db_choices)
        .default(0)
        .interact()?;
    let db = match db_idx {
        1 => Some(DbKind::Sqlite),
        2 => Some(DbKind::Postgres),
        3 => Some(DbKind::Mysql),
        _ => None,
    };

    // Features selection
    let feature_choices = &[
        "JWT/OIDC Authentication",
        "OpenAPI Documentation",
        "Prometheus Metrics",
        "Task Scheduling",
        "Event Bus",
        "gRPC Server",
    ];
    let selected = MultiSelect::new()
        .with_prompt("Select features (space to toggle, enter to confirm)")
        .items(feature_choices)
        .interact()?;

    Ok(ProjectOptions {
        name: name.to_string(),
        db,
        auth: selected.contains(&0),
        openapi: selected.contains(&1),
        metrics: selected.contains(&2),
        scheduler: selected.contains(&3),
        events: selected.contains(&4),
        grpc: selected.contains(&5),
    })
}

fn generate_project(opts: &ProjectOptions) -> Result<(), Box<dyn std::error::Error>> {
    let project_dir = Path::new(&opts.name);
    if project_dir.exists() {
        return Err(format!("Directory '{}' already exists", opts.name).into());
    }

    println!(
        "{} Creating new R2E project: {}",
        "->".blue(),
        opts.name.green()
    );

    fs::create_dir_all(project_dir.join("src/controllers"))?;
    fs::create_dir_all(project_dir.join("tests"))?;

    // 1. Cargo.toml
    fs::write(
        project_dir.join("Cargo.toml"),
        templates::project::cargo_toml(opts),
    )?;

    // 2. One canonical app source, included by the lib for tests and by
    //    app_main! in the binary tip crate for production and hot-reload.
    fs::write(
        project_dir.join("src/app.rs"),
        templates::project::app_rs(opts),
    )?;
    fs::write(project_dir.join("src/lib.rs"), templates::project::lib_rs())?;
    fs::write(project_dir.join("src/env.rs"), templates::project::env_rs())?;
    fs::write(
        project_dir.join("src/main.rs"),
        templates::project::main_rs(opts),
    )?;
    fs::write(
        project_dir.join("tests/app.rs"),
        templates::project::app_test(opts),
    )?;

    // 3. Hello controller
    fs::write(
        project_dir.join("src/controllers/hello.rs"),
        templates::project::hello_controller(),
    )?;
    fs::write(
        project_dir.join("src/controllers/mod.rs"),
        "pub mod hello;\n",
    )?;

    // 4. application.yaml
    fs::write(
        project_dir.join("application.yaml"),
        templates::project::application_yaml(opts),
    )?;

    // 5. Agent-facing docs: AGENTS.md is the source of truth, CLAUDE.md
    //    imports it so AI assistants stay on the idiomatic R2E path.
    fs::write(
        project_dir.join("AGENTS.md"),
        templates::project::agents_md(opts),
    )?;
    fs::write(
        project_dir.join("CLAUDE.md"),
        templates::project::claude_md(),
    )?;
    //    The version-matched R2E reference the two files route to, plus a
    //    Claude Code skill that points agents at it.
    super::llm_docs::export(&project_dir.join(super::llm_docs::DEFAULT_EXPORT_DIR))?;
    fs::create_dir_all(project_dir.join(".claude/skills/r2e"))?;
    fs::write(
        project_dir.join(".claude/skills/r2e/SKILL.md"),
        templates::project::r2e_skill_md(),
    )?;

    // 6. Migrations directory if DB selected
    if opts.db.is_some() {
        fs::create_dir_all(project_dir.join("migrations"))?;
    }

    // 7. gRPC scaffolding
    if opts.grpc {
        fs::create_dir_all(project_dir.join("proto"))?;
        fs::write(
            project_dir.join("proto/greeter.proto"),
            templates::project::greeter_proto(&opts.name),
        )?;
        fs::write(project_dir.join("build.rs"), templates::project::build_rs())?;
        fs::create_dir_all(project_dir.join("src/grpc"))?;
        fs::write(
            project_dir.join("src/grpc/mod.rs"),
            templates::project::grpc_mod_rs(),
        )?;
        fs::write(
            project_dir.join("src/grpc/greeter.rs"),
            templates::project::grpc_greeter_rs(&opts.name),
        )?;
    }

    // 8. .gitignore
    fs::write(project_dir.join(".gitignore"), "/target\n")?;

    println!(
        "{} Project '{}' created successfully!",
        "✓".green(),
        opts.name.green()
    );
    println!();
    println!("  cd {}", opts.name);
    println!("  cargo run     # serve");
    println!("  cargo test    # boots the same App via #[r2e::test]");
    println!();

    if opts.openapi {
        println!("  API docs: {}", "http://localhost:3000/docs".cyan());
    }
    println!("  Health:   {}", "http://localhost:3000/health".cyan());

    if opts.grpc {
        println!("  gRPC:     {}", "localhost:50051".cyan());
    }

    Ok(())
}
