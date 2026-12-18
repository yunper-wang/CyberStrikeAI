use std::process::ExitCode;

use agent_host::{Host, serve_http_with_token, serve_stdio, serve_stdio_bridged};
use tokio::net::TcpListener;

type MainResult = Result<(), Box<dyn std::error::Error>>;

fn boxed(error: impl std::error::Error + 'static) -> Box<dyn std::error::Error> {
    Box::new(error)
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let result: MainResult = match args.as_slice() {
        [] => match Host::from_env() {
            Ok(host) => serve_stdio(host).await.map_err(boxed),
            Err(error) => Err(boxed(error)),
        },
        [mode] if mode == "--stdio" => match Host::from_env() {
            Ok(host) => serve_stdio(host).await.map_err(boxed),
            Err(error) => Err(boxed(error)),
        },
        [mode] if mode == "--stdio-bridge" => serve_stdio_bridged().await.map_err(boxed),
        [mode, address] if mode == "--http" => match TcpListener::bind(address).await {
            Ok(listener) => match Host::from_env() {
                Ok(host) => {
                    eprintln!("agent-host listening on http://{address}");
                    let auth_token = std::env::var("AGENT_HOST_TOKEN").ok();
                    serve_http_with_token(listener, host, auth_token)
                        .await
                        .map_err(boxed)
                }
                Err(error) => Err(boxed(error)),
            },
            Err(error) => Err(boxed(error)),
        },
        _ => {
            eprintln!("usage: agent-host [--stdio | --stdio-bridge | --http <address>]");
            return ExitCode::from(2);
        }
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("agent-host stopped: {error}");
            ExitCode::FAILURE
        }
    }
}
