#![forbid(unsafe_code)]
//! `swink-tui-remote` — run the swink-agent TUI against a remote agent.
//!
//! Connects to a `swink-agentd` Unix socket and drives the stock terminal UI
//! through [`RemoteTransport`]. The agent (model, tools, approval policy)
//! is configured entirely on the server side.
#![allow(deprecated)]

use std::path::PathBuf;

use clap::Parser;
use swink_agent_tui::{App, TuiConfig, init_cli, restore_terminal, setup_terminal};
use swink_agent_tui_remote::RemoteTransport;

/// Terminal UI for a swink-agent served over JSON-RPC.
#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// Path to the swink-agentd Unix socket (e.g. /tmp/swink.sock).
    socket: PathBuf,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();

    let _guard = init_cli("swink-tui-remote", "swink-tui-remote.log");

    // Connect before entering raw mode so connection errors print cleanly.
    let transport = RemoteTransport::connect(&args.socket)
        .await
        .map_err(|e| format!("cannot connect to {}: {e}", args.socket.display()))?;

    let mut terminal = setup_terminal()?;
    let mut app = App::new(TuiConfig::load()).with_transport(Box::new(transport));
    let result = app.run(&mut terminal).await;
    restore_terminal()?;
    result
}
