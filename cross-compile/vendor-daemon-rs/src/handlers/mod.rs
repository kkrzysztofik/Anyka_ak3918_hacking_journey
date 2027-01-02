//! Command handlers for known commands the core server delegates here.
//!
//! [`decode`] holds the pure payload/response codecs; [`vi`] implements the
//! camera-sensor commands against the [`crate::backend`] object table.
//! [`venc`] implements the encoder commands; [`osd`] implements the overlay
//! commands. Later phases add ISP and audio handler modules beside these.

pub mod decode;
pub mod osd;
pub mod venc;
pub mod vi;
