use super::*;
use chacha20poly1305::aead::AeadInPlace;
use sc_protocol::{MAX_FILE_SIZE, STREAM_BUFFER as BLOCK};
use std::io::{self, Read, Write};

/// A fresh DEK and random object id per stream. The CAS address hashes only
/// ciphertext and is distinct from the pre-encryption object id in the AAD.
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct StreamKey {
    key: [u8; 32],
    object: [u8; 32],
    epoch: u32,
    space: [u8; 16],
}

pub fn wire_len(len: u64) -> u64 {
    len.saturating_add((len / BLOCK as u64 + 1) * 16)
}

impl StreamKey {
    fn aad(&self, idx: u64, last: bool) -> [u8; 61] {
        let mut aad = [0; 61];
        aad[..16].copy_from_slice(&self.space);
        aad[16..48].copy_from_slice(&self.object);
        aad[48..52].copy_from_slice(&self.epoch.to_be_bytes());
        aad[52..60].copy_from_slice(&idx.to_be_bytes());
        aad[60] = last as u8;
        aad
    }
    fn nonce(&self, idx: u64) -> [u8; 24] {
        let mut nonce = [0; 24];
        nonce[..16].copy_from_slice(&self.object[..16]);
        nonce[16..].copy_from_slice(&idx.to_be_bytes());
        nonce
    }
    pub fn import(
        space: SpaceId,
        epoch: u32,
        cas: &sc_storage::Cas,
        source: impl Read,
    ) -> Result<(Self, BlobId, u64)> {
        ensure!(epoch > 0, "vault has no keys");
        let key = Self {
            key: random()?,
            object: random()?,
            epoch,
            space: space.0,
        };
        let mut reader = Encrypt {
            source,
            key: &key,
            buf: Zeroizing::new(vec![0; BLOCK + 16]),
            pos: 0,
            end: 0,
            last: false,
            size: 0,
        };
        let id = cas.import(&mut reader)?;
        let size = reader.size;
        drop(reader);
        Ok((key, id, size))
    }
    // Exact multiples end with an authenticated empty frame, including empty files.
    pub fn decrypt(
        &self,
        mut input: impl Read,
        mut dest: impl Write,
        mut remaining: u64,
    ) -> Result<()> {
        ensure!(wire_len(remaining) <= MAX_FILE_SIZE, "attachment too large");
        let cipher = XChaCha20Poly1305::new((&self.key).into());
        let mut buf = Zeroizing::new(vec![0u8; BLOCK]);
        for idx in 0u64.. {
            let n = remaining.min(BLOCK as u64) as usize;
            let last = n < BLOCK;
            input.read_exact(&mut buf[..n])?;
            let mut tag = [0; 16];
            input.read_exact(&mut tag)?;
            cipher
                .decrypt_in_place_detached(
                    (&self.nonce(idx)).into(),
                    &self.aad(idx, last),
                    &mut buf[..n],
                    (&tag).into(),
                )
                .map_err(|_| anyhow::anyhow!("invalid stream tag"))?;
            dest.write_all(&buf[..n])?;
            remaining -= n as u64;
            if last {
                break;
            }
        }
        ensure!(input.read(&mut [0])? == 0, "trailing ciphertext");
        Ok(())
    }
}

struct Encrypt<'a, R> {
    source: R,
    key: &'a StreamKey,
    buf: Zeroizing<Vec<u8>>,
    pos: usize,
    end: usize,
    last: bool,
    size: u64,
}

impl<R: Read> Read for Encrypt<'_, R> {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        if dst.is_empty() {
            return Ok(0);
        }
        if self.pos == self.end {
            if self.last {
                return Ok(0);
            }
            let mut n = 0;
            while n < BLOCK {
                match self.source.read(&mut self.buf[n..BLOCK]) {
                    Ok(0) => break,
                    Ok(m) => n += m,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            }
            let idx = self.size / BLOCK as u64;
            self.size += n as u64;
            if wire_len(self.size) > MAX_FILE_SIZE {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
            self.last = n < BLOCK;
            let tag = XChaCha20Poly1305::new((&self.key.key).into())
                .encrypt_in_place_detached(
                    (&self.key.nonce(idx)).into(),
                    &self.key.aad(idx, self.last),
                    &mut self.buf[..n],
                )
                .map_err(|_| io::Error::other("stream encryption failed"))?;
            self.buf[n..n + 16].copy_from_slice(&tag);
            self.pos = 0;
            self.end = n + 16;
        }
        let n = dst.len().min(self.end - self.pos);
        dst[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

impl Vault {
    fn wrap_key(&self, epoch: u32) -> Result<Secret> {
        let mut key = Secret([0; 32]);
        hkdf::Hkdf::<sha2::Sha256>::new(None, &self.epoch_key(epoch)?.0)
            .expand(b"dek-wrap", &mut key.0)
            .map_err(|_| anyhow::anyhow!("invalid wrap key"))?;
        Ok(key)
    }
    fn aad(&self, e: &Envelope) -> Vec<u8> {
        let mut aad = [
            self.space.0.as_slice(),
            &e.op.0,
            &e.epoch.to_be_bytes(),
            &1u16.to_be_bytes(),
        ]
        .concat();
        if let Some((id, size)) = e.object {
            aad.extend(id.0);
            aad.extend(size.to_be_bytes());
        }
        aad
    }
    pub fn encrypt(
        &self,
        op: OpId,
        item: &ClipItem,
        stream: Option<&StreamKey>,
    ) -> Result<Envelope> {
        let object = object(item)?;
        ensure!(
            object.is_some() == stream.is_some(),
            "expected encrypted blob"
        );
        let mut e = Envelope {
            op,
            epoch: self.epoch(),
            object,
            ciphertext: Vec::new(),
        };
        let aad = self.aad(&e);
        let dek = Secret(random()?);
        let wrap = self.wrap_key(e.epoch)?;
        let mut payload = Vec::new();
        if let Some(s) = stream {
            ensure!(
                s.space == self.space.0 && s.epoch <= self.epoch(),
                "foreign stream"
            );
            payload.extend(s.object);
            payload.extend(s.epoch.to_be_bytes());
            let mut context = aad.clone();
            context.extend(b"blob");
            payload.extend(seal(&wrap.0, &context, &s.key)?);
        }
        payload.extend(encode_item_raw(item)?);
        e.ciphertext = seal(&wrap.0, &aad, &dek.0)?;
        e.ciphertext.extend(seal(&dek.0, &aad, &payload)?);
        Ok(e)
    }
    pub fn decrypt(&self, e: &Envelope) -> Result<(ClipItem, Option<StreamKey>)> {
        let aad = self.aad(e);
        let wrap = self.wrap_key(e.epoch)?;
        let (wrapped, body) = e.ciphertext.split_at_checked(72).context("missing DEK")?;
        let dek = open(&wrap.0, &aad, wrapped)?;
        let plaintext = open(dek.as_slice().try_into()?, &aad, body)?;
        let (item, stream) = if e.object.is_some() {
            let (s, rest) = plaintext
                .split_at_checked(108)
                .context("missing blob key")?;
            let mut context = aad;
            context.extend(b"blob");
            let key = open(&wrap.0, &context, &s[36..])?;
            let epoch = u32::from_be_bytes(s[32..36].try_into()?);
            ensure!(epoch > 0 && epoch <= e.epoch, "invalid stream epoch");
            (
                rest,
                Some(StreamKey {
                    key: key.as_slice().try_into()?,
                    object: s[..32].try_into()?,
                    epoch,
                    space: self.space.0,
                }),
            )
        } else {
            (plaintext.as_slice(), None)
        };
        let item = decode_item(item)?;
        ensure!(object(&item)? == e.object, "ciphertext reference mismatch");
        Ok((item, stream))
    }
}

fn object(item: &ClipItem) -> Result<Option<(CiphertextObjectId, u64)>> {
    let mut object = None;
    ensure!(!item.representations.is_empty(), "empty encrypted item");
    ensure!(
        item.title
            .as_ref()
            .is_none_or(|s| s.len() <= 4096 && !s.contains('\0'))
            && item.tags.len() <= 64
            && item
                .tags
                .iter()
                .all(|s| s.len() <= 128 && !s.contains('\0')),
        "invalid encrypted metadata"
    );
    for rep in &item.representations {
        ensure!(rep.mime != Mime::Tree, "encrypted trees are unavailable");
        if let Payload::BlobRef { id, size } = rep.payload {
            ensure!(
                item.representations.len() == 1 && wire_len(size) <= MAX_FILE_SIZE,
                "invalid encrypted blob"
            );
            object = Some((CiphertextObjectId(id.0), wire_len(size)));
        }
    }
    Ok(object)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vault_keeps_compressible_inline_text_raw_and_reads_legacy_items() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let owner = DeviceKeys::owner()?;
        let roster = Roster {
            epoch: 0,
            revision: 1,
            members: vec![(owner.public(), true)],
        };
        let mut vault = Vault::unlock(
            &dir.path().join("profile"),
            SpaceId([1; 16]),
            owner,
            LocalVaultKey([2; 32]),
        )?;
        let first = vault.rotate(&roster, None)?;
        vault.install(&first, None, None)?;
        for size in [8192, 12288, 16384] {
            let text: String = (0..size / 4).map(|n| format!("{n:04}")).collect();
            let item = ClipItem {
                representations: vec![Representation {
                    mime: Mime::Text,
                    payload: Payload::Inline(text.into_bytes()),
                }],
                title: None,
                tags: vec![],
            };
            let legacy = sc_protocol::encode_item(&item)?;
            assert!(legacy.len() < size);
            let mut envelope = vault.encrypt(OpId(random()?), &item, None)?;
            assert!(envelope.ciphertext.len() > size);
            assert_eq!(vault.decrypt(&envelope)?.0, item);

            // Previous versions compressed before sealing. They must remain readable.
            let aad = vault.aad(&envelope);
            let dek = Secret(random()?);
            envelope.ciphertext = seal(&vault.wrap_key(envelope.epoch)?.0, &aad, &dek.0)?;
            envelope.ciphertext.extend(seal(&dek.0, &aad, &legacy)?);
            assert_eq!(vault.decrypt(&envelope)?.0, item);
        }
        Ok(())
    }

    #[test]
    fn stream_authenticates_every_chunk_order_epoch_and_eof() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let cas = sc_storage::Cas::new(tmp.path())?;
        for size in [0, 1, BLOCK - 1, BLOCK, BLOCK + 1, 2 * BLOCK + 37] {
            let mut bytes = vec![0; size];
            getrandom::fill(&mut bytes)?;
            let (mut key, id, len) =
                StreamKey::import(SpaceId([2; 16]), 1, &cas, bytes.as_slice())?;
            let mut data = std::fs::read(cas.path(id))?;
            assert_eq!(wire_len(len), data.len() as u64);
            let mut dest = Vec::new();
            key.decrypt(data.as_slice(), &mut dest, len)?;
            assert_eq!(dest, bytes);
            let rejects = |k: &StreamKey, d: &[u8]| assert!(k.decrypt(d, io::sink(), len).is_err());
            for offset in (0..data.len()).step_by(BLOCK + 16) {
                data[offset] ^= 1;
                rejects(&key, &data);
                data[offset] ^= 1;
            }
            rejects(&key, &data[..data.len() - 1]);
            key.epoch += 1;
            rejects(&key, &data);
            key.epoch -= 1;
            key.space[0] ^= 1;
            rejects(&key, &data);
            key.space[0] ^= 1;
            key.object[0] ^= 1;
            rejects(&key, &data);
            key.object[0] ^= 1;
            if size >= 2 * BLOCK {
                let (a, b) = data.split_at_mut(BLOCK + 16);
                a.swap_with_slice(&mut b[..BLOCK + 16]);
                rejects(&key, &data);
                assert!(
                    key.decrypt(&data[..BLOCK + 16], io::sink(), BLOCK as u64)
                        .is_err()
                );
            }
        }
        Ok(())
    }
}
