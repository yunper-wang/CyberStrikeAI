use std::process::ExitCode;

use agent_host::{Host, serve_http_with_token, serve_stdio};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> ExitCode {
    let host = match Host::from_env() {
        Ok(host) => host,
        Err(error) => {
            eprintln!("failed to initialize agent host: {error}");
            return ExitCode::FAILURE;
        }
    };

    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let result = match args.as_slice() {
        [] => serve_stdio(host).await,
        [mode] if mode == "--stdio" => serve_stdio(host).await,
        [mode, address] if mode == "--http" => match TcpListener::bind(address).await {
            Ok(listener) => {
                eprintln!("agent-host listening on http://{address}");
                let auth_token = std::env::var("AGENT_HOST_TOKEN").ok();
                serve_http_with_token(listener, host, auth_token)
                    .await
                    .map_err(Into::into)
            }
            Err(error) => Err(error.into()),
        },
        _ => {
            eprintln!("usage: agent-host [--stdio | --http <address>]");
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
