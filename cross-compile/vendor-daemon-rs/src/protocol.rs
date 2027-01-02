//! Wire protocol constants, command classification, and framing for the
//! vendor-daemon IPC protocol.
//!
//! Every constant here is pinned to the C daemon's `protocol.h` and the
//! `onvif-rust` client; see the Phase 6a design for the compatibility
//! contract.

#[cfg(test)]
mod tests;

// ---- IPC socket paths -----------------------------------------------------

/// Control socket path (formerly `/tmp/vendor-daemon.sock`).
pub const CTRL_SOCKET_PATH: &str = "/tmp/vd-ctrl.sock";
/// Main-stream frame notification socket path.
pub const FRAME_MAIN_SOCKET_PATH: &str = "/tmp/vd-frame-main.sock";
/// Sub-stream frame notification socket path.
pub const FRAME_SUB_SOCKET_PATH: &str = "/tmp/vd-frame-sub.sock";

// ---- Request / response constants -----------------------------------------

/// Maximum request size in bytes (1 MiB); larger lengths disconnect.
pub const MAX_REQUEST_SIZE: u32 = 1_048_576;
/// Successful status code.
pub const STATUS_OK: i32 = 0;
/// Generic error status code.
pub const STATUS_ERROR: i32 = -1;
/// Handle belongs to a dead daemon generation, a reused slot, or the wrong
/// object kind.
pub const VD_STATUS_STALE_EPOCH: i32 = -2;
/// A play request arrived while the single AO worker was busy.
pub const VD_STATUS_BUSY: i32 = -3;

/// Maximum simultaneous clients (control + streaming + snapshot + spare).
pub const MAX_CLIENTS: usize = 4;

// ---- Command IDs -----------------------------------------------------------

/// Video input: match the attached sensor.
pub const CMD_VI_MATCH_SENSOR: i32 = 1;
/// Video input: open a VI device.
pub const CMD_VI_OPEN: i32 = 2;
/// Video input: close a VI device.
pub const CMD_VI_CLOSE: i32 = 3;
/// Video input: query sensor resolution (non-lifecycle).
pub const CMD_VI_GET_SENSOR_RESOLUTION: i32 = 4;
/// Video input: set channel attributes.
pub const CMD_VI_SET_CHANNEL_ATTR: i32 = 5;
/// Video input: start capture.
pub const CMD_VI_CAPTURE_ON: i32 = 6;
/// Video input: stop capture.
pub const CMD_VI_CAPTURE_OFF: i32 = 7;
/// VPSS: init (C answers a no-op OK).
pub const CMD_VPSS_INIT: i32 = 8;
/// VPSS: destroy (C answers a no-op OK).
pub const CMD_VPSS_DESTROY: i32 = 9;
/// VENC: set the configuration path.
pub const CMD_VENC_SET_CFG_PATH: i32 = 10;
/// VENC: open an encoder.
pub const CMD_VENC_OPEN: i32 = 11;
/// VENC: close an encoder.
pub const CMD_VENC_CLOSE: i32 = 12;
/// VENC: set rate control (non-lifecycle).
pub const CMD_VENC_SET_RC: i32 = 13;
/// VENC: request an I-frame (non-lifecycle).
pub const CMD_VENC_SET_IFRAME: i32 = 14;
/// VENC: request a push stream.
pub const CMD_VENC_REQUEST_STREAM: i32 = 15;
/// VENC: reserved (pull path removed); C answers STATUS_ERROR.
pub const CMD_VENC_GET_STREAM: i32 = 16;
/// VENC: reserved (pull path removed); C answers STATUS_ERROR.
pub const CMD_VENC_RELEASE_STREAM: i32 = 17;
/// VENC: cancel a pushed stream.
pub const CMD_VENC_CANCEL_STREAM: i32 = 18;
/// VENC: start push-based frame delivery (non-lifecycle).
pub const CMD_VENC_START_PUSH: i32 = 19;
/// VENC: stop push-based frame delivery (non-lifecycle).
pub const CMD_VENC_STOP_PUSH: i32 = 20;
/// Video input: set flip/mirror (appended after 20 to preserve the wire).
pub const CMD_VI_SET_FLIP_MIRROR: i32 = 21;
/// OSD: init.
pub const CMD_OSD_INIT: i32 = 22;
/// OSD: set a rectangle.
pub const CMD_OSD_SET_RECT: i32 = 23;
/// OSD: draw a string.
pub const CMD_OSD_DRAW_STR: i32 = 24;
/// OSD: set enable.
pub const CMD_OSD_SET_ENABLE: i32 = 25;
/// OSD: set style.
pub const CMD_OSD_SET_STYLE: i32 = 26;
// 27..=49 unused in the C wire protocol.
/// AI: open an audio input.
pub const CMD_AI_OPEN: i32 = 50;
/// AI: close an audio input.
pub const CMD_AI_CLOSE: i32 = 51;
/// AI: set ADC volume (non-lifecycle).
pub const CMD_AI_SET_ADC_VOLUME: i32 = 52;
/// AI: set ASLC volume (non-lifecycle).
pub const CMD_AI_SET_ASLC_VOLUME: i32 = 53;
/// AENC: open an audio encoder.
pub const CMD_AENC_OPEN: i32 = 54;
/// AENC: close an audio encoder.
pub const CMD_AENC_CLOSE: i32 = 55;
/// AENC: set encoder attributes.
pub const CMD_AENC_SET_ATTR: i32 = 56;
/// Audio: start push-mode streaming.
pub const CMD_AUDIO_START_PUSH: i32 = 57;
/// Audio: stop push-mode streaming.
pub const CMD_AUDIO_STOP_PUSH: i32 = 58;
/// Audio: play a sound file (async accept).
pub const CMD_AUDIO_PLAY: i32 = 59;
// 60..=99 unused in the C wire protocol.
/// ISP: set brightness (non-lifecycle).
pub const CMD_ISP_SET_BRIGHTNESS: i32 = 100;
/// ISP: set contrast.
pub const CMD_ISP_SET_CONTRAST: i32 = 101;
/// ISP: set saturation.
pub const CMD_ISP_SET_SATURATION: i32 = 102;
/// ISP: set sharpness.
pub const CMD_ISP_SET_SHARPNESS: i32 = 103;
/// ISP: set IR filter.
pub const CMD_ISP_SET_IR_FILTER: i32 = 104;
/// ISP: set WDR.
pub const CMD_ISP_SET_WDR: i32 = 105;
/// ISP: get AE luma.
pub const CMD_ISP_GET_AE_LUMA: i32 = 106;
/// ISP: get lumen factor.
pub const CMD_ISP_GET_LUM_FACTOR: i32 = 107;
/// ISP: get AE attributes.
pub const CMD_ISP_GET_AE_ATTR: i32 = 108;
// 109 unused: the plan's Task 10 proposed reclaiming it for an AE command;
// the AE commands were appended at 120 instead (append-only wire protocol).
/// ISP: get AWB statistics.
pub const CMD_ISP_GET_AWB_STAT: i32 = 110;
/// ISP: set BLC.
pub const CMD_ISP_SET_BLC: i32 = 111;
/// ISP: set white-balance type.
pub const CMD_ISP_SET_WB_TYPE: i32 = 112;
/// ISP: set manual white-balance attributes.
pub const CMD_ISP_SET_MWB_ATTR: i32 = 113;
/// ISP: get manual white-balance attributes.
pub const CMD_ISP_GET_MWB_ATTR: i32 = 114;
/// ISP: set hue.
pub const CMD_ISP_SET_HUE: i32 = 115;
/// ISP: set power-line frequency.
pub const CMD_ISP_SET_POWER_HZ: i32 = 116;
/// ISP: set style id.
pub const CMD_ISP_SET_STYLE_ID: i32 = 117;
/// ISP: get BLC.
pub const CMD_ISP_GET_BLC: i32 = 118;
// 119 unused (see the 109 note above).
/// ISP: get the AE run info (36-byte `vpss_isp_ae_run_info`).
pub const CMD_ISP_AE_GET_RUN_INFO: i32 = 120;
// 121..=199 unused in the C wire protocol.
/// Utility: get the last SDK error number.
pub const CMD_GET_ERROR_NO: i32 = 200;
/// Utility: get the last SDK error string.
pub const CMD_GET_ERROR_STR: i32 = 201;
// 202..=254 unused in the C wire protocol.
/// Session: shut the daemon down (lifecycle).
pub const CMD_SHUTDOWN: i32 = 255;
// 256..=299 unused in the C wire protocol.
/// Session: attach handshake; never requires control ownership.
pub const CMD_HELLO: i32 = 300;

// ---- Frame notification flags and stream ids ------------------------------

/// Notification flag: this is the last fragment of a frame.
pub const VD_NOTIFY_LAST_FRAGMENT: u32 = 1 << 0;
/// Notification flag: the frame traveled via socket fallback.
pub const VD_NOTIFY_SOCKET_FALLBACK: u32 = 1 << 1;
/// Notification flag: the frame was dropped.
pub const VD_NOTIFY_FRAME_DROPPED: u32 = 1 << 2;

/// Main video stream id.
pub const STREAM_MAIN: u32 = 0;
/// Sub video stream id.
pub const STREAM_SUB: u32 = 1;
/// Audio stream id.
pub const STREAM_AUDIO: u32 = 2;

// ---- Framing ---------------------------------------------------------------

/// Encode an 8-byte request header: `[i32 cmd_id][u32 len]`, little-endian.
pub fn encode_request_header(command: i32, length: u32) -> [u8; 8] {
    let mut out = [0u8; 8];
    out[..4].copy_from_slice(&command.to_le_bytes());
    out[4..].copy_from_slice(&length.to_le_bytes());
    out
}

/// Decode an 8-byte request header into `(cmd_id, length)`.
pub fn decode_request_header(bytes: &[u8; 8]) -> (i32, u32) {
    // The input is statically 8 bytes, so the fixed-size copies cannot panic.
    let mut cmd = [0u8; 4];
    cmd.copy_from_slice(&bytes[..4]);
    let mut len = [0u8; 4];
    len.copy_from_slice(&bytes[4..]);
    (i32::from_le_bytes(cmd), u32::from_le_bytes(len))
}

/// Encode a full response frame: `[i32 status][u32 len][payload]`.
pub fn encode_response(status: i32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&status.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// Decode an 8-byte response header into `(status, len)`.
pub fn decode_response_header(bytes: &[u8; 8]) -> (i32, u32) {
    // The input is statically 8 bytes, so the fixed-size copies cannot panic.
    let mut status = [0u8; 4];
    status.copy_from_slice(&bytes[..4]);
    let mut len = [0u8; 4];
    len.copy_from_slice(&bytes[4..]);
    (i32::from_le_bytes(status), u32::from_le_bytes(len))
}

/// A 20-byte frame notification, five little-endian `u32`s.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameNotification {
    /// Ring slot index that received the frame.
    pub slot_index: u32,
    /// Frame data length in bytes.
    pub frame_len: u32,
    /// Notification flags (bits 0..2).
    pub flags: u32,
    /// Stream the frame was encoded into.
    pub stream_id: u32,
    /// Frame sequence number.
    pub seq_no: u32,
}

impl FrameNotification {
    /// Serialize to the 20-byte little-endian wire form.
    pub fn to_le_bytes(&self) -> [u8; 20] {
        let mut out = [0u8; 20];
        out[..4].copy_from_slice(&self.slot_index.to_le_bytes());
        out[4..8].copy_from_slice(&self.frame_len.to_le_bytes());
        out[8..12].copy_from_slice(&self.flags.to_le_bytes());
        out[12..16].copy_from_slice(&self.stream_id.to_le_bytes());
        out[16..20].copy_from_slice(&self.seq_no.to_le_bytes());
        out
    }

    /// Deserialize from the 20-byte little-endian wire form.
    pub fn from_le_bytes(bytes: &[u8; 20]) -> Self {
        // The input is statically 20 bytes, so the fixed-size copies cannot panic.
        let mut field = [0u8; 4];
        let mut next = |range: std::ops::Range<usize>| -> u32 {
            field.copy_from_slice(&bytes[range]);
            u32::from_le_bytes(field)
        };
        Self {
            slot_index: next(0..4),
            frame_len: next(4..8),
            flags: next(8..12),
            stream_id: next(12..16),
            seq_no: next(16..20),
        }
    }
}

/// Classify a command as a hardware lifecycle command (C `is_lifecycle_cmd`).
///
/// Lifecycle commands alter hardware state and may only be issued by the
/// control client. `CMD_HELLO` is exempt; `CMD_SHUTDOWN` is lifecycle.
pub fn is_lifecycle_command(command: i32) -> bool {
    matches!(
        command,
        CMD_VI_MATCH_SENSOR
            | CMD_VI_OPEN
            | CMD_VI_CLOSE
            | CMD_VI_SET_CHANNEL_ATTR
            | CMD_VI_SET_FLIP_MIRROR
            | CMD_VI_CAPTURE_ON
            | CMD_VI_CAPTURE_OFF
            | CMD_VPSS_INIT
            | CMD_VPSS_DESTROY
            | CMD_OSD_INIT
            | CMD_OSD_SET_RECT
            | CMD_OSD_DRAW_STR
            | CMD_OSD_SET_ENABLE
            | CMD_OSD_SET_STYLE
            | CMD_VENC_SET_CFG_PATH
            | CMD_VENC_OPEN
            | CMD_VENC_CLOSE
            | CMD_VENC_REQUEST_STREAM
            | CMD_VENC_CANCEL_STREAM
            | CMD_AI_OPEN
            | CMD_AI_CLOSE
            | CMD_AENC_OPEN
            | CMD_AENC_CLOSE
            | CMD_AENC_SET_ATTR
            | CMD_AUDIO_START_PUSH
            | CMD_AUDIO_STOP_PUSH
            | CMD_AUDIO_PLAY
            | CMD_SHUTDOWN
    )
}

/// Classify a command as defined in the C `enum cmd_id` wire protocol.
///
/// Unknown command ids get `STATUS_ERROR` without reaching the handler. The
/// reserved VENC pull commands (16/17) are defined commands and reach the
/// handler (the C dispatcher answers them with `STATUS_ERROR`); unused gaps
/// such as 109 and 119 are not known.
pub fn is_known_command(command: i32) -> bool {
    matches!(
        command,
        CMD_VI_MATCH_SENSOR..=CMD_VPSS_DESTROY
            | CMD_VENC_SET_CFG_PATH..=CMD_VI_SET_FLIP_MIRROR
            | CMD_OSD_INIT..=CMD_OSD_SET_STYLE
            | CMD_AI_OPEN..=CMD_AUDIO_PLAY
            | CMD_ISP_SET_BRIGHTNESS..=CMD_ISP_GET_AE_ATTR
            | CMD_ISP_GET_AWB_STAT..=CMD_ISP_GET_BLC
            | CMD_ISP_AE_GET_RUN_INFO
            | CMD_GET_ERROR_NO..=CMD_GET_ERROR_STR
            | CMD_SHUTDOWN
            | CMD_HELLO
    )
}
