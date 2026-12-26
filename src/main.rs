mod backend;
mod capabilities;
mod doctor;
#[cfg(test)]
mod dst;
mod framing;
mod gate;
mod host;
mod index_cache;
mod lifecycle;
mod mcp;
mod recovery;
mod toolchain;

use std::path::PathBuf;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};

#[derive(Parser)]
#[command(version, about = "A Rust host for the Lean language server")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    #[command(hide = true)]
    IndexCache {
        #[arg(long)]
        commit: bool,
        #[arg(long)]
        prepare_temp: bool,
        #[arg(long)]
        payload: Option<PathBuf>,
        #[arg(long)]
        expected_key: Option<String>,
        #[arg(long)]
        parent_pid: Option<u32>,
    },
    /// Manage and run the LSP server host
    Server {
        #[command(subcommand)]
        command: ServerCommand,
    },
    /// Start the LSP host over stdio (short for `server run-server`)
    Serve(ServeOptions),
    /// Serve Lean workspace tools over newline-delimited MCP stdio
    Mcp(ServeOptions),
    /// Check the backend, the project toolchain and the index cache
    Doctor {
        #[command(flatten)]
        backend: BackendOptions,
    },
}

#[derive(Args)]
struct BackendOptions {
    /// Path to the native Lean backend executable.
    /// Defaults to LEANSAIL_BACKEND, then leansail-backend next to leansail, then on PATH
    #[arg(long)]
    backend: Option<PathBuf>,
}

#[derive(Args)]
struct ServeOptions {
    #[command(flatten)]
    backend: BackendOptions,
    /// Maximum time in milliseconds to drain and stop the backend after exit or stdin EOF
    #[arg(long, default_value_t = 5_000, value_parser = clap::value_parser!(u64).range(1..))]
    shutdown_timeout_ms: u64,
}

#[derive(Subcommand)]
enum ServerCommand {
    /// Start the LSP host over stdio and supervise the native Lean backend
    RunServer(ServeOptions),
}

fn serve(options: ServeOptions) -> std::io::Result<i32> {
    let (path, _) = backend::find(options.backend.backend)?;
    host::run(&path, Duration::from_millis(options.shutdown_timeout_ms))
}

fn main() -> std::process::ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            let code = if error.use_stderr() { 252 } else { 0 };
            let _ = error.print();
            return std::process::ExitCode::from(code);
        }
    };
    let result = match cli.command {
        Command::Server {
            command: ServerCommand::RunServer(options),
        }
        | Command::Serve(options) => serve(options),
        Command::Mcp(options) => mcp::run(options),
        Command::Doctor { backend } => doctor::run(backend.backend),
        Command::IndexCache {
            commit,
            prepare_temp,
            payload,
            expected_key,
            parent_pid,
        } => index_cache::run(index_cache::Options {
            commit,
            prepare_temp,
            payload,
            expected_key,
            parent_pid,
        }),
    };
    match result {
        Ok(code) => std::process::ExitCode::from(u8::try_from(code).unwrap_or(255)),
        Err(error) => {
            eprintln!("leansail: {error}");
            std::process::ExitCode::from(255)
        }
    }
}
