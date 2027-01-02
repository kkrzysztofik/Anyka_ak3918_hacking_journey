//! Command handlers for known commands the core server delegates here.
//!
//! [`decode`] holds the pure payload/response codecs; [`vi`] implements the
//! camera-sensor commands against the [`crate::backend`] object table.
//! [`venc`] implements the encoder commands. Later phases add OSD, ISP, and
//! audio handler modules beside these.

pub mod decode;
pub mod venc;
pub mod vi;
