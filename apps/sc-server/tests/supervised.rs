use anyhow::{Context, Result};
use sc_protocol::{
    PairingUri,
    supervisor::{LIMIT, Message},
};
use std::{
    io::{Read, Write},
    process::{Command, Stdio},
};

#[test]
fn supervised_binary_bootstrap_and_offline_invite() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path().join("server");
    let mut child = Command::new(env!("CARGO_BIN_EXE_sc-server"))
        .arg("--supervised")
        .env("SC_SERVER_DIR", &dir)
        .env("SC_LISTEN", "127.0.0.1:0")
        .env_remove("SC_ENDPOINT")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().context("stdin")?;
    let mut stdout = child.stdout.take().context("stdout")?;
    let mut output = vec![];
    let mut read = || -> Result<Message> {
        let mut len = [0; 4];
        stdout.read_exact(&mut len)?;
        let n = u32::from_le_bytes(len) as usize;
        assert!(n <= LIMIT);
        let mut frame = vec![0; n];
        stdout.read_exact(&mut frame)?;
        output.extend(&frame);
        Ok(Message::decode(&frame)?)
    };
    let Message::Ready {
        address,
        spki_pin,
        space_id,
        ..
    } = read()?
    else {
        anyhow::bail!("not ready")
    };
    input.write_all(&Message::BootstrapLocalDevice.frame()?)?;
    let Message::LocalInvitation { token, .. } = read()? else {
        anyhow::bail!("bootstrap")
    };
    let issue = |ttl_secs| {
        Message::IssueInvitation {
            endpoint: address.clone(),
            ttl_secs,
        }
        .frame()
    };
    input.write_all(&issue(300)?)?;
    assert!(matches!(read()?, Message::LocalInvitation { .. }));
    let invite = Command::new(env!("CARGO_BIN_EXE_sc-server"))
        .arg("invite")
        .arg("--home")
        .arg(&dir)
        .arg("--endpoint")
        .arg(&address)
        .output()?;
    assert!(invite.status.success());
    let uri = PairingUri::parse(std::str::from_utf8(&invite.stdout)?.trim())?;
    assert_eq!((uri.space_id, uri.pin), (space_id, spki_pin));
    input.write_all(&issue(0)?)?;
    assert!(matches!(read()?, Message::Rejected { code: 400 }));
    // Bootstrap, one supervised invite and one CLI invite are already active.
    for _ in 3..10 {
        input.write_all(&issue(300)?)?;
        assert!(matches!(read()?, Message::LocalInvitation { .. }));
    }
    input.write_all(&issue(300)?)?;
    assert!(matches!(read()?, Message::Rejected { code: 429 }));
    drop(input);
    stdout.read_to_end(&mut output)?;
    let result = child.wait_with_output()?;
    assert!(result.status.success());
    for data in [&output, &result.stderr] {
        let text = String::from_utf8_lossy(data);
        assert!(!text.contains("syncclip://") && !text.contains(&hex::encode(token)));
    }
    let db = rusqlite::Connection::open(dir.join("server.db"))?;
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM pairing_codes WHERE purpose='bootstrap'",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        1
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM pairing_codes WHERE code_hash=?",
            [blake3::hash(&uri.token).as_bytes()],
            |r| r.get::<_, i64>(0)
        )?,
        1
    );
    Ok(())
}
