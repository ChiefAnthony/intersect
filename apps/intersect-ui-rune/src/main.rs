#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use intersect_ui_rune::launcher::{
    DaemonCommand, LaunchEnv, LaunchFlags, ResolvedEndpoint, daemon_binary, offline_scene,
    resolve_endpoint,
};
use intersect_ui_rune::transport::WorkspaceTransport;
use intersect_ui_rune::transport::daemon_rpc::{DaemonEndpoint, DaemonRpcTransport};
use intersect_ui_rune::transport::fixture::FixtureTransport;
use intersect_ui_rune::{app_spec, configure_initial_transport};

#[derive(Debug, Parser)]
#[command(
    name = "intersect-ui-rune",
    about = "Intersect native Rune desktop client (passes remaining flags to Rune tooling)"
)]
struct Cli {
    /// Vault directory (default: $INTERSECT_VAULT, then ~/.intersect/vault)
    #[arg(long)]
    vault: Option<PathBuf>,

    /// Start with a deterministic in-process fixture scenario
    /// (prompt_reason, flaw_spotter, teach_back, skill_map, placement_review, debrief, sandbox_exercise, excerpt_interrogation, paused)
    #[arg(long)]
    fixture: Option<String>,

    /// Connect to an intersect-daemon JSON-RPC + NDJSON Unix socket
    #[arg(long)]
    daemon_socket: Option<PathBuf>,

    /// Spawn `intersect daemon --stdio` as a child process and talk over its pipes
    #[arg(long)]
    stdio: bool,

    /// Remaining flags forwarded verbatim to Rune (--snap, --tree, --scene, --size, ...)
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    rune_args: Vec<String>,
}

fn main() {
    // Split known app flags from Rune tooling flags so `--snap`, `--tree`, `--scene`,
    // etc. can appear in any position on the command line.
    let raw_args: Vec<String> = std::env::args().collect();
    let mut app_args = vec![raw_args[0].clone()];
    let mut rune_args = vec![raw_args[0].clone()];

    let mut i = 1;
    while i < raw_args.len() {
        let arg = &raw_args[i];
        match arg.as_str() {
            "--fixture" | "--daemon-socket" | "--vault" => {
                app_args.push(arg.clone());
                if i + 1 < raw_args.len() {
                    app_args.push(raw_args[i + 1].clone());
                    i += 2;
                } else {
                    i += 1;
                }
            }
            "--stdio" => {
                app_args.push(arg.clone());
                i += 1;
            }
            s if s.starts_with("--fixture=")
                || s.starts_with("--daemon-socket=")
                || s.starts_with("--vault=") =>
            {
                app_args.push(arg.clone());
                i += 1;
            }
            _ => {
                rune_args.push(arg.clone());
                i += 1;
            }
        }
    }

    let cli = Cli::parse_from(app_args);

    let flags = LaunchFlags {
        vault: cli.vault,
        daemon_socket: cli.daemon_socket,
        stdio: cli.stdio,
        fixture: cli.fixture.or_else(|| offline_scene(&rune_args)),
    };
    let env = LaunchEnv::from_process();

    let transport: Arc<dyn WorkspaceTransport> = match resolve_endpoint(&flags, &env) {
        ResolvedEndpoint::Fixture { scene } => Arc::new(FixtureTransport::new(&scene)),
        ResolvedEndpoint::Socket { path, vault } => {
            let command = Some(DaemonCommand::socket(daemon_binary(&env), &vault, &path));
            Arc::new(DaemonRpcTransport::connect(DaemonEndpoint::UnixSocket {
                path,
                command,
            }))
        }
        ResolvedEndpoint::Stdio { vault } => {
            let command = DaemonCommand::stdio(daemon_binary(&env), &vault);
            Arc::new(DaemonRpcTransport::connect(DaemonEndpoint::Stdio {
                command,
            }))
        }
    };

    configure_initial_transport(transport);
    intersect_ui_rune::theme::register_fonts();
    rune::App::new(app_spec())
        .chrome(rune::Chrome {
            traffic_lights: Some(intersect_ui_rune::theme::layout::TRAFFIC_LIGHTS),
            ..rune::Chrome::DEFAULT
        })
        .args(rune_args)
        .run();
}
