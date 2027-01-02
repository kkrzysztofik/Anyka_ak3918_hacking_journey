//! Hardware-independent core of the Anyka vendor daemon (Phase 6a).
//!
//! This crate reproduces the wire protocol, shared-memory frame ring, object
//! tokens, push timestamp policy, and socket/lifecycle server of the C
//! `vendor-daemon` without any hardware or vendor-library dependency. The C
//! daemon remains the production daemon; this crate is host-tested only.

pub mod audio_push;
pub mod backend;
pub mod handlers;
pub mod logging;
pub mod object;
pub mod protocol;
pub mod push;
pub mod ring;
pub mod server;
pub mod sound;
pub mod sys;
