//! Video encoder service and hardware back end.

pub mod hantro;
pub mod service;

pub use service::{
    EncodedFrame, EncoderId, EncoderSpec, VencError, VencService, VencStream, VideoChannel,
    output_buffer_bytes,
};
