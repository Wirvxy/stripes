//! Wire protocol shared by the PC host, the test hosts and (mirrored in Swift) the iPhone app.
//!
//! Everything runs over one UDP socket. See PROTOCOL.md for the layout.
pub mod assembler;
pub mod client;
pub mod crypto;
pub mod server;
pub mod video;
pub mod wire;
