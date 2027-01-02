//! Command handlers for known commands the core server delegates here.
//!
//! [`decode`] holds the pure payload/response codecs; [`vi`] implements the
//! camera-sensor commands against the [`crate::backend`] object table. Later
//! phases add VENC, VPSS, OSD, ISP, and audio handler modules beside these.

pub mod decode;
pub mod vi;
