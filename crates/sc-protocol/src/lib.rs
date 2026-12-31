//! SyncClip vNext. Decode only through the bounded message/manifest entry points.
mod cbor;
pub mod compression;
mod decode;
pub mod encrypted;
mod item;
mod manifest;
mod message;

pub use manifest::{decode_chunks, decode_tree, encode_chunks, encode_tree};
pub use message::{Change, ObjectIds, WireMessage};

pub const PURGE_LIMIT: usize = 100;
pub const CONTROL_LIMIT: usize = 128 * 1024;
pub const CHANGES_LIMIT: usize = 512 * 1024;
pub const TREE_LIMIT: usize = 4 * 1024 * 1024;
pub const CHUNK_MANIFEST_LIMIT: usize = 1024 * 1024;
pub const INLINE_LIMIT: usize = 16 * 1024;
pub const TOTAL_INLINE_LIMIT: usize = 64 * 1024;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("protocol limit exceeded")]
    Limit,
    #[error("invalid message: {0}")]
    Invalid(&'static str),
    #[error(transparent)]
    Model(#[from] sc_model::Invalid),
    #[error(transparent)]
    Cbor(#[from] minicbor::decode::Error),
    #[error(transparent)]
    Compression(#[from] std::io::Error),
}

mod pair;
pub use pair::{PAIR_LIMIT, PairRequest, PairResponse};

pub const BLOB_LIMIT: usize = 4 * 1024 * 1024;
pub const STREAM_BUFFER: usize = 64 * 1024;

/// Store a record independently of its transport envelope.
pub fn encode_item(item: &sc_model::ClipItem) -> Result<Vec<u8>> {
    encode_record(item, sc_model::ObjectVisibility::Plain)
}

/// Encode before AEAD without compressing inline representations. The same
/// decoder accepts both raw records and previously compressed records.
pub fn encode_item_raw(item: &sc_model::ClipItem) -> Result<Vec<u8>> {
    encode_record(item, sc_model::ObjectVisibility::Ciphertext)
}

fn encode_record(
    item: &sc_model::ClipItem,
    visibility: sc_model::ObjectVisibility,
) -> Result<Vec<u8>> {
    let mut writer = cbor::writer(CHANGES_LIMIT);
    item::InlineBudget::default().write(&mut writer, item, visibility)?;
    Ok(writer.into_writer().bytes)
}

pub fn decode_item(bytes: &[u8]) -> Result<sc_model::ClipItem> {
    cbor::root(bytes, CHANGES_LIMIT, |d| {
        item::InlineBudget::default().read(d, 0)
    })
}

mod upload;
pub use upload::{MAX_FILE_SIZE, UploadPlan, UploadRequest};

mod snapshot;
pub use snapshot::{Snapshot, SnapshotPage};

mod tree;
pub use tree::*;

mod invitation;
pub use invitation::{PairingUri, valid_endpoint};
pub mod supervisor;
