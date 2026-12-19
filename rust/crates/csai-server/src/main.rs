use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Command;

use csai_server::{AppConfig, AppState, router};
use tokio::net::TcpListener;

struct Arguments {
    config: PathBuf,
    host: Option<String>,
    port: Option<u16>,
}

impl Default for Arguments {
    fn default() -> Self {
        Self {
            config: PathBuf::from("config.yaml"),
            host: None,
            port: None,
        }
    }
}

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("csai-server: {error}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), String> {
    let arguments = parse_arguments()?;
    let mut config = AppConfig::load_or_default(&arguments.config)
        .map_err(|error| error.to_string())?;
    if let Some(host) = arguments.host {
        config.server.host = host;
    }
    if let Some(port) = arguments.port {
        config.server.port = port;
    }
    let state = AppState::new(config.clone())
        .await
        .map_err(|error| error.to_string())?;
    let requested_password = std::env::var("CSAI_ADMIN_PASSWORD").ok();
    if let Some(password) = state
        .auth
        .bootstrap_admin(requested_password.as_deref())
        .await
        .map_err(|error| error.to_string())?
    {
        if requested_password.is_none() {
            eprintln!("Initial admin account: admin");
            eprintln!("Initial admin password: {password}");
            eprintln!("Change this password after the first login.");
        } else {
            eprintln!("Initial admin account created from CSAI_ADMIN_PASSWORD.");
        }
    }

    let host = if config.server.host.trim().is_empty() {
        "0.0.0.0".to_owned()
    } else {
        config.server.host.trim().to_owned()
    };
    let port = if config.server.port == 0 {
        8080
    } else {
        config.server.port
    };
    let address: SocketAddr = format!("{host}:{port}")
        .parse()
        .map_err(|error| format!("invalid listen address {host}:{port}: {error}"))?;
    let listener = TcpListener::bind(address)
        .await
        .map_err(|error| format!("failed to listen on {address}: {error}"))?;
    let local_address = listener
        .local_addr()
        .map_err(|error| format!("failed to read listen address: {error}"))?;
    eprintln!(
        "CyberStrikeAI Rust server listening on http://{local_address} (database: {})",
        config.database.path
    );
    let mut restart_rx = state.lifecycle.subscribe_restart();
    axum::serve(listener, router(state.clone()))
        .with_graceful_shutdown(async move {
            tokio::select! {
                _ = shutdown_signal() => {}
                _ = async {
                    while !*restart_rx.borrow() {
                        if restart_rx.changed().await.is_err() {
                            break;
                        }
                    }
                } => {}
            }
        })
        .await
        .map_err(|error| format!("HTTP server failed: {error}"))?;
    if state.lifecycle.restart_requested() {
        restart_process()?;
    }
    Ok(())
}

fn restart_process() -> Result<(), String> {
    let executable = std::env::current_exe()
        .map_err(|error| format!("failed to resolve current executable: {error}"))?;
    let mut command = Command::new(&executable);
    command.args(std::env::args_os().skip(1));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let error = command.exec();
        Err(format!(
            "failed to restart {}: {error}",
            executable.display()
        ))
    }
    #[cfg(not(unix))]
    {
        command
            .spawn()
            .map_err(|error| format!("failed to restart {}: {error}", executable.display()))?;
        std::process::exit(0);
    }
}

fn parse_arguments() -> Result<Arguments, String> {
    let mut parsed = Arguments::default();
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--config" => {
                parsed.config = PathBuf::from(
                    arguments
                        .next()
                        .ok_or_else(|| "--config requires a path".to_owned())?,
                );
            }
            "--host" => {
                parsed.host = Some(
                    arguments
                        .next()
                        .ok_or_else(|| "--host requires a value".to_owned())?,
                );
            }
            "--port" => {
                let value = arguments
                    .next()
                    .ok_or_else(|| "--port requires a value".to_owned())?;
                parsed.port = Some(
                    value
                        .parse()
                        .map_err(|_| format!("invalid port: {value}"))?,
                );
            }
            "-h" | "--help" => {
                println!(
                    "Usage: csai-server [--config config.yaml] [--host HOST] [--port PORT]\n\
                     Environment: CSAI_ADMIN_PASSWORD (initial admin password)"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(parsed)
}

async fn shutdown_signal() {
    let interrupt = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = interrupt => {}
        _ = terminate => {}
    }
}
