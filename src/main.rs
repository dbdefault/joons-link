use std::process::ExitCode;

use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use tracing_subscriber::{EnvFilter, prelude::*};

use joons_link::mcp::serve_stdio;
use joons_link::tools;
use joons_link::{MODULE, REVISION};

#[derive(Parser)]
#[command(name = "joons-link", version = REVISION, about = MODULE)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Report phone link status.
    Status {
        #[arg(long)]
        device: Option<String>,
        #[arg(long)]
        timeout_ms: Option<u64>,
    },
    /// Diagnose config, endpoint and relay health.
    Diagnose {
        #[arg(long)]
        device: Option<String>,
    },
    /// List registered phones (never tokens).
    Devices,
    /// Submit one phone app action through the relay.
    Call {
        action: String,
        /// Action parameters as a JSON object.
        #[arg(long, default_value = "{}")]
        params: String,
        #[arg(long)]
        device: Option<String>,
        #[arg(long)]
        timeout_ms: Option<u64>,
    },
    /// Run the MCP server over stdio.
    Serve,
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    // rmcp logs full request/response bodies, including errors at WARN.
    // A verbose environment setting must not re-enable those events.
    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::filter::filter_fn(|meta| {
            meta.target().split("::").next() != Some("rmcp")
                && !meta
                    .module_path()
                    .is_some_and(|path| path.starts_with("rmcp::"))
        }))
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .with_target(false),
        )
        .try_init();
}

#[tokio::main]
async fn main() -> ExitCode {
    init_tracing();
    let cli = Cli::parse();
    let is_call = matches!(&cli.command, Command::Call { .. });
    let result = match cli.command {
        Command::Status { device, timeout_ms } => {
            tools::status(device.as_deref(), timeout_ms).await
        }
        Command::Diagnose { device } => tools::diagnose(device.as_deref()).await,
        Command::Devices => tools::devices(),
        Command::Call {
            action,
            params,
            device,
            timeout_ms,
        } => {
            let params: Value = match serde_json::from_str(&params) {
                Ok(value @ Value::Object(_)) => value,
                _ => {
                    eprintln!("error: --params must be a JSON object");
                    return ExitCode::FAILURE;
                }
            };
            tools::call_phone(&action, params, device.as_deref(), timeout_ms).await
        }
        Command::Serve => {
            return match serve_stdio().await {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("error: mcp server error: {e}");
                    ExitCode::FAILURE
                }
            };
        }
    };
    match result {
        Ok(value) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&value).unwrap_or_else(|_| json!(null).to_string())
            );
            completed_exit(is_call, &value)
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn completed_exit(is_call: bool, value: &Value) -> ExitCode {
    if is_call && value.get("ok").and_then(Value::as_bool) == Some(false) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
#[test]
fn phone_failure_is_nonzero_only_for_call() {
    assert_eq!(
        completed_exit(true, &json!({"ok":false})),
        ExitCode::FAILURE
    );
    assert_eq!(
        completed_exit(false, &json!({"ok":false})),
        ExitCode::SUCCESS
    );
    assert_eq!(completed_exit(true, &json!({"ok":true})), ExitCode::SUCCESS);
}
