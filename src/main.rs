//! Routewise: loopback OpenAI-compatible router.
//!
//! `routewise [serve|route|install|dashboard-user|build-matrix|setup-token|import-outcomes]`;
//! serving is the default so existing supervisors keep working.

// `Failure` carries an error type, HTTP status, detail and upstream message;
// it is cold-path only, so boxing it everywhere buys nothing.
#![allow(
    clippy::result_large_err,
    clippy::too_many_arguments,
    clippy::type_complexity
)]

mod auth_health;
mod apikey;
mod catalog;
mod claude_usage;
mod claude_worker;
mod clients;
mod client_tokens;
mod client_progress;
mod credentials;
mod custom;
mod acp;
mod codex;
mod dashboard_users;
mod device_login;
mod doctor;
mod evolution;
mod go;
mod compaction;
mod handoff;
mod http;
mod inference;
mod install;
mod ledger;
mod live_events;
mod storage;
mod orchestration_scheduler;
mod management;
mod orchestration_control;
mod orchestration_compat;
mod orchestration_dag;
mod orchestration_runtime;
mod matrix;
mod paths;
mod pool;
mod proc;
mod providers;
mod flow;
mod flow_history;
mod proxy;
mod router;
mod server;
mod skill_bridge;
mod util;
mod vision;
mod validate;

use std::sync::Arc;

const COMMANDS: [(&str, &str); 9] = [
    ("serve", "Run the loopback provider (default)"),
    ("route", "Route one turn via Jev"),
    (
        "install",
        "Optional: register the provider with Hermes and/or OpenCode",
    ),
    (
        "dashboard-user",
        "List dashboard accounts or set a password",
    ),
    ("build-matrix", "Rebuild the capability matrix"),
    ("setup-token", "Initialize the private server file (not a client key)"),
    ("doctor", "Show which providers can serve requests here (no secrets)"),
    ("import-outcomes", "Offline import of Hermes sessions into outcomes"),
    ("version", "Print the version"),
];

fn usage() {
    println!("usage: routewise [-h] {{serve,route,install,dashboard-user,build-matrix,setup-token,doctor,import-outcomes,version}} ...\n");
    println!("Routewise — loopback OpenAI-compatible router\n\npositional arguments:");
    for (name, help) in COMMANDS {
        println!("    {:<16}{}", name, help);
    }
}

fn serve(argv: &[String]) -> i32 {
    let mut port = install::PORT;
    let mut it = argv.iter();
    while let Some(arg) = it.next() {
        let value = if arg == "--port" {
            it.next().cloned()
        } else if let Some(v) = arg.strip_prefix("--port=") {
            Some(v.to_string())
        } else {
            eprintln!("routewise serve: error: unrecognized arguments: {}", arg);
            return 2;
        };
        match value.and_then(|v| v.parse::<u16>().ok()) {
            Some(p) => port = p,
            None => {
                eprintln!("routewise serve: error: argument --port: invalid int value");
                return 2;
            }
        }
    }
    let app = match server::build_app(port) {
        Ok(app) => Arc::new(app),
        Err(e) => {
            eprintln!("routewise serve: {}", e);
            return 1;
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("routewise serve: cannot start runtime: {}", e);
            return 1;
        }
    };
    flow_history::start_cleanup();
    match runtime.block_on(server::serve(app)) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("routewise serve: {}", e);
            1
        }
    }
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    // Bare arguments belong to `serve` unless a subcommand or a route/install flag is present.
    let (name, rest): (&str, &[String]) = match argv.first().map(String::as_str) {
        Some("--version" | "-V") => ("version", &argv[1..]),
        Some(first) if COMMANDS.iter().any(|(n, _)| *n == first) => (first, &argv[1..]),
        _ if argv.iter().any(|a| {
            [
                "--session",
                "--prompt-file",
                "--harness",
                "--run",
                "--decision-only",
            ]
            .contains(&a.as_str())
        }) =>
        {
            ("route", &argv[..])
        }
        _ if argv.iter().any(|a| a == "--hermes" || a == "--opencode") => ("install", &argv[..]),
        _ => ("serve", &argv[..]),
    };
    if name == "serve"
        && rest
            .first()
            .map(|a| a == "-h" || a == "--help")
            .unwrap_or(false)
    {
        usage();
        return;
    }
    let code = match name {
        "serve" => serve(rest),
        "route" => router::main(rest),
        "install" => install::main(rest),
        "dashboard-user" => dashboard_users::cli(rest),
        "build-matrix" => matrix::cli(rest, &proxy::openrouter_key()),
        "setup-token" => match install::setup_token() {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("routewise setup-token: {}", e);
                1
            }
        },
        "doctor" => doctor::main(rest),
        "import-outcomes" => evolution::importer::cli(rest),
        "version" => {
            println!("routewise {}", env!("CARGO_PKG_VERSION"));
            0
        }
        _ => unreachable!("command table covers every name"),
    };
    std::process::exit(code);
}
