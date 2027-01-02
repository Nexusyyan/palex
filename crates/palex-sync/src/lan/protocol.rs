//! Handshake messages and compact binary-safe wire frames for Palex LAN P2P sync.

use palex_protocol::{
    ClipItem, DevicePlatform, FileTransferSourceMode, MAX_BLOB_BYTES, MAX_FILE_TRANSFER_ITEMS,
};
use serde::{Deserialize, Serialize};

use crate::config::validate_sha256_hex;
use crate::lan::crypto::MAX_LAN_PLAINTEXT_BYTES;
use crate::lan::error::LanError;

/// Maximum plaintext handshake JSON frame size enforced prior to allocation (4 KiB).
pub const MAX_HANDSHAKE_FRAME_BYTES: usize = 4 * 1024;

/// Maximum raw binary payload carried inside a single `LanFrame::BlobChunk` (256 KiB).
pub const BLOB_CHUNK_SIZE: usize = 256 * 1024;

/// Maximum UTF-8 byte length accepted for a `DeleteItem` identifier.
pub const MAX_DELETE_ID_BYTES: usize = 256;

/// Maximum UTF-8 byte length accepted for a `transfer_id` in LAN file transfer frames.
pub const MAX_TRANSFER_ID_BYTES: usize = 128;

/// Maximum UTF-8 byte length accepted for rejection/cancellation reason strings.
pub const MAX_TRANSFER_REASON_BYTES: usize = 512;

const TAG_PUSH_ITEM: u8 = 0x01;
const TAG_DELETE_ITEM: u8 = 0x02;
const TAG_BLOB_REQUEST: u8 = 0x03;
const TAG_BLOB_CHUNK: u8 = 0x04;
const TAG_BLOB_NOT_FOUND: u8 = 0x05;
const TAG_PING: u8 = 0x06;
const TAG_PONG: u8 = 0x07;
const TAG_FILE_OFFER: u8 = 0x10;
const TAG_FILE_ACCEPT: u8 = 0x11;
const TAG_FILE_REJECT: u8 = 0x12;
const TAG_FILE_CHUNK: u8 = 0x13;
const TAG_FILE_COMPLETE: u8 = 0x14;
const TAG_FILE_CANCEL: u8 = 0x15;
const TAG_FILE_PULL_REQUEST: u8 = 0x16;

const FLAG_IS_LAST: u8 = 0x01;

/// Single file metadata entry carried inside [`LanFrame::FileOffer`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileOfferEntry {
    pub file_index: u32,
    pub file_name: String,
    pub byte_size: u64,
    pub mime: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// Batch metadata payload carried inside [`LanFrame::FileOffer`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileOfferPayload {
    pub transfer_id: String,
    pub source_mode: FileTransferSourceMode,
    pub auto_accept: bool,
    pub total_bytes: u64,
    pub files: Vec<FileOfferEntry>,
}

/// First handshake message sent by the connecting peer (`Client -> Server`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientHello {
    pub version: u8,
    pub device_id: String,
    pub platform: DevicePlatform,
    #[serde(with = "hex_bytes_32")]
    pub nonce_a: [u8; 32],
    pub listen_port: u16,
}

/// Second handshake message sent by the accepting peer (`Server -> Client`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerHello {
    pub version: u8,
    pub device_id: String,
    pub platform: DevicePlatform,
    #[serde(with = "hex_bytes_32")]
    pub nonce_b: [u8; 32],
    #[serde(with = "hex_bytes_32")]
    pub mac_s: [u8; 32],
}

/// Third handshake message sent by the connecting peer (`Client -> Server`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientAuth {
    #[serde(with = "hex_bytes_32")]
    pub mac_c: [u8; 32],
}

/// Final handshake confirmation sent by the accepting peer (`Server -> Client`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerAuthResult {
    pub accepted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Encrypted post-handshake wire messages exchanged between mutually authenticated LAN peers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LanFrame {
    PushItem {
        item: ClipItem,
    },
    DeleteItem {
        id: String,
    },
    BlobRequest {
        request_id: u64,
        sha256: String,
    },
    BlobChunk {
        request_id: u64,
        sha256: String,
        offset: u64,
        total_size: u64,
        is_last: bool,
        data: Vec<u8>,
    },
    BlobNotFound {
        request_id: u64,
        sha256: String,
    },
    Ping {
        ts_ms: i64,
    },
    Pong {
        ts_ms: i64,
    },
    FileOffer {
        offer: FileOfferPayload,
    },
    FileAccept {
        transfer_id: String,
        file_index: u32,
        offset: u64,
    },
    FileReject {
        transfer_id: String,
        reason: String,
    },
    FileChunk {
        transfer_id: String,
        file_index: u32,
        offset: u64,
        total_size: u64,
        is_last: bool,
        data: Vec<u8>,
    },
    FileComplete {
        transfer_id: String,
        file_index: u32,
        sha256: String,
    },
    FileCancel {
        transfer_id: String,
        reason: String,
    },
    FilePullRequest {
        transfer_id: String,
        file_index: u32,
    },
}

impl LanFrame {
    /// Returns true if this frame belongs to the streaming file-transfer extension (`0x10..=0x16`).
    pub fn is_file_frame(&self) -> bool {
        matches!(
            self,
            Self::FileOffer { .. }
                | Self::FileAccept { .. }
                | Self::FileReject { .. }
                | Self::FileChunk { .. }
                | Self::FileComplete { .. }
                | Self::FileCancel { .. }
                | Self::FilePullRequest { .. }
        )
    }

    /// Returns true if this frame belongs to the ordered bulk data stream (`blob_tx`).
    ///
    /// `FileComplete` MUST share `blob_tx` with `FileChunk` so the prioritized control queue
    /// (`ctrl_tx`) can never deliver `FileComplete` ahead of buffered trailing chunks.
    pub fn is_bulk_data(&self) -> bool {
        matches!(
            self,
            Self::BlobChunk { .. } | Self::FileChunk { .. } | Self::FileComplete { .. }
        )
    }
    /// Encodes this frame into a compact binary `[1-byte tag][payload]` buffer ready for AEAD encryption.
    pub fn encode(&self) -> Result<Vec<u8>, LanError> {
        let mut out = Vec::new();
        self.encode_into(&mut out)?;
        Ok(out)
    }

    /// Appends the wire `[1-byte tag][payload]` representation of this frame directly into `buf`
    /// without clearing existing prefix bytes (allowing callers to reserve length-prefix space
    /// and encrypt in place in a single reusable buffer).
    pub fn encode_into(&self, buf: &mut Vec<u8>) -> Result<(), LanError> {
        let start_len = buf.len();
        let res: Result<(), LanError> = match self {
            LanFrame::PushItem { item } => {
                if item.id.trim().is_empty() {
                    return Err(LanError::Protocol(
                        "PushItem id must not be empty".to_string(),
                    ));
                }
                item.validate()
                    .map_err(|err| LanError::Protocol(err.to_string()))?;
                buf.push(TAG_PUSH_ITEM);
                serde_json::to_writer(&mut *buf, item)
                    .map_err(|err| LanError::Protocol(format!("failed to encode PushItem: {err}")))
            }
            LanFrame::DeleteItem { id } => {
                if id.trim().is_empty() || id.len() > MAX_DELETE_ID_BYTES {
                    return Err(LanError::Protocol(
                        "DeleteItem id is empty or exceeds maximum length".to_string(),
                    ));
                }
                buf.reserve(1 + id.len());
                buf.push(TAG_DELETE_ITEM);
                buf.extend_from_slice(id.as_bytes());
                Ok(())
            }
            LanFrame::BlobRequest { request_id, sha256 } => {
                validate_digest(sha256)?;
                buf.reserve(1 + 8 + 64);
                buf.push(TAG_BLOB_REQUEST);
                buf.extend_from_slice(&request_id.to_be_bytes());
                buf.extend_from_slice(sha256.as_bytes());
                Ok(())
            }
            LanFrame::BlobChunk {
                request_id,
                sha256,
                offset,
                total_size,
                is_last,
                data,
            } => {
                validate_digest(sha256)?;
                if *total_size > MAX_BLOB_BYTES {
                    return Err(LanError::BlobTooLarge {
                        actual: *total_size,
                        limit: MAX_BLOB_BYTES,
                    });
                }
                if data.is_empty() && (!*is_last || *total_size > 0) {
                    return Err(LanError::Protocol(
                        "BlobChunk must carry non-empty data unless total_size == 0 and is_last"
                            .to_string(),
                    ));
                }
                let end = offset.saturating_add(data.len() as u64);
                if end > *total_size {
                    return Err(LanError::Protocol(
                        "BlobChunk range exceeds declared total_size".to_string(),
                    ));
                }
                buf.reserve(1 + 8 + 64 + 8 + 8 + 1 + data.len());
                buf.push(TAG_BLOB_CHUNK);
                buf.extend_from_slice(&request_id.to_be_bytes());
                buf.extend_from_slice(sha256.as_bytes());
                buf.extend_from_slice(&offset.to_be_bytes());
                buf.extend_from_slice(&total_size.to_be_bytes());
                buf.push(if *is_last { FLAG_IS_LAST } else { 0 });
                buf.extend_from_slice(data);
                Ok(())
            }
            LanFrame::BlobNotFound { request_id, sha256 } => {
                validate_digest(sha256)?;
                buf.reserve(1 + 8 + 64);
                buf.push(TAG_BLOB_NOT_FOUND);
                buf.extend_from_slice(&request_id.to_be_bytes());
                buf.extend_from_slice(sha256.as_bytes());
                Ok(())
            }
            LanFrame::Ping { ts_ms } => {
                buf.reserve(1 + 8);
                buf.push(TAG_PING);
                buf.extend_from_slice(&ts_ms.to_be_bytes());
                Ok(())
            }
            LanFrame::Pong { ts_ms } => {
                buf.reserve(1 + 8);
                buf.push(TAG_PONG);
                buf.extend_from_slice(&ts_ms.to_be_bytes());
                Ok(())
            }
            LanFrame::FileOffer { offer } => {
                validate_transfer_id(&offer.transfer_id)?;
                if offer.files.is_empty() || offer.files.len() > MAX_FILE_TRANSFER_ITEMS {
                    return Err(LanError::Protocol(format!(
                        "FileOffer file count must be in 1..={MAX_FILE_TRANSFER_ITEMS}"
                    )));
                }
                buf.push(TAG_FILE_OFFER);
                serde_json::to_writer(&mut *buf, offer)
                    .map_err(|err| LanError::Protocol(format!("failed to encode FileOffer: {err}")))
            }
            LanFrame::FileAccept {
                transfer_id,
                file_index,
                offset,
            } => {
                validate_transfer_id(transfer_id)?;
                buf.reserve(1 + 2 + transfer_id.len() + 4 + 8);
                buf.push(TAG_FILE_ACCEPT);
                buf.extend_from_slice(&(transfer_id.len() as u16).to_be_bytes());
                buf.extend_from_slice(transfer_id.as_bytes());
                buf.extend_from_slice(&file_index.to_be_bytes());
                buf.extend_from_slice(&offset.to_be_bytes());
                Ok(())
            }
            LanFrame::FileReject {
                transfer_id,
                reason,
            } => {
                let encoded = encode_transfer_reason_frame(TAG_FILE_REJECT, transfer_id, reason)?;
                buf.extend_from_slice(&encoded);
                Ok(())
            }
            LanFrame::FileChunk {
                transfer_id,
                file_index,
                offset,
                total_size,
                is_last,
                data,
            } => {
                validate_transfer_id(transfer_id)?;
                if data.len() > BLOB_CHUNK_SIZE {
                    return Err(LanError::Protocol(format!(
                        "FileChunk data exceeds {BLOB_CHUNK_SIZE} bytes"
                    )));
                }
                if data.is_empty() && (!*is_last || *total_size > 0) {
                    return Err(LanError::Protocol(
                        "FileChunk must carry non-empty data unless total_size == 0 and is_last"
                            .to_string(),
                    ));
                }
                let end = offset.saturating_add(data.len() as u64);
                if end > *total_size {
                    return Err(LanError::Protocol(
                        "FileChunk range exceeds declared total_size".to_string(),
                    ));
                }
                buf.reserve(1 + 2 + transfer_id.len() + 4 + 8 + 8 + 1 + data.len());
                buf.push(TAG_FILE_CHUNK);
                buf.extend_from_slice(&(transfer_id.len() as u16).to_be_bytes());
                buf.extend_from_slice(transfer_id.as_bytes());
                buf.extend_from_slice(&file_index.to_be_bytes());
                buf.extend_from_slice(&offset.to_be_bytes());
                buf.extend_from_slice(&total_size.to_be_bytes());
                buf.push(if *is_last { FLAG_IS_LAST } else { 0 });
                buf.extend_from_slice(data);
                Ok(())
            }
            LanFrame::FileComplete {
                transfer_id,
                file_index,
                sha256,
            } => {
                validate_transfer_id(transfer_id)?;
                validate_digest(sha256)?;
                buf.reserve(1 + 2 + transfer_id.len() + 4 + 64);
                buf.push(TAG_FILE_COMPLETE);
                buf.extend_from_slice(&(transfer_id.len() as u16).to_be_bytes());
                buf.extend_from_slice(transfer_id.as_bytes());
                buf.extend_from_slice(&file_index.to_be_bytes());
                buf.extend_from_slice(sha256.as_bytes());
                Ok(())
            }
            LanFrame::FileCancel {
                transfer_id,
                reason,
            } => {
                let encoded = encode_transfer_reason_frame(TAG_FILE_CANCEL, transfer_id, reason)?;
                buf.extend_from_slice(&encoded);
                Ok(())
            }
            LanFrame::FilePullRequest {
                transfer_id,
                file_index,
            } => {
                validate_transfer_id(transfer_id)?;
                buf.reserve(1 + 2 + transfer_id.len() + 4);
                buf.push(TAG_FILE_PULL_REQUEST);
                buf.extend_from_slice(&(transfer_id.len() as u16).to_be_bytes());
                buf.extend_from_slice(transfer_id.as_bytes());
                buf.extend_from_slice(&file_index.to_be_bytes());
                Ok(())
            }
        };

        if let Err(err) = res {
            buf.truncate(start_len);
            return Err(err);
        }

        let written = buf.len() - start_len;
        if written > MAX_LAN_PLAINTEXT_BYTES {
            buf.truncate(start_len);
            return Err(LanError::FrameTooLarge {
                actual: written,
                limit: MAX_LAN_PLAINTEXT_BYTES,
            });
        }
        Ok(())
    }

    /// Decodes and validates a decrypted binary wire frame.
    pub fn decode(bytes: &[u8]) -> Result<Self, LanError> {
        let Some((&tag, payload)) = bytes.split_first() else {
            return Err(LanError::Protocol("empty LAN frame".to_string()));
        };

        match tag {
            TAG_PUSH_ITEM => {
                let item: ClipItem = serde_json::from_slice(payload).map_err(|err| {
                    LanError::Protocol(format!("invalid PushItem JSON payload: {err}"))
                })?;
                if item.id.trim().is_empty() {
                    return Err(LanError::Protocol(
                        "PushItem id must not be empty".to_string(),
                    ));
                }
                item.validate()
                    .map_err(|err| LanError::Protocol(err.to_string()))?;
                Ok(LanFrame::PushItem { item })
            }
            TAG_DELETE_ITEM => {
                if payload.is_empty() || payload.len() > MAX_DELETE_ID_BYTES {
                    return Err(LanError::Protocol(
                        "DeleteItem id is empty or exceeds maximum length".to_string(),
                    ));
                }
                let id = std::str::from_utf8(payload)
                    .map_err(|_| LanError::Protocol("DeleteItem id is not valid UTF-8".to_string()))?
                    .to_string();
                if id.trim().is_empty() {
                    return Err(LanError::Protocol(
                        "DeleteItem id must not be empty".to_string(),
                    ));
                }
                Ok(LanFrame::DeleteItem { id })
            }
            TAG_BLOB_REQUEST => {
                let (request_id, sha256) = decode_blob_id_payload(payload, "BlobRequest")?;
                Ok(LanFrame::BlobRequest { request_id, sha256 })
            }
            TAG_BLOB_CHUNK => {
                const HEADER_LEN: usize = 8 + 64 + 8 + 8 + 1;
                if payload.len() < HEADER_LEN {
                    return Err(LanError::Protocol(
                        "BlobChunk payload shorter than header".to_string(),
                    ));
                }
                let request_id = read_u64_be(&payload[0..8]);
                let sha256 = parse_digest_slice(&payload[8..72])?;
                let offset = read_u64_be(&payload[72..80]);
                let total_size = read_u64_be(&payload[80..88]);
                let flags = payload[88];
                if (flags & !FLAG_IS_LAST) != 0 {
                    return Err(LanError::Protocol(
                        "BlobChunk contains unknown flag bits".to_string(),
                    ));
                }
                if total_size > MAX_BLOB_BYTES {
                    return Err(LanError::BlobTooLarge {
                        actual: total_size,
                        limit: MAX_BLOB_BYTES,
                    });
                }
                let data = payload[HEADER_LEN..].to_vec();
                let is_last = (flags & FLAG_IS_LAST) != 0;
                if data.is_empty() && (!is_last || total_size > 0) {
                    return Err(LanError::Protocol(
                        "BlobChunk must carry non-empty data unless total_size == 0 and is_last"
                            .to_string(),
                    ));
                }
                let end = offset.saturating_add(data.len() as u64);
                if end > total_size {
                    return Err(LanError::Protocol(
                        "BlobChunk range exceeds declared total_size".to_string(),
                    ));
                }
                Ok(LanFrame::BlobChunk {
                    request_id,
                    sha256,
                    offset,
                    total_size,
                    is_last,
                    data,
                })
            }
            TAG_BLOB_NOT_FOUND => {
                let (request_id, sha256) = decode_blob_id_payload(payload, "BlobNotFound")?;
                Ok(LanFrame::BlobNotFound { request_id, sha256 })
            }
            TAG_PING => {
                if payload.len() != 8 {
                    return Err(LanError::Protocol("invalid Ping payload length".to_string()));
                }
                Ok(LanFrame::Ping {
                    ts_ms: read_i64_be(payload),
                })
            }
            TAG_PONG => {
                if payload.len() != 8 {
                    return Err(LanError::Protocol("invalid Pong payload length".to_string()));
                }
                Ok(LanFrame::Pong {
                    ts_ms: read_i64_be(payload),
                })
            }
            TAG_FILE_OFFER => {
                let offer: FileOfferPayload = serde_json::from_slice(payload).map_err(|err| {
                    LanError::Protocol(format!("invalid FileOffer JSON payload: {err}"))
                })?;
                validate_transfer_id(&offer.transfer_id)?;
                if offer.files.is_empty() || offer.files.len() > MAX_FILE_TRANSFER_ITEMS {
                    return Err(LanError::Protocol(format!(
                        "FileOffer file count must be in 1..={MAX_FILE_TRANSFER_ITEMS}"
                    )));
                }
                Ok(LanFrame::FileOffer { offer })
            }
            TAG_FILE_ACCEPT => {
                let (transfer_id, rest) = decode_transfer_id_prefix(payload)?;
                if rest.len() != 12 {
                    return Err(LanError::Protocol(
                        "invalid FileAccept payload length".to_string(),
                    ));
                }
                let file_index = read_u32_be(&rest[0..4]);
                let offset = read_u64_be(&rest[4..12]);
                Ok(LanFrame::FileAccept {
                    transfer_id,
                    file_index,
                    offset,
                })
            }
            TAG_FILE_REJECT => {
                let (transfer_id, reason) = decode_transfer_reason_payload(payload)?;
                Ok(LanFrame::FileReject {
                    transfer_id,
                    reason,
                })
            }
            TAG_FILE_CHUNK => {
                let (transfer_id, rest) = decode_transfer_id_prefix(payload)?;
                const FIXED_LEN: usize = 4 + 8 + 8 + 1;
                if rest.len() < FIXED_LEN {
                    return Err(LanError::Protocol(
                        "FileChunk payload shorter than header".to_string(),
                    ));
                }
                let file_index = read_u32_be(&rest[0..4]);
                let offset = read_u64_be(&rest[4..12]);
                let total_size = read_u64_be(&rest[12..20]);
                let flags = rest[20];
                if (flags & !FLAG_IS_LAST) != 0 {
                    return Err(LanError::Protocol(
                        "FileChunk contains unknown flag bits".to_string(),
                    ));
                }
                let data = rest[FIXED_LEN..].to_vec();
                let is_last = (flags & FLAG_IS_LAST) != 0;
                if data.len() > BLOB_CHUNK_SIZE {
                    return Err(LanError::Protocol(format!(
                        "FileChunk data exceeds {BLOB_CHUNK_SIZE} bytes"
                    )));
                }
                if data.is_empty() && (!is_last || total_size > 0) {
                    return Err(LanError::Protocol(
                        "FileChunk must carry non-empty data unless total_size == 0 and is_last"
                            .to_string(),
                    ));
                }
                let end = offset.saturating_add(data.len() as u64);
                if end > total_size {
                    return Err(LanError::Protocol(
                        "FileChunk range exceeds declared total_size".to_string(),
                    ));
                }
                Ok(LanFrame::FileChunk {
                    transfer_id,
                    file_index,
                    offset,
                    total_size,
                    is_last,
                    data,
                })
            }
            TAG_FILE_COMPLETE => {
                let (transfer_id, rest) = decode_transfer_id_prefix(payload)?;
                if rest.len() != 4 + 64 {
                    return Err(LanError::Protocol(
                        "invalid FileComplete payload length".to_string(),
                    ));
                }
                let file_index = read_u32_be(&rest[0..4]);
                let sha256 = parse_digest_slice(&rest[4..68])?;
                Ok(LanFrame::FileComplete {
                    transfer_id,
                    file_index,
                    sha256,
                })
            }
            TAG_FILE_CANCEL => {
                let (transfer_id, reason) = decode_transfer_reason_payload(payload)?;
                Ok(LanFrame::FileCancel {
                    transfer_id,
                    reason,
                })
            }
            TAG_FILE_PULL_REQUEST => {
                let (transfer_id, rest) = decode_transfer_id_prefix(payload)?;
                if rest.len() != 4 {
                    return Err(LanError::Protocol(
                        "invalid FilePullRequest payload length".to_string(),
                    ));
                }
                let file_index = read_u32_be(&rest[0..4]);
                Ok(LanFrame::FilePullRequest {
                    transfer_id,
                    file_index,
                })
            }
            other => Err(LanError::Protocol(format!(
                "unknown LAN frame tag 0x{other:02x}"
            ))),
        }
    }
}

fn validate_digest(sha256: &str) -> Result<(), LanError> {
    validate_sha256_hex(sha256).map_err(|err| LanError::InvalidDigest(err.to_string()))
}

fn parse_digest_slice(bytes: &[u8]) -> Result<String, LanError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| LanError::InvalidDigest("sha256 bytes are not valid UTF-8".to_string()))?;
    validate_digest(text)?;
    Ok(text.to_string())
}

fn decode_blob_id_payload(payload: &[u8], kind: &str) -> Result<(u64, String), LanError> {
    if payload.len() != 8 + 64 {
        return Err(LanError::Protocol(format!(
            "invalid {kind} payload length ({})",
            payload.len()
        )));
    }
    let request_id = read_u64_be(&payload[0..8]);
    let sha256 = parse_digest_slice(&payload[8..72])?;
    Ok((request_id, sha256))
}

fn read_u32_be(slice: &[u8]) -> u32 {
    let mut arr = [0u8; 4];
    arr.copy_from_slice(&slice[..4]);
    u32::from_be_bytes(arr)
}

fn read_u64_be(slice: &[u8]) -> u64 {
    let mut arr = [0u8; 8];
    arr.copy_from_slice(&slice[..8]);
    u64::from_be_bytes(arr)
}

fn validate_transfer_id(id: &str) -> Result<(), LanError> {
    if id.trim().is_empty() || id.len() > MAX_TRANSFER_ID_BYTES {
        return Err(LanError::Protocol(format!(
            "transfer_id must be non-empty and <= {MAX_TRANSFER_ID_BYTES} bytes"
        )));
    }
    Ok(())
}

fn decode_transfer_id_prefix(payload: &[u8]) -> Result<(String, &[u8]), LanError> {
    if payload.len() < 2 {
        return Err(LanError::Protocol(
            "file frame missing transfer_id length prefix".to_string(),
        ));
    }
    let tid_len = u16::from_be_bytes([payload[0], payload[1]]) as usize;
    if tid_len == 0 || tid_len > MAX_TRANSFER_ID_BYTES || payload.len() < 2 + tid_len {
        return Err(LanError::Protocol("invalid transfer_id prefix".to_string()));
    }
    let tid = std::str::from_utf8(&payload[2..2 + tid_len])
        .map_err(|_| LanError::Protocol("transfer_id is not valid UTF-8".to_string()))?
        .to_string();
    validate_transfer_id(&tid)?;
    Ok((tid, &payload[2 + tid_len..]))
}

fn encode_transfer_reason_frame(
    tag: u8,
    transfer_id: &str,
    reason: &str,
) -> Result<Vec<u8>, LanError> {
    validate_transfer_id(transfer_id)?;
    let trimmed = if reason.len() > MAX_TRANSFER_REASON_BYTES {
        let mut end = MAX_TRANSFER_REASON_BYTES;
        while end > 0 && !reason.is_char_boundary(end) {
            end -= 1;
        }
        &reason[..end]
    } else {
        reason
    };
    let mut buf = Vec::with_capacity(1 + 2 + transfer_id.len() + trimmed.len());
    buf.push(tag);
    buf.extend_from_slice(&(transfer_id.len() as u16).to_be_bytes());
    buf.extend_from_slice(transfer_id.as_bytes());
    buf.extend_from_slice(trimmed.as_bytes());
    Ok(buf)
}

fn decode_transfer_reason_payload(payload: &[u8]) -> Result<(String, String), LanError> {
    let (transfer_id, rest) = decode_transfer_id_prefix(payload)?;
    if rest.len() > MAX_TRANSFER_REASON_BYTES {
        return Err(LanError::Protocol(
            "file transfer reason exceeds limit".to_string(),
        ));
    }
    let reason = std::str::from_utf8(rest)
        .map_err(|_| LanError::Protocol("file transfer reason is not valid UTF-8".to_string()))?
        .to_string();
    Ok((transfer_id, reason))
}

fn read_i64_be(slice: &[u8]) -> i64 {
    let mut arr = [0u8; 8];
    arr.copy_from_slice(&slice[..8]);
    i64::from_be_bytes(arr)
}

mod hex_bytes_32 {
    use serde::{Deserializer, Serializer, de};

    use crate::config::encode_lower_hex;

    pub fn serialize<S>(bytes: &[u8; 32], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&encode_lower_hex(bytes))
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<[u8; 32], D::Error>
    where
        D: Deserializer<'de>,
    {
        struct HexVisitor;

        impl<'de> de::Visitor<'de> for HexVisitor {
            type Value = [u8; 32];

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a 64-character lowercase hexadecimal string")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                if value.len() != 64 {
                    return Err(E::invalid_length(value.len(), &self));
                }
                let mut out = [0u8; 32];
                let raw = value.as_bytes();
                for idx in 0..32 {
                    let hi = decode_nibble(raw[idx * 2]).ok_or_else(|| {
                        E::invalid_value(de::Unexpected::Str(value), &self)
                    })?;
                    let lo = decode_nibble(raw[idx * 2 + 1]).ok_or_else(|| {
                        E::invalid_value(de::Unexpected::Str(value), &self)
                    })?;
                    out[idx] = (hi << 4) | lo;
                }
                Ok(out)
            }
        }

        deserializer.deserialize_str(HexVisitor)
    }

    fn decode_nibble(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use palex_protocol::{ClipKind, MAX_INLINE_TEXT_BYTES};

    use super::*;
    use crate::config::sha256_hex;

    fn sample_text_item(text: &str) -> ClipItem {
        ClipItem {
            id: "clip-1".to_string(),
            seq: 0,
            origin_device_id: "mac-a".to_string(),
            origin_platform: DevicePlatform::Macos,
            created_at_ms: 1_795_755_000_000,
            kind: ClipKind::Text,
            mime: "text/plain".to_string(),
            sha256: sha256_hex(text.as_bytes()),
            byte_size: text.len() as u64,
            inline_text: Some(text.to_string()),
            thumb_webp_b64: None,
            blob_sha256: None,
            ttl_expires_at_ms: 1_796_359_800_000,
            deleted: false,
        }
    }

    #[test]
    fn encodes_and_decodes_all_lan_frames_with_zero_base64_blob_overhead() {
        let digest = sha256_hex(b"raw-binary-image-data");
        let binary_chunk = vec![0x00, 0xff, 0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a];

        let frames = vec![
            LanFrame::PushItem {
                item: sample_text_item("hello lan p2p"),
            },
            LanFrame::DeleteItem {
                id: "clip-delete-1".to_string(),
            },
            LanFrame::BlobRequest {
                request_id: 7,
                sha256: digest.clone(),
            },
            LanFrame::BlobChunk {
                request_id: 7,
                sha256: digest.clone(),
                offset: 0,
                total_size: binary_chunk.len() as u64,
                is_last: true,
                data: binary_chunk.clone(),
            },
            LanFrame::BlobNotFound {
                request_id: 8,
                sha256: digest,
            },
            LanFrame::Ping {
                ts_ms: 1_795_755_123_456,
            },
            LanFrame::Pong {
                ts_ms: 1_795_755_123_456,
            },
        ];

        for frame in frames {
            let encoded = frame.encode().expect("encode frame");
            if let LanFrame::BlobChunk { ref data, .. } = frame {
                // Header is exactly 90 bytes (1 tag + 8 req_id + 64 sha + 8 off + 8 total + 1 flag).
                assert_eq!(encoded.len(), 90 + data.len());
            }
            let decoded = LanFrame::decode(&encoded).expect("decode frame");
            assert_eq!(decoded, frame);
        }
    }

    #[test]
    fn rejects_invalid_push_items_and_bad_digests() {
        let mut oversized = sample_text_item("ok");
        oversized.inline_text = Some("x".repeat(MAX_INLINE_TEXT_BYTES + 1));
        assert!(LanFrame::PushItem { item: oversized }.encode().is_err());

        let bad_req = LanFrame::BlobRequest {
            request_id: 1,
            sha256: "NOT-A-VALID-SHA256".to_string(),
        };
        assert!(matches!(bad_req.encode(), Err(LanError::InvalidDigest(_))));

        assert!(matches!(
            LanFrame::decode(&[0xfe, 0x01, 0x02]),
            Err(LanError::Protocol(_))
        ));

        // Reject empty non-last BlobChunk and empty BlobChunk for non-zero total_size.
        let sha = sha256_hex(b"non-empty");
        let empty_non_last = LanFrame::BlobChunk {
            request_id: 1,
            sha256: sha.clone(),
            offset: 0,
            total_size: 10,
            is_last: false,
            data: Vec::new(),
        };
        assert!(matches!(empty_non_last.encode(), Err(LanError::Protocol(_))));

        // Craft raw wire bytes for an empty non-last BlobChunk to verify decode rejection too.
        let mut raw_empty_chunk = Vec::with_capacity(90);
        raw_empty_chunk.push(TAG_BLOB_CHUNK);
        raw_empty_chunk.extend_from_slice(&1u64.to_be_bytes());
        raw_empty_chunk.extend_from_slice(sha.as_bytes());
        raw_empty_chunk.extend_from_slice(&0u64.to_be_bytes());
        raw_empty_chunk.extend_from_slice(&10u64.to_be_bytes());
        raw_empty_chunk.push(0); // is_last = false
        assert!(matches!(
            LanFrame::decode(&raw_empty_chunk),
            Err(LanError::Protocol(_))
        ));

        // Empty last chunk with total_size > 0 must also be rejected.
        raw_empty_chunk[89] = FLAG_IS_LAST;
        assert!(matches!(
            LanFrame::decode(&raw_empty_chunk),
            Err(LanError::Protocol(_))
        ));

        // Genuine 0-byte blob (total_size == 0, is_last == true, data = []) remains valid.
        let zero_blob = LanFrame::BlobChunk {
            request_id: 2,
            sha256: sha256_hex(b""),
            offset: 0,
            total_size: 0,
            is_last: true,
            data: Vec::new(),
        };
        let encoded_zero = zero_blob.encode().expect("0-byte blob valid");
        assert_eq!(LanFrame::decode(&encoded_zero).expect("decode 0-byte"), zero_blob);
    }

    #[test]
    fn handshake_messages_roundtrip_json_compactly() {
        let hello = ClientHello {
            version: 1,
            device_id: "mac-a".to_string(),
            platform: DevicePlatform::Macos,
            nonce_a: [0xabu8; 32],
            listen_port: 48787,
        };
        let encoded = serde_json::to_vec(&hello).expect("encode hello");
        assert!(encoded.len() < 256);
        let decoded: ClientHello = serde_json::from_slice(&encoded).expect("decode hello");
        assert_eq!(decoded, hello);
    }

    #[test]
    fn file_transfer_frames_roundtrip_including_large_declared_totals() {
        let frames = vec![
            LanFrame::FileOffer {
                offer: FileOfferPayload {
                    transfer_id: "xfer-123".to_string(),
                    source_mode: FileTransferSourceMode::ExplicitSend,
                    auto_accept: true,
                    total_bytes: 5 * 1024 * 1024 * 1024,
                    files: vec![FileOfferEntry {
                        file_index: 0,
                        file_name: "video.mkv".to_string(),
                        byte_size: 5 * 1024 * 1024 * 1024,
                        mime: "video/x-matroska".to_string(),
                        sha256: None,
                    }],
                },
            },
            LanFrame::FileAccept {
                transfer_id: "xfer-123".to_string(),
                file_index: 0,
                offset: 0,
            },
            LanFrame::FileChunk {
                transfer_id: "xfer-123".to_string(),
                file_index: 0,
                offset: 2 * 1024 * 1024 * 1024,
                total_size: 5 * 1024 * 1024 * 1024,
                is_last: false,
                data: vec![0x5au8; 4096],
            },
            LanFrame::FileComplete {
                transfer_id: "xfer-123".to_string(),
                file_index: 0,
                sha256: sha256_hex(b"ok"),
            },
            LanFrame::FileReject {
                transfer_id: "xfer-123".to_string(),
                reason: "disk full".to_string(),
            },
            LanFrame::FileCancel {
                transfer_id: "xfer-123".to_string(),
                reason: "user cancelled".to_string(),
            },
            LanFrame::FilePullRequest {
                transfer_id: "xfer-123".to_string(),
                file_index: 0,
            },
        ];

        for frame in frames {
            assert!(frame.is_file_frame());
            let encoded = frame.encode().expect("encode file frame");
            let decoded = LanFrame::decode(&encoded).expect("decode file frame");
            assert_eq!(decoded, frame);
        }
    }
}
