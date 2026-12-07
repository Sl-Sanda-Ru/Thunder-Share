//! thunder-share core: discovery, secure transport and the file-transfer engine.
#![forbid(unsafe_op_in_unsafe_fn)]

pub mod config;
pub mod discovery;
pub mod history;
pub mod identity;
pub mod netif;
pub mod node;
pub mod pathsafe;
pub mod proto;
pub mod receiver;
pub mod sender;
pub mod speedtest;
pub mod tls;
pub mod transfer;
pub mod trust;
pub mod util;

pub use config::{NetworkMode, Paths, Settings};
pub use identity::DeviceId;
pub use node::{Node, NodeError, NodeEvent, NodeOptions, PeerInfo};
pub use proto::TransferId;
pub use transfer::{Direction, TransferInfo, TransferState};
