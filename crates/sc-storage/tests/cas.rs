use sc_model::BlobId;
use sc_storage::{Cas, Error, Result};
use std::{fs, io::Read};

#[test]
fn verified_atomic_publication() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let cas = Cas::new(tmp.path())?;
    let data = vec![42; 3 * 65536 + 7];
    let id = BlobId::digest(&data);
    let hex = blake3::hash(&data).to_hex();
    let path = cas.path(id);
    assert!(path.ends_with(format!("blobs/{}/{}/{}", &hex[..2], &hex[2..4], hex)));
    assert!(matches!(cas.put(id, b"bad".as_slice()), Err(Error::Digest)));
    assert!(!path.exists());
    assert_eq!(fs::read_dir(path.parent().expect("shard"))?.count(), 0);
    cas.put(id, data.as_slice())?;
    assert!(path.metadata()?.permissions().readonly());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let before = path.metadata()?;
        assert_eq!(before.mode() & 0o777, 0o444);
        cas.put(id, data.as_slice())?;
        assert_eq!(before.ino(), path.metadata()?.ino());
    }
    let mut stored = Vec::new();
    cas.open(id)?.read_to_end(&mut stored)?;
    assert_eq!(data, stored);
    Ok(())
}

#[cfg(unix)]
#[test]
fn independent_stores_preserve_content_and_lifetime() -> Result<()> {
    use sc_storage::Transfer;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let tmp = tempfile::tempdir()?;
    let src = Cas::new(tmp.path().join("client"))?;
    let bytes = vec![0x41; 131073];
    let id = BlobId::digest(&bytes);
    src.put(id, bytes.as_slice())?;
    let original = src.path(id);
    let reflinks = reflink_copy::reflink(&original, tmp.path().join("probe")).is_ok();
    if reflinks {
        fs::set_permissions(&original, fs::Permissions::from_mode(0o400))?;
    }
    for allow_hard_link in [false, true] {
        let dst = Cas::new(tmp.path().join(format!("server-{allow_hard_link}")))?;
        let method = dst.link_or_copy_blob(&src, id, allow_hard_link)?;
        let target = dst.path(id);
        eprintln!("allow_hard_link={allow_hard_link}: {method:?}");
        assert_eq!(target.metadata()?.mode() & 0o777, 0o444);
        if reflinks {
            assert_eq!(original.metadata()?.mode() & 0o777, 0o400);
        }
        assert_eq!(fs::read(&target)?, bytes);
        if !reflinks && allow_hard_link {
            assert_eq!(method, Transfer::HardLink);
            assert_eq!(target.metadata()?.ino(), original.metadata()?.ino());
            assert_eq!(target.metadata()?.nlink(), 2);
        } else {
            assert_eq!(
                method,
                if reflinks {
                    Transfer::Reflink
                } else {
                    Transfer::Copy
                }
            );
            assert_ne!(target.metadata()?.ino(), original.metadata()?.ino());
            // Deliberately mutate the independent inode to exercise CoW.
            fs::set_permissions(&target, fs::Permissions::from_mode(0o600))?;
            fs::write(&target, b"changed")?;
        }
        fs::remove_file(target)?;
        assert_eq!(original.metadata()?.nlink(), 1);
        assert_eq!(fs::read(&original)?, bytes);
    }
    fs::set_permissions(&original, fs::Permissions::from_mode(0o600))?;
    let dst = Cas::new(tmp.path().join("unsafe-source"))?;
    assert!(dst.link_or_copy_blob(&src, id, true).is_err());
    Ok(())
}
