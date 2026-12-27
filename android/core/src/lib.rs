//! The fast part of Stripes for Android: network, video, touch and keys. Kotlin only shows views.
//!
//! Everything except `codec` and `jni` also runs on a PC, where the tests use the real PC side of
//! the protocol.
#[cfg(target_os = "android")]
mod codec;
pub mod control;
pub mod gesture;
pub mod header;
#[cfg(target_os = "android")]
mod jni;
pub mod keys;
pub mod link;
pub mod pairing;
pub mod udp;
