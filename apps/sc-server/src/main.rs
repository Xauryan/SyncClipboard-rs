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
    if args.peek().is_some_and(|s| s == "create-space") {
        args.next();
        let mut owner = None;
        let mut encrypted = false;
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--home" => root = args.next().context("missing directory")?.into(),
                "--account" => owner = Some(args.next().context("missing account")?),
                "--encrypted" => encrypted = true,
                _ => anyhow::bail!(
                    "usage: sc-server create-space --account USER [--encrypted] [--home DIR]"
                ),
            }
        }
        let sid = sc_server::create_space(
            std::path::Path::new(&root),
            &owner.context("missing --account USER")?,
            encrypted,
        )?;
        println!("{}", hex::encode(sid.0));
        return Ok(());
    }
    let mut peer = None;
    let mut supervised = false;
    let mut encrypted = false;
    let mut web_once = false;
    for arg in args {
        if arg == "--encrypted" {
            encrypted = true;
        } else if arg == "--webui-once" {
            web_once = true;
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
    let home = std::path::Path::new(&root);
    let server = if encrypted {
        sc_server::run_encrypted(home, bind).await?
    } else {
        sc_server::run_with_peer(home, bind, peer.as_deref()).await?
    };
    let endpoint = endpoint.unwrap_or_else(|| server.address.to_string());
    eprintln!("Listening on https://{}", server.address);
    if let Some(addr) = server.web_address {
        eprintln!("WebUI listening on {addr}");
    }
    if web_once {
        use std::io::Write;
        let link = server.open_local_webui().await?;
        let mut file = tempfile::Builder::new()
            .prefix("webui-")
            .suffix(".url")
            .tempfile_in(home)?;
        writeln!(file, "{link}")?;
        eprintln!("One-time WebUI link in {}", file.path().display());
        // Dropping the private file removes it on expiry or normal shutdown.
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            drop(file);
        });
    }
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
