use anyhow::{Context, Result};
use argon2::{Argon2, PasswordHash, PasswordVerifier};
use std::{path::Path, process::Command};

fn command(root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sc-server"));
    cmd.env("SC_SERVER_DIR", root)
        .env("SC_LISTEN", "127.0.0.1:0")
        .env_remove("SC_WEBUI_LISTEN")
        .env_remove("SC_ADMIN_RESET")
        .env_remove("SC_ADMIN_PASSWORD")
        .env_remove("SC_WEBUI_REUSE_TLS")
        .env_remove("SC_WEBUI_BEHIND_PROXY")
        .env_remove("SC_WEBUI_TLS_CERT")
        .env_remove("SC_WEBUI_TLS_KEY");
    cmd
}

#[test]
fn provision_reset_and_add_a_second_space_without_replacing_the_primary() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("home");
    let launch = |password: &str, reset: bool| -> Result<String> {
        let output = command(&root)
            .arg("--supervised")
            .arg("--webui-once")
            .env("SC_ADMIN_USER", "owner")
            .env("SC_ADMIN_PASSWORD", password)
            .env("SC_ADMIN_RESET", if reset { "1" } else { "0" })
            .output()?;
        assert!(output.status.success());
        for bytes in [&output.stdout, &output.stderr] {
            let text = String::from_utf8_lossy(bytes);
            assert!(!text.contains(password) && !text.contains("#login="));
        }
        let db = sc_storage::open(root.join("server.db"))?;
        Ok(db.query_row(
            "SELECT password_hash FROM accounts WHERE username='owner'",
            [],
            |r| r.get(0),
        )?)
    };
    let first = launch("only-for-test-1", false)?;
    assert!(first.starts_with("$argon2id$"));
    assert_eq!(first, launch("only-for-test-2", false)?);
    let changed = launch("only-for-test-2", true)?;
    assert_ne!(changed, first);
    Argon2::default().verify_password(b"only-for-test-2", &PasswordHash::new(&changed)?)?;
    let initial = sc_server::offline_invite(&root, "localhost:8765")?;
    let output = command(&root)
        .args(["create-space", "--account", "owner", "--encrypted"])
        .output()?;
    assert!(output.status.success());
    let vault = std::str::from_utf8(&output.stdout)?.trim();
    assert_eq!(vault.len(), 32);
    let db = sc_storage::open(root.join("server.db"))?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM spaces WHERE account_id=1", [], |r| {
            r.get::<_, i64>(0)
        })?,
        2
    );
    assert!(db.query_row(
        "SELECT space_mode FROM spaces WHERE lower(hex(space_id))=?",
        [vault],
        |r| r.get::<_, bool>(0)
    )?);
    launch("ignored-setting", false)?;
    let uri = sc_server::offline_invite(&root, "localhost:8765")?;
    assert_eq!(
        sc_protocol::PairingUri::parse(&uri)?.space_id,
        sc_protocol::PairingUri::parse(&initial)?.space_id
    );
    Ok(())
}

#[test]
fn web_listener_startup_rejects_exposure_and_accepts_explicit_tls_or_proxy() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("home");
    let launch = || {
        let mut cmd = command(&root);
        cmd.arg("--supervised").env("SC_WEBUI_LISTEN", "0.0.0.0:0");
        cmd
    };
    let failed = launch().output()?;
    assert!(!failed.status.success());
    assert!(String::from_utf8(failed.stderr)?.contains("SC_WEBUI_BEHIND_PROXY"));
    let mut cert = None;
    for key in ["SC_WEBUI_REUSE_TLS", "SC_WEBUI_BEHIND_PROXY"] {
        let output = launch().env(key, "1").output()?;
        assert!(output.status.success());
        let logs = String::from_utf8(output.stderr)?;
        let address = logs
            .lines()
            .find_map(|l| l.strip_prefix("WebUI listening on "))
            .context("listener")?;
        assert!(address.parse::<std::net::SocketAddr>()?.port() > 0);
        let der = std::fs::read(root.join("cert.der"))?;
        if let Some(previous) = cert {
            assert_eq!(previous, der);
        }
        cert = Some(der);
    }
    Ok(())
}
