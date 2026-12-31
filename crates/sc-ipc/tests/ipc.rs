use sc_ipc::{
    FRAME_LIMIT, IpcEvent, IpcFrame, IpcRequest, IpcResponse, decode_frame, encode_frame,
    read_frame, write_frame,
};
use sc_model::ItemId;
use std::io;

#[test]
fn little_endian_framing_and_limits() -> io::Result<()> {
    let frame = IpcFrame::Response(IpcResponse::Error("a".repeat(FRAME_LIMIT - 6)));
    let mut bytes = Vec::new();
    write_frame(&mut bytes, &frame)?;
    assert_eq!(bytes[..4], (FRAME_LIMIT as u32).to_le_bytes());
    assert_eq!(read_frame(&mut bytes.as_slice())?, frame);
    let too_big = IpcFrame::Response(IpcResponse::Error("a".repeat(FRAME_LIMIT - 5)));
    let mut out = Vec::new();
    assert_eq!(
        write_frame(&mut out, &too_big)
            .expect_err("oversize")
            .kind(),
        io::ErrorKind::InvalidData
    );
    assert!(out.is_empty());
    for len in [0, (FRAME_LIMIT + 1) as u32, u32::MAX] {
        assert_eq!(
            read_frame(&mut len.to_le_bytes().as_slice())
                .expect_err("invalid length")
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
    assert!(read_frame(&mut &[3, 0, 0, 0, 0, 0, 1][..]).is_err());
    assert!(read_frame(&mut &[3, 0, 0, 0, 0][..]).is_err());
    Ok(())
}

#[test]
fn exact_frame_bytes() -> io::Result<()> {
    for frame in [
        IpcFrame::Request(IpcRequest::Push(
            "x".repeat(sc_model::SINGLE_BLOB_LIMIT as usize),
        )),
        IpcFrame::Response(IpcResponse::Text(
            "x".repeat(sc_model::SINGLE_BLOB_LIMIT as usize),
        )),
        IpcFrame::Request(IpcRequest::Ping),
        IpcFrame::Event(IpcEvent::HeadChanged(Some(ItemId([9; 32])))),
    ] {
        let mut bytes = encode_frame(&frame)?;
        assert_eq!(decode_frame(&bytes)?, frame);
        assert_eq!(read_frame(&mut bytes.as_slice())?, frame);
        assert!(decode_frame(&bytes[..3]).is_err());
        assert!(decode_frame(&bytes[..bytes.len() - 1]).is_err());
        bytes.push(0);
        assert!(decode_frame(&bytes).is_err());
    }
    Ok(())
}

#[cfg(unix)]
fn exchange(
    mut server: impl io::Read + io::Write,
    mut client: impl io::Read + io::Write,
) -> io::Result<()> {
    let item = ItemId([42; 32]);
    let request = IpcFrame::Request(IpcRequest::GetHead);
    write_frame(&mut client, &request)?;
    assert_eq!(read_frame(&mut server)?, request);
    let reply = IpcFrame::Response(IpcResponse::Head(Some(item)));
    let event = IpcFrame::Event(IpcEvent::HeadChanged(None));
    write_frame(&mut server, &reply)?;
    write_frame(&mut server, &event)?;
    assert_eq!(read_frame(&mut client)?, reply);
    assert_eq!(read_frame(&mut client)?, event);
    Ok(())
}

#[cfg(unix)]
#[test]
fn uds_directory_credentials_and_roundtrip() -> io::Result<()> {
    use sc_ipc::unix::{Listener, connect};
    use std::{
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    };
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("ipc");
    let listener = Listener::bind(&path)?;
    assert_eq!(path.metadata()?.mode() & 0o777, 0o700);
    let client = connect(&path)?;
    let server = listener.accept()?;
    exchange(server, client)?;
    drop(listener);
    assert!(!path.join("control.sock").exists());
    let alias = tmp.path().join("symlink");
    symlink(&path, &alias)?;
    assert!(Listener::bind(alias).is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
    assert!(matches!(Listener::bind(&path),Err(e) if e.kind()==io::ErrorKind::PermissionDenied));
    assert!(matches!(connect(&path),Err(e) if e.kind()==io::ErrorKind::PermissionDenied));
    Ok(())
}

#[cfg(unix)]
#[test]
fn stale_socket_recovery_and_live_listener_exclusion() -> io::Result<()> {
    use sc_ipc::unix::{Listener, connect};
    use std::os::unix::net::UnixListener;
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("ipc");
    drop(Listener::bind(&dir)?);
    // A crash closes both descriptors while leaving the two directory entries.
    drop(UnixListener::bind(dir.join("control.sock"))?);
    assert!(dir.join("control.lock").exists());
    let listener = Listener::bind(&dir)?;
    assert!(matches!(Listener::bind(&dir), Err(e) if e.kind() == io::ErrorKind::AddrInUse));
    let client = connect(&dir)?;
    exchange(listener.accept()?, client)?;
    drop(listener);
    Listener::bind(&dir)?;
    Ok(())
}

#[cfg(feature = "tokio")]
#[tokio::test]
async fn duplex_and_second_client_while_first_is_connected() -> io::Result<()> {
    use sc_ipc::asynchronous as ipc;
    #[cfg(unix)]
    use sc_ipc::unix as sync;
    #[cfg(windows)]
    use sc_ipc::windows as sync;
    #[cfg(unix)]
    let tmp = tempfile::tempdir()?;
    #[cfg(unix)]
    let name = tmp.path().join("ipc");
    #[cfg(windows)]
    let name = format!("test-{}", std::process::id());

    let listener = ipc::Listener::bind(&name)?;
    assert!(ipc::Listener::bind(&name).is_err());
    let client = ipc::connect(&name).await?;
    let server = listener.accept().await?;

    let mut cli = sync::connect(&name)?;
    let mut other = listener.accept().await?;
    let reply = tokio::task::spawn_blocking(move || {
        write_frame(&mut cli, &IpcFrame::Request(IpcRequest::Ping))?;
        read_frame(&mut cli)
    });
    assert_eq!(
        ipc::read_frame(&mut other).await?,
        IpcFrame::Request(IpcRequest::Ping)
    );
    ipc::write_frame(&mut other, &IpcFrame::Response(IpcResponse::Ok)).await?;
    assert_eq!(reply.await??, IpcFrame::Response(IpcResponse::Ok));

    // Both frames exceed the pipe buffers. Neither side can finish writing
    // until the other side also makes progress reading.
    let left = IpcFrame::Request(IpcRequest::Push(
        "a".repeat(sc_model::SINGLE_BLOB_LIMIT as usize),
    ));
    let right = IpcFrame::Response(IpcResponse::Text(
        "b".repeat(sc_model::SINGLE_BLOB_LIMIT as usize),
    ));
    let (mut cr, mut cw) = tokio::io::split(client);
    let (mut sr, mut sw) = tokio::io::split(server);
    let (_, _, at_client, at_server) = tokio::try_join!(
        ipc::write_frame(&mut cw, &left),
        ipc::write_frame(&mut sw, &right),
        ipc::read_frame(&mut cr),
        ipc::read_frame(&mut sr)
    )?;
    assert_eq!((at_client, at_server), (right, left));
    assert!(
        ipc::read_frame(&mut u32::MAX.to_le_bytes().as_slice())
            .await
            .is_err()
    );
    Ok(())
}
