//! Pure content and synchronization types. Entropy, clocks and I/O belong to callers.

mod manifest;
pub use manifest::*;
use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Invalid {
    #[error("tree logical size, entry count or depth limit exceeded")]
    TreeLimit,
    #[error("event sequence must fit a nonnegative SQLite INTEGER")]
    EventSeq,
    #[error("unsupported clipboard MIME type")]
    Mime,
    #[error("invalid tree path")]
    Path,
    #[error("files above 4 MiB require a chunk manifest, smaller files use a single blob")]
    FileLayout,
    #[error("chunk count does not match file length")]
    ChunkCount,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OpId(pub [u8; 16]);

impl OpId {
    /// Supply fresh random bytes for each copy. Reuse the result for retries.
    pub const fn from_entropy(random: [u8; 16]) -> Self {
        Self(random)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ItemId(pub [u8; 32]);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlobId(pub [u8; 32]);

impl BlobId {
    /// The CAS domain is exactly BLAKE3(raw bytes), including for empty blobs.
    pub fn digest(bytes: &[u8]) -> Self {
        Self(blake3::hash(bytes).into())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SpaceId(pub [u8; 16]);
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DeviceId(pub [u8; 16]);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpaceMode {
    Plain,
    Encrypted,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SpaceEpoch(pub u64);
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct EventSeq(i64);

impl EventSeq {
    pub const ZERO: Self = Self(0);

    pub const fn get(self) -> i64 {
        self.0
    }
}

impl TryFrom<u64> for EventSeq {
    type Error = Invalid;

    fn try_from(value: u64) -> Result<Self, Invalid> {
        i64::try_from(value)
            .map(Self)
            .map_err(|_| Invalid::EventSeq)
    }
}

impl TryFrom<i64> for EventSeq {
    type Error = Invalid;

    fn try_from(value: i64) -> Result<Self, Invalid> {
        if value < 0 {
            return Err(Invalid::EventSeq);
        }
        Ok(Self(value))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct HeadRev(pub u64);
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct KeyEpoch(pub u32);
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MembershipRev(pub u64);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EnvelopeVersion(pub u16);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectVisibility {
    Plain,
    Ciphertext,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CiphertextObjectId(pub [u8; 32]);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpaceState {
    pub mode: SpaceMode,
    pub space_epoch: SpaceEpoch,
    pub event_seq: EventSeq,
    pub head_rev: HeadRev,
    pub key_epoch: KeyEpoch,
    pub membership_rev: MembershipRev,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mime {
    Text,
    Html,
    Png,
    Jpeg,
    Gif,
    Webp,
    File,
    Tree,
}

impl Mime {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text/plain;charset=utf-8",
            Self::Html => "text/html",
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
            Self::File => "application/vnd.syncclip.file",
            Self::Tree => "application/vnd.syncclip.tree",
        }
    }

    pub const fn compressed_media(self) -> bool {
        matches!(self, Self::Png | Self::Jpeg | Self::Gif | Self::Webp)
    }
}

impl std::str::FromStr for Mime {
    type Err = Invalid;

    fn from_str(value: &str) -> Result<Self, Invalid> {
        use Mime::*;
        [Text, Html, Png, Jpeg, Gif, Webp, File, Tree]
            .into_iter()
            .find(|m| m.as_str() == value)
            .ok_or(Invalid::Mime)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Payload {
    Inline(Vec<u8>),
    BlobRef { id: BlobId, size: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Representation {
    pub mime: Mime,
    pub payload: Payload,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipItem {
    pub representations: Vec<Representation>,
    pub title: Option<String>,
    pub tags: Vec<String>,
}

impl ClipItem {
    /// Canonical multiset of (MIME, content digest). Transport and metadata
    /// changes, including moving inline bytes to the CAS, preserve identity.
    pub fn item_id(&self) -> ItemId {
        let mut parts: Vec<_> = self
            .representations
            .iter()
            .map(|rep| {
                let id = match &rep.payload {
                    Payload::Inline(bytes) => BlobId::digest(bytes),
                    Payload::BlobRef { id, .. } => *id,
                };
                (rep.mime.as_str(), id)
            })
            .collect();
        parts.sort_unstable();
        let mut h = blake3::Hasher::new_derive_key("SyncClip vNext item_id v1");
        for (mime, id) in parts {
            h.update(mime.as_bytes()).update(&[0]).update(&id.0);
        }
        ItemId(h.finalize().into())
    }
}

mod image;
pub use image::{IMAGE_LIMIT, JPEG_HEADER_LIMIT, image_size};

mod history;
pub use history::*;

mod management;
pub use management::*;
