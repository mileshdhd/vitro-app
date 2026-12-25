//! Vitro core: protocol, encryption, picture codec, session logic.
pub mod audio;
pub mod client;
pub mod code;
pub mod codec;
pub mod crypto;
pub mod devices;
pub mod files;
pub mod hostsvc;
#[cfg(feature = "internet")]
pub mod internet;
pub mod meeting;
pub mod msg;
pub mod reach;
pub mod relay;
pub mod room;
pub mod session;
mod transport;
#[cfg(feature = "internet")]
pub mod tunnel;
pub mod wire;

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
