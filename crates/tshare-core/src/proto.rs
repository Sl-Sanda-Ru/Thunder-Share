//! Wire protocol "TSP/1" (see `docs/PROTOCOL_SPECIFICATION.md`).
//!
//! Every TCP connection is TLS 1.3 with ALPN `tshare/1`. Inside the TLS stream the data
//! is a sequence of frames:
//!
//! ```text
//! +----------------+--------+---------------------------+
//! | len: u32 (LE)  | kind:u8| body (len - 1 bytes)      |
//! +----------------+--------+---------------------------+
//! ```
//!
//! * `kind = 1` — control message, body is a postcard-encoded [`Msg`].
//! * `kind = 2` — data block, body is a 48-byte [`BlockHeader`] followed by the payload.

use serde::{Deserialize, Serialize};
use std::fmt;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Current protocol version.
pub const PROTOCOL_VERSION: u16 = 1;
/// Oldest protocol version this build can talk to.
pub const MIN_PROTOCOL_VERSION: u16 = 1;
/// TLS ALPN identifier.
pub const ALPN: &[u8] = b"tshare/1";
/// Default TCP listening port.
pub const DEFAULT_TCP_PORT: u16 = 47100;
/// Default UDP discovery port.
pub const DISCOVERY_PORT: u16 = 47101;

/// Maximum size of a control frame body.
pub const MAX_CONTROL_FRAME: usize = 16 * 1024 * 1024;
/// Maximum control frame body accepted before the peer is trusted (handshake, pairing).
/// Unpaired peers may only ping and pair, which needs a few hundred bytes at most.
pub const MAX_CONTROL_FRAME_UNTRUSTED: usize = 64 * 1024;
/// Maximum payload of a data block.
pub const MAX_BLOCK_SIZE: u32 = 16 * 1024 * 1024;
/// Minimum negotiated block size.
pub const MIN_BLOCK_SIZE: u32 = 64 * 1024;
/// Default block size.
pub const DEFAULT_BLOCK_SIZE: u32 = 4 * 1024 * 1024;
/// Maximum number of entries in one transfer.
pub const MAX_ENTRIES: u32 = 1_000_000;
/// Maximum entries per `OfferEntries` page.
pub const MAX_ENTRIES_PER_PAGE: usize = 4096;
/// Maximum length of a relative path in bytes.
pub const MAX_PATH_BYTES: usize = 4096;
/// Maximum device name length in bytes.
pub const MAX_NAME_BYTES: usize = 128;
/// Maximum number of parallel data connections per transfer.
pub const MAX_STREAMS: u8 = 16;

pub const FRAME_CONTROL: u8 = 1;
pub const FRAME_DATA: u8 = 2;
/// Size of the block header inside a data frame.
pub const BLOCK_HEADER_LEN: usize = 48;

/// 128-bit transfer identifier.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TransferId(pub [u8; 16]);

impl TransferId {
    pub fn random() -> Self {
        let mut b = [0u8; 16];
        getrandom::fill(&mut b).expect("OS RNG unavailable");
        TransferId(b)
    }
    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }
    pub fn from_hex(s: &str) -> Option<Self> {
        let v = hex::decode(s).ok()?;
        Some(TransferId(v.try_into().ok()?))
    }
    /// Short form shown to users.
    pub fn short(&self) -> String {
        hex::encode(&self.0[..4])
    }
}
impl fmt::Debug for TransferId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "T{}", self.short())
    }
}
impl fmt::Display for TransferId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// Purpose of a connection, declared in `Hello`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    /// Long-lived control channel (one per peer pair).
    Control,
    /// Bulk data channel bound to one outgoing transfer of the connecting side.
    Data { transfer: TransferId, stream: u8 },
    /// Memory-to-memory link speed test stream (paired peers only).
    SpeedTest { download: bool, duration_ms: u32, stream: u8 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryKind {
    Dir,
    File {
        size: u64,
        /// Modification time, nanoseconds since the Unix epoch (if known).
        mtime_ns: Option<i64>,
        /// Unix executable bit (ignored on Windows).
        executable: bool,
    },
}

/// One item of a transfer manifest. `path` is relative, `/`-separated, UTF-8.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub path: String,
    pub kind: EntryKind,
}

impl Entry {
    pub fn size(&self) -> u64 {
        match self.kind {
            EntryKind::File { size, .. } => size,
            EntryKind::Dir => 0,
        }
    }
    pub fn is_file(&self) -> bool {
        matches!(self.kind, EntryKind::File { .. })
    }
}

/// Received-block map for one partially transferred file, as inclusive-exclusive block ranges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartialFile {
    pub file: u32,
    pub done: Vec<(u64, u64)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RejectReason {
    Declined,
    NotPaired,
    Busy,
    InvalidManifest,
    InsufficientSpace,
    Unsupported,
}

impl fmt::Display for RejectReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            RejectReason::Declined => "declined by the receiver",
            RejectReason::NotPaired => "devices are not paired",
            RejectReason::Busy => "receiver is busy",
            RejectReason::InvalidManifest => "invalid file list",
            RejectReason::InsufficientSpace => "not enough free space on the receiver",
            RejectReason::Unsupported => "unsupported request",
        };
        f.write_str(s)
    }
}

/// Control messages.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Msg {
    Hello {
        version: u16,
        min_version: u16,
        device_name: String,
        os: String,
        app_version: String,
        /// TCP port the sender accepts connections on (None = not listening).
        listen_port: Option<u16>,
        role: Role,
    },
    HelloAck {
        version: u16,
        device_name: String,
        os: String,
        app_version: String,
        /// Whether the responder already trusts the initiator.
        trusted: bool,
        listen_port: Option<u16>,
    },
    /// Ask the peer to start numeric-comparison pairing.
    PairRequest,
    /// User decision for the pairing (after comparing the code).
    PairConfirm {
        accept: bool,
    },
    Ping {
        nonce: u64,
    },
    Pong {
        nonce: u64,
    },
    /// Announce an outgoing transfer. Followed by `OfferEntries` pages.
    Offer {
        transfer: TransferId,
        total_entries: u32,
        total_bytes: u64,
        block_size: u32,
        streams: u8,
        /// True when re-offering an interrupted transfer.
        resume: bool,
    },
    OfferEntries {
        transfer: TransferId,
        first_index: u32,
        entries: Vec<Entry>,
    },
    /// Receiver accepts; lists files to skip (already complete) and partial block maps.
    Accept {
        transfer: TransferId,
        skip_files: Vec<u32>,
        partial: Vec<PartialFile>,
    },
    Reject {
        transfer: TransferId,
        reason: RejectReason,
    },
    Pause {
        transfer: TransferId,
    },
    Resume {
        transfer: TransferId,
    },
    Cancel {
        transfer: TransferId,
        reason: String,
    },
    /// Receiver: file verified and moved into place.
    FileDone {
        transfer: TransferId,
        file: u32,
    },
    /// Receiver: file could not be stored; sender skips it.
    FileFailed {
        transfer: TransferId,
        file: u32,
        error: String,
    },
    /// Sender: every scheduled block has been written to the data streams.
    SenderDone {
        transfer: TransferId,
    },
    /// Receiver: all files stored. Transfer is finished.
    TransferComplete {
        transfer: TransferId,
    },
    Error {
        message: String,
    },
    Bye,
}

/// Header of a data frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockHeader {
    pub file: u32,
    pub block: u64,
    pub len: u32,
    pub hash: [u8; 32],
}

impl BlockHeader {
    pub fn encode(&self) -> [u8; BLOCK_HEADER_LEN] {
        let mut b = [0u8; BLOCK_HEADER_LEN];
        b[0..4].copy_from_slice(&self.file.to_le_bytes());
        b[4..12].copy_from_slice(&self.block.to_le_bytes());
        b[12..16].copy_from_slice(&self.len.to_le_bytes());
        b[16..48].copy_from_slice(&self.hash);
        b
    }
    pub fn decode(b: &[u8; BLOCK_HEADER_LEN]) -> Self {
        BlockHeader {
            file: u32::from_le_bytes(b[0..4].try_into().unwrap()),
            block: u64::from_le_bytes(b[4..12].try_into().unwrap()),
            len: u32::from_le_bytes(b[12..16].try_into().unwrap()),
            hash: b[16..48].try_into().unwrap(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ProtoError {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("frame too large ({0} bytes)")]
    TooLarge(usize),
    #[error("malformed frame: {0}")]
    Malformed(&'static str),
    #[error("decode error: {0}")]
    Decode(#[from] postcard::Error),
    #[error("connection closed by peer")]
    Closed,
}

/// A decoded frame.
#[derive(Debug)]
pub enum Frame {
    Control(Msg),
    /// Data block; payload is read into the caller-provided buffer.
    Data(BlockHeader),
}

pub fn encode_msg(msg: &Msg) -> Result<Vec<u8>, ProtoError> {
    let body = postcard::to_stdvec(msg)?;
    if body.len() > MAX_CONTROL_FRAME {
        return Err(ProtoError::TooLarge(body.len()));
    }
    let mut out = Vec::with_capacity(body.len() + 5);
    out.extend_from_slice(&((body.len() + 1) as u32).to_le_bytes());
    out.push(FRAME_CONTROL);
    out.extend_from_slice(&body);
    Ok(out)
}

pub fn decode_msg(body: &[u8]) -> Result<Msg, ProtoError> {
    let (msg, rest) = postcard::take_from_bytes::<Msg>(body)?;
    if !rest.is_empty() {
        return Err(ProtoError::Malformed("trailing bytes after control message"));
    }
    Ok(msg)
}

pub async fn write_msg<W: AsyncWrite + Unpin>(w: &mut W, msg: &Msg) -> Result<(), ProtoError> {
    let buf = encode_msg(msg)?;
    w.write_all(&buf).await?;
    w.flush().await?;
    Ok(())
}

/// Write a data frame (header + payload) without copying the payload.
pub async fn write_block<W: AsyncWrite + Unpin>(w: &mut W, hdr: &BlockHeader, payload: &[u8]) -> Result<(), ProtoError> {
    debug_assert_eq!(hdr.len as usize, payload.len());
    let total = 1 + BLOCK_HEADER_LEN + payload.len();
    let mut head = [0u8; 5 + BLOCK_HEADER_LEN];
    head[0..4].copy_from_slice(&(total as u32).to_le_bytes());
    head[4] = FRAME_DATA;
    head[5..].copy_from_slice(&hdr.encode());
    w.write_all(&head).await?;
    w.write_all(payload).await?;
    Ok(())
}

/// Read one frame. Data payloads are read into `data_buf` (resized to the payload length).
/// `allow_data` controls whether data frames are acceptable on this connection.
pub async fn read_frame<R: AsyncRead + Unpin>(r: &mut R, data_buf: &mut Vec<u8>, allow_data: bool) -> Result<Frame, ProtoError> {
    read_frame_limited(r, data_buf, allow_data, MAX_CONTROL_FRAME).await
}

/// [`read_frame`] with a caller-chosen cap on the control frame body (for example
/// [`MAX_CONTROL_FRAME_UNTRUSTED`] before the peer is paired). The cap is checked before
/// anything is allocated.
pub async fn read_frame_limited<R: AsyncRead + Unpin>(
    r: &mut R,
    data_buf: &mut Vec<u8>,
    allow_data: bool,
    max_control: usize,
) -> Result<Frame, ProtoError> {
    let mut lenb = [0u8; 4];
    match r.read_exact(&mut lenb).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Err(ProtoError::Closed),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_le_bytes(lenb) as usize;
    if len == 0 {
        return Err(ProtoError::Malformed("zero-length frame"));
    }
    let mut kind = [0u8; 1];
    r.read_exact(&mut kind).await?;
    match kind[0] {
        FRAME_CONTROL => {
            let body_len = len - 1;
            if body_len > max_control.min(MAX_CONTROL_FRAME) {
                return Err(ProtoError::TooLarge(body_len));
            }
            let mut body = vec![0u8; body_len];
            r.read_exact(&mut body).await?;
            Ok(Frame::Control(decode_msg(&body)?))
        }
        FRAME_DATA => {
            if !allow_data {
                return Err(ProtoError::Malformed("data frame on control connection"));
            }
            if len < 1 + BLOCK_HEADER_LEN {
                return Err(ProtoError::Malformed("short data frame"));
            }
            let mut hb = [0u8; BLOCK_HEADER_LEN];
            r.read_exact(&mut hb).await?;
            let hdr = BlockHeader::decode(&hb);
            let payload_len = len - 1 - BLOCK_HEADER_LEN;
            if payload_len != hdr.len as usize {
                return Err(ProtoError::Malformed("block length mismatch"));
            }
            if hdr.len > MAX_BLOCK_SIZE {
                return Err(ProtoError::TooLarge(hdr.len as usize));
            }
            data_buf.resize(payload_len, 0);
            r.read_exact(&mut data_buf[..]).await?;
            Ok(Frame::Data(hdr))
        }
        _ => Err(ProtoError::Malformed("unknown frame kind")),
    }
}

/// Number of blocks of a file of `size` bytes.
pub fn block_count(size: u64, block_size: u32) -> u64 {
    size.div_ceil(block_size as u64)
}

/// Length of block `index` of a file of `size` bytes.
pub fn block_len(size: u64, block_size: u32, index: u64) -> u32 {
    let start = index * block_size as u64;
    let end = (start + block_size as u64).min(size);
    end.saturating_sub(start) as u32
}

/// Validate negotiated transfer parameters received in an `Offer`.
pub fn validate_offer_params(total_entries: u32, block_size: u32, streams: u8) -> Result<(), &'static str> {
    if total_entries == 0 || total_entries > MAX_ENTRIES {
        return Err("entry count out of range");
    }
    if !(MIN_BLOCK_SIZE..=MAX_BLOCK_SIZE).contains(&block_size) || !block_size.is_power_of_two() {
        return Err("block size out of range");
    }
    if streams == 0 || streams > MAX_STREAMS {
        return Err("stream count out of range");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn control_roundtrip() {
        let msgs = vec![
            Msg::Hello {
                version: 1,
                min_version: 1,
                device_name: "pc".into(),
                os: "linux".into(),
                app_version: "0.1".into(),
                listen_port: Some(47100),
                role: Role::Data { transfer: TransferId([7; 16]), stream: 3 },
            },
            Msg::OfferEntries {
                transfer: TransferId([1; 16]),
                first_index: 0,
                entries: vec![
                    Entry { path: "a/b.txt".into(), kind: EntryKind::File { size: 5, mtime_ns: Some(-1), executable: true } },
                    Entry { path: "a".into(), kind: EntryKind::Dir },
                ],
            },
            Msg::Accept {
                transfer: TransferId([2; 16]),
                skip_files: vec![1, 2],
                partial: vec![PartialFile { file: 3, done: vec![(0, 4)] }],
            },
            Msg::Bye,
        ];
        let mut buf = Vec::new();
        for m in &msgs {
            write_msg(&mut buf, m).await.unwrap();
        }
        let mut rd = &buf[..];
        let mut db = Vec::new();
        for m in &msgs {
            match read_frame(&mut rd, &mut db, false).await.unwrap() {
                Frame::Control(got) => assert_eq!(&got, m),
                _ => panic!(),
            }
        }
        assert!(matches!(read_frame(&mut rd, &mut db, false).await, Err(ProtoError::Closed)));
    }

    #[tokio::test]
    async fn data_roundtrip_and_rejects() {
        let payload = vec![0xAB; 1000];
        let hdr = BlockHeader { file: 9, block: 1 << 40, len: 1000, hash: *blake3::hash(&payload).as_bytes() };
        let mut buf = Vec::new();
        write_block(&mut buf, &hdr, &payload).await.unwrap();
        let mut db = Vec::new();
        match read_frame(&mut &buf[..], &mut db, true).await.unwrap() {
            Frame::Data(h) => {
                assert_eq!(h, hdr);
                assert_eq!(db, payload);
            }
            _ => panic!(),
        }
        // Data frame on a control-only connection is rejected.
        assert!(read_frame(&mut &buf[..], &mut db, false).await.is_err());
        // Length mismatch.
        let mut bad = buf.clone();
        bad[0..4].copy_from_slice(&((1 + 48 + 999) as u32).to_le_bytes());
        assert!(read_frame(&mut &bad[..], &mut db, true).await.is_err());
        // Oversized control frame is rejected before allocation.
        let mut huge = Vec::new();
        huge.extend_from_slice(&u32::MAX.to_le_bytes());
        huge.push(FRAME_CONTROL);
        assert!(matches!(read_frame(&mut &huge[..], &mut db, false).await, Err(ProtoError::TooLarge(_))));
        // A frame that is fine after pairing is too large before it.
        let big = encode_msg(&Msg::Error { message: "x".repeat(100 * 1024) }).unwrap();
        assert!(read_frame(&mut &big[..], &mut db, false).await.is_ok());
        assert!(matches!(
            read_frame_limited(&mut &big[..], &mut db, false, MAX_CONTROL_FRAME_UNTRUSTED).await,
            Err(ProtoError::TooLarge(_))
        ));
        // Unknown kind.
        let unk = [5u8, 0, 0, 0, 9, 0, 0, 0, 0];
        assert!(read_frame(&mut &unk[..], &mut db, true).await.is_err());
    }

    #[test]
    fn block_math() {
        assert_eq!(block_count(0, 4096), 0);
        assert_eq!(block_count(1, 4096), 1);
        assert_eq!(block_count(8192, 4096), 2);
        assert_eq!(block_count(8193, 4096), 3);
        assert_eq!(block_len(8193, 4096, 2), 1);
        assert_eq!(block_len(8193, 4096, 0), 4096);
        // > 100 GB file
        let size = 150u64 * 1024 * 1024 * 1024 + 17;
        let n = block_count(size, DEFAULT_BLOCK_SIZE);
        assert_eq!(block_len(size, DEFAULT_BLOCK_SIZE, n - 1), 17);
    }

    #[test]
    fn offer_validation() {
        assert!(validate_offer_params(1, DEFAULT_BLOCK_SIZE, 4).is_ok());
        assert!(validate_offer_params(0, DEFAULT_BLOCK_SIZE, 4).is_err());
        assert!(validate_offer_params(1, 3000, 4).is_err());
        assert!(validate_offer_params(1, DEFAULT_BLOCK_SIZE, 0).is_err());
        assert!(validate_offer_params(1, DEFAULT_BLOCK_SIZE, 17).is_err());
    }
}
