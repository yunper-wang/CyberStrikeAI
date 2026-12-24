use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Command;

use axum_server::Handle;
use csai_server::{AppConfig, AppState, router};
use tokio::net::TcpListener;

struct Arguments {
    config: PathBuf,
    host: Option<String>,
    port: Option<u16>,
    http: bool,
    https: bool,
    reset_admin_password: bool,
    restore_backup: Option<PathBuf>,
    restore_to: Option<PathBuf>,
    restore_passphrase: Option<String>,
}

impl Default for Arguments {
    fn default() -> Self {
        Self {
            config: PathBuf::from("config.yaml"),
            host: None,
            port: None,
            http: false,
            https: false,
            reset_admin_password: false,
            restore_backup: None,
            restore_to: None,
            restore_passphrase: None,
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
    let mut arguments = parse_arguments()?;
    if let Some(backup_path) = arguments.restore_backup.as_deref() {
        let destination = arguments
            .restore_to
            .as_deref()
            .ok_or_else(|| "--restore-backup requires --restore-to <empty-directory>".to_owned())?;
        let passphrase = arguments
            .restore_passphrase
            .clone()
            .or_else(|| std::env::var("CSAI_BACKUP_PASSPHRASE").ok())
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| {
                "--restore-backup requires --restore-passphrase or CSAI_BACKUP_PASSPHRASE"
                    .to_owned()
            })?;
        let report =
            csai_server::backup::restore_backup_file(backup_path, &passphrase, destination)
                .map_err(|error| error.to_string())?;
        println!(
            "{}",
            serde_json::to_string_pretty(&report)
                .map_err(|error| format!("failed to encode restore report: {error}"))?
        );
        return Ok(());
    }
    if arguments.restore_to.is_some() || arguments.restore_passphrase.is_some() {
        return Err("--restore-to and --restore-passphrase require --restore-backup".into());
    }
    let restart_executable = std::env::current_exe()
        .map_err(|error| format!("failed to resolve current executable: {error}"))?;
    if !arguments.http && !arguments.https {
        let environment_https = environment_flag("CYBERSTRIKE_HTTPS")?;
        let environment_http = environment_flag("CYBERSTRIKE_HTTP")?;
        if environment_https && environment_http {
            return Err("CYBERSTRIKE_HTTP and CYBERSTRIKE_HTTPS cannot both be enabled".into());
        }
        arguments.https = environment_https;
        arguments.http = environment_http;
    }
    let mut config =
        AppConfig::load_or_default(&arguments.config).map_err(|error| error.to_string())?;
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
    if arguments.reset_admin_password {
        let generated = state
            .auth
            .reset_admin_password(requested_password.as_deref())
            .await
            .map_err(|error| error.to_string())?;
        println!("Admin password reset for account: admin");
        // 打印实际命中的 config/database 绝对路径（2026-12-23）：在错误
        // 目录运行 reset 时 config 缺失会静默用默认相对路径新建空库并报
        // 成功，运行中服务用的却是另一份 DB，新密码必然被拒——路径对不上
        // 一眼可见。服务启动日志同样打印 database 路径，可直接比对。
        let absolutize = |path: &std::path::Path| {
            if path.is_absolute() {
                path.to_path_buf()
            } else {
                std::env::current_dir()
                    .unwrap_or_default()
                    .join(path)
            }
        };
        println!(
            "Config file: {}",
            absolutize(&arguments.config).display()
        );
        if !arguments.config.exists() {
            eprintln!(
                "WARNING: config file does not exist; default settings and a                  possibly new database were used. Run from the project                  directory or pass --config <path> matching the running server."
            );
        }
        println!(
            "Database: {}",
            absolutize(std::path::Path::new(&config.database.path)).display()
        );
        if requested_password.is_some() {
            println!(
                "Password source: CSAI_ADMIN_PASSWORD environment variable                  (value not printed)."
            );
        } else {
            println!("New admin password: {generated}");
        }
        return Ok(());
    }
    csai_server::robot_background::start_background_tasks(&state);
    csai_server::asm::start_background_worker(&state);
    csai_server::external_mcp_manager::start_background_tasks(&state);
    csai_server::server::start_batch_scheduler(&state);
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
    let tls = csai_server::tls::prepare_tls(
        &config.server,
        &arguments.config,
        arguments.https,
        arguments.http,
    )
    .await?;
    let standard_listener = std::net::TcpListener::bind(address)
        .map_err(|error| format!("failed to listen on {address}: {error}"))?;
    let local_address = standard_listener
        .local_addr()
        .map_err(|error| format!("failed to read listen address: {error}"))?;
    let restart_rx = state.lifecycle.subscribe_restart();
    if let Err(error) = csai_server::plugin::start_runtime(state.clone()).await {
        eprintln!("Plugin runtime is unavailable: {error}");
    }
    csai_server::c2::start_watchdog(state.clone());
    if let Some(rustls) = tls {
        if config.server.tls_http_redirect {
            eprintln!(
                "CyberStrikeAI Rust server listening on https://{local_address} with same-port HTTP redirect (database: {})",
                config.database.path
            );
            standard_listener
                .set_nonblocking(true)
                .map_err(|error| format!("failed to configure listener: {error}"))?;
            let listener = TcpListener::from_std(standard_listener)
                .map_err(|error| format!("failed to adopt listener: {error}"))?;
            let listener = csai_server::tls::MultiplexListener::new(listener, rustls);
            let app = csai_server::tls::https_redirect_router(router(state.clone()), port);
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<csai_server::tls::ConnectionSecurity>(),
            )
            .with_graceful_shutdown(wait_for_shutdown(restart_rx))
            .await
            .map_err(|error| format!("HTTPS redirect server failed: {error}"))?;
        } else {
            eprintln!(
                "CyberStrikeAI Rust server listening on https://{local_address} (database: {})",
                config.database.path
            );
            let handle = Handle::new();
            let shutdown_handle = handle.clone();
            tokio::spawn(async move {
                wait_for_shutdown(restart_rx).await;
                shutdown_handle.graceful_shutdown(Some(csai_server::tls::TLS_SHUTDOWN_GRACE));
            });
            axum_server::from_tcp_rustls(standard_listener, rustls)
                .handle(handle)
                .serve(
                    router(state.clone())
                        .into_make_service_with_connect_info::<std::net::SocketAddr>(),
                )
                .await
                .map_err(|error| format!("HTTPS server failed: {error}"))?;
        }
    } else {
        standard_listener
            .set_nonblocking(true)
            .map_err(|error| format!("failed to configure listener: {error}"))?;
        let listener = TcpListener::from_std(standard_listener)
            .map_err(|error| format!("failed to adopt listener: {error}"))?;
        eprintln!(
            "CyberStrikeAI Rust server listening on http://{local_address} (database: {})",
            config.database.path
        );
        axum::serve(
            listener,
            router(state.clone())
                .into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
            .with_graceful_shutdown(wait_for_shutdown(restart_rx))
            .await
            .map_err(|error| format!("HTTP server failed: {error}"))?;
    }
    csai_server::plugin::stop_runtime(&state).await;
    csai_server::c2::stop_watchdog(&state);
    if state.lifecycle.restart_requested() {
        restart_process(restart_executable)?;
    }
    Ok(())
}

fn restart_process(executable: PathBuf) -> Result<(), String> {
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
            "--http" => parsed.http = true,
            "--https" => parsed.https = true,
            "--reset-admin-password" => parsed.reset_admin_password = true,
            "--restore-backup" => {
                parsed.restore_backup =
                    Some(PathBuf::from(arguments.next().ok_or_else(|| {
                        "--restore-backup requires a path".to_owned()
                    })?));
            }
            "--restore-to" => {
                parsed.restore_to = Some(PathBuf::from(
                    arguments
                        .next()
                        .ok_or_else(|| "--restore-to requires a path".to_owned())?,
                ));
            }
            "--restore-passphrase" => {
                parsed.restore_passphrase = Some(
                    arguments
                        .next()
                        .ok_or_else(|| "--restore-passphrase requires a value".to_owned())?,
                );
            }
            "-h" | "--help" => {
                println!(
                    "Usage: csai-server [--config config.yaml] [--host HOST] [--port PORT] [--http|--https] [--reset-admin-password]\n\
                     Offline restore: csai-server --restore-backup FILE --restore-to EMPTY_DIR [--restore-passphrase PASS]\n\
                     Environment: CSAI_ADMIN_PASSWORD, CYBERSTRIKE_HTTP, CYBERSTRIKE_HTTPS, CSAI_BACKUP_PASSPHRASE"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(parsed)
}

fn environment_flag(name: &str) -> Result<bool, String> {
    match std::env::var(name) {
        Ok(value) => match value.trim().to_ascii_lowercase().as_str() {
            "" | "0" | "false" | "no" | "off" => Ok(false),
            "1" | "true" | "yes" | "on" => Ok(true),
            _ => Err(format!("{name} must be a boolean value")),
        },
        Err(std::env::VarError::NotPresent) => Ok(false),
        Err(std::env::VarError::NotUnicode(_)) => Err(format!("{name} is not valid UTF-8")),
    }
}

async fn wait_for_shutdown(mut restart_rx: tokio::sync::watch::Receiver<bool>) {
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
