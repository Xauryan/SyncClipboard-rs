use anyhow::{Result, ensure};
use std::{env, net::SocketAddr};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let root = env::var_os("SC_SERVER_DIR").unwrap_or_else(|| "syncclip-server".into());
    let bind: SocketAddr = env::var("SC_LISTEN")
        .unwrap_or_else(|_| "127.0.0.1:8765".into())
        .parse()?;
    let endpoint = env::var("SC_ENDPOINT")
        .ok()
        .filter(|ep| !ep.trim().is_empty());
    ensure!(
        !bind.ip().is_unspecified() || endpoint.is_some(),
        "set SC_ENDPOINT to a reachable host:port when SC_LISTEN uses a wildcard address"
    );
    let mut peer = None;
    let mut supervised = false;
    let mut encrypted = false;
    for arg in env::args().skip(1) {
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
    let server = if encrypted {
        sc_server::run_encrypted(root, bind).await?
    } else {
        sc_server::run_with_peer(root, bind, peer.as_deref()).await?
    };
    let endpoint = endpoint.unwrap_or_else(|| server.address.to_string());
    eprintln!("Listening on https://{}", server.address);
    // One single-use invitation per requested device. Never log issued Bearer tokens.
    let count = env::var("SC_PAIR_CODES")
        .unwrap_or_else(|_| "1".into())
        .parse::<usize>()?;
    for _ in 0..count {
        println!("{}", server.pairing_uri(&endpoint).await?);
    }
    if supervised {
        let (stop, closed) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            use std::io::Read;
            let _ = std::io::stdin().read(&mut [0]);
            let _ = stop.send(());
        });
        tokio::select! {_=closed=>{},signal=tokio::signal::ctrl_c()=>signal?}
    } else {
        tokio::signal::ctrl_c().await?;
    }
    server.shutdown().await
}
