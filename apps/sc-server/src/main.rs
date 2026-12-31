use anyhow::{Context, Result, ensure};
use std::{env, net::SocketAddr};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let mut root = env::var_os("SC_SERVER_DIR").unwrap_or_else(|| "syncclip-server".into());
    let bind: SocketAddr = env::var("SC_LISTEN")
        .unwrap_or_else(|_| "127.0.0.1:8765".into())
        .parse()?;
    let mut endpoint = env::var("SC_ENDPOINT")
        .ok()
        .filter(|ep| !ep.trim().is_empty());
    let mut args = env::args().skip(1).peekable();
    if args.peek().is_some_and(|s| s == "invite") {
        args.next();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--home" => root = args.next().context("missing directory")?.into(),
                "--endpoint" => endpoint = Some(args.next().context("missing endpoint")?),
                _ => anyhow::bail!("usage: sc-server invite [--home DIR] [--endpoint HOST:PORT]"),
            }
        }
        ensure!(
            !bind.ip().is_unspecified() || endpoint.is_some(),
            "set --endpoint to a reachable host:port"
        );
        println!(
            "{}",
            sc_server::offline_invite(
                std::path::Path::new(&root),
                &endpoint.unwrap_or_else(|| bind.to_string())
            )?
        );
        return Ok(());
    }
    let mut peer = None;
    let mut supervised = false;
    let mut encrypted = false;
    for arg in args {
        if arg == "--encrypted" {
            encrypted = true;
        } else if arg == "--supervised" {
            supervised = true;
        } else if let Some(path) = arg.strip_prefix("--peer-cas-readonly-dir=") {
            ensure!(!path.is_empty(), "missing CAS directory");
            peer = Some(std::path::PathBuf::from(path));
        } else {
            anyhow::bail!("unexpected server argument");
        }
    }
    ensure!(
        supervised || !bind.ip().is_unspecified() || endpoint.is_some(),
        "set SC_ENDPOINT to a reachable host:port for wildcard listeners"
    );
    let server = if encrypted {
        sc_server::run_encrypted(root, bind).await?
    } else {
        sc_server::run_with_peer(root, bind, peer.as_deref()).await?
    };
    let endpoint = endpoint.unwrap_or_else(|| server.address.to_string());
    eprintln!("Listening on https://{}", server.address);
    if supervised {
        tokio::select! {result=server.supervise()=>result?,signal=tokio::signal::ctrl_c()=>signal?}
    } else {
        let count = env::var("SC_PAIR_CODES")
            .unwrap_or_else(|_| "1".into())
            .parse::<usize>()?;
        for _ in 0..count {
            println!("{}", server.pairing_uri(&endpoint).await?);
        }
        tokio::signal::ctrl_c().await?;
    }
    server.shutdown().await
}
