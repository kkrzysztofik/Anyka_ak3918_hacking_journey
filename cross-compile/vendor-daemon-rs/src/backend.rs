//! Backend state: the object table, the hardware prerequisites, and the
//! daemon-maintained last error, plus the [`CommandHandler`] dispatch for
//! the commands the core server delegates here.
//!
//! The backend is hardware-free at construction: every SDK surface is an
//! `Option` filled by the first matching command (`CMD_VI_MATCH_SENSOR` for
//! the sensor config, `CMD_VI_OPEN` for the ION pool). Commands that are
//! known but not implemented until later phases answer `STATUS_ERROR`
//! without touching hardware.

#[cfg(test)]
mod tests;

use std::sync::PoisonError;

use anyka_sdk::isp::SensorCfg;
use anyka_sdk::osd::Osd;
use anyka_sdk::sys::ion::IonPool;
use anyka_sdk::venc::{EncoderSpec, VencService};
use anyka_sdk::vi::Vi;

use crate::handlers::{decode, isp, osd, venc, vi};
use crate::object::ObjectTable;
use crate::protocol::{
    CMD_GET_ERROR_NO, CMD_GET_ERROR_STR, CMD_ISP_AE_GET_RUN_INFO, CMD_ISP_GET_AE_ATTR,
    CMD_ISP_GET_AE_LUMA, CMD_ISP_GET_AWB_STAT, CMD_ISP_GET_BLC, CMD_ISP_GET_LUM_FACTOR,
    CMD_ISP_GET_MWB_ATTR, CMD_ISP_SET_BLC, CMD_ISP_SET_BRIGHTNESS, CMD_ISP_SET_CONTRAST,
    CMD_ISP_SET_HUE, CMD_ISP_SET_IR_FILTER, CMD_ISP_SET_MWB_ATTR, CMD_ISP_SET_POWER_HZ,
    CMD_ISP_SET_SATURATION, CMD_ISP_SET_SHARPNESS, CMD_ISP_SET_STYLE_ID, CMD_ISP_SET_WB_TYPE,
    CMD_ISP_SET_WDR, CMD_OSD_DRAW_STR, CMD_OSD_INIT, CMD_OSD_SET_ENABLE, CMD_OSD_SET_RECT,
    CMD_OSD_SET_STYLE, CMD_VENC_CANCEL_STREAM, CMD_VENC_CLOSE, CMD_VENC_OPEN,
    CMD_VENC_REQUEST_STREAM, CMD_VENC_SET_CFG_PATH, CMD_VENC_SET_IFRAME, CMD_VENC_SET_RC,
    CMD_VENC_START_PUSH, CMD_VENC_STOP_PUSH, CMD_VI_CAPTURE_OFF, CMD_VI_CAPTURE_ON, CMD_VI_CLOSE,
    CMD_VI_GET_SENSOR_RESOLUTION, CMD_VI_MATCH_SENSOR, CMD_VI_OPEN, CMD_VI_SET_CHANNEL_ATTR,
    CMD_VI_SET_FLIP_MIRROR, STATUS_ERROR, STATUS_OK,
};
use crate::push::PushManager;
use crate::server::{CommandContext, CommandHandler, CommandOutcome, ServerExit};
use crate::sys;

/// Encoder configuration registered by `CMD_VENC_OPEN`, plus the live
/// stream it owns.
#[derive(Debug, Clone, Copy)]
pub struct VencSpec {
    /// Validated encoder specification; the hardware opens lazily on the
    /// first `CMD_VENC_REQUEST_STREAM`.
    pub spec: EncoderSpec,
    /// The live STREAM token of this encoder, when a stream is active.
    pub active_stream: Option<u64>,
}

/// One live hardware object tracked by token.
pub enum BackendObject {
    /// A sensor video device opened by `CMD_VI_OPEN`.
    Vi(Vi),
    /// An encoder configuration registered by `CMD_VENC_OPEN`.
    Venc(VencSpec),
    /// An encoder stream handle started by `CMD_VENC_REQUEST_STREAM`.
    Stream(std::sync::Arc<anyka_sdk::venc::VencStream>),
}

/// The daemon-maintained last error, served by `CMD_GET_ERROR_NO`/`_STR`.
#[derive(Debug, Clone)]
pub struct LastError {
    /// Error number. The C daemon leaks the vendor SDK's negative return
    /// codes; this daemon maps every SDK failure to `STATUS_ERROR` (-1) and
    /// keeps the vendor detail in [`LastError::message`].
    pub number: i32,
    /// Human-readable `"command <id>: <SDK error>"` message, served
    /// NUL-terminated.
    pub message: String,
}

/// The command handler: hardware state plus dispatch.
pub struct Backend {
    pub(crate) objects: ObjectTable<BackendObject>,
    pub(crate) sensor_cfg: Option<SensorCfg>,
    pub(crate) ion_pool: Option<IonPool>,
    pub(crate) live_vi: Option<u64>,
    /// The optional OSD session, opened by `CMD_OSD_INIT` and dropped by
    /// `CMD_VI_CLOSE` before the VI handle closes.
    pub(crate) osd: Option<Osd>,
    /// The live encoder service, started by the first
    /// `CMD_VENC_REQUEST_STREAM` and dropped when its last encoder is
    /// removed.
    pub(crate) venc_service: Option<VencService>,
    /// Registered STREAM tokens mapped to their owning VENC token, in
    /// registration order; the reverse lookup `CMD_VENC_CANCEL_STREAM`
    /// needs to clear the owner's active-stream link.
    pub(crate) stream_owners: Vec<(u64, u64)>,
    /// The video push workers and their join policy (Task 7).
    pub(crate) push: PushManager,
    pub(crate) last_error: Option<LastError>,
}

impl Backend {
    /// Create the backend from the server context; hardware-free. The
    /// object table starts at the ring's epoch so tokens from a previous
    /// daemon generation are stale.
    pub fn new(ctx: CommandContext) -> Self {
        let epoch = ctx
            .ring
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .header()
            .epoch;
        Self {
            objects: ObjectTable::new(epoch),
            sensor_cfg: None,
            ion_pool: None,
            live_vi: None,
            osd: None,
            venc_service: None,
            stream_owners: Vec::new(),
            push: PushManager::new(ctx.ring.clone(), ctx.frames.clone()),
            last_error: None,
        }
    }

    /// Record a hardware failure in the last-error cell. Only SDK call
    /// failures are recorded; precondition failures (missing sensor config,
    /// full object table, stale tokens) answer `STATUS_ERROR` or
    /// `VD_STATUS_STALE_EPOCH` without recording, matching the C daemon's
    /// split between protocol rejections and hardware errors.
    pub(crate) fn record_error(&mut self, command: i32, err: &dyn std::fmt::Display) {
        self.last_error = Some(LastError {
            number: -1,
            message: format!("command {command}: {err}"),
        });
    }
}

impl CommandHandler for Backend {
    fn handle(&mut self, _ctx: &CommandContext, command: i32, payload: &[u8]) -> CommandOutcome {
        match command {
            CMD_VI_MATCH_SENSOR => vi::match_sensor(self, payload),
            CMD_VI_OPEN => vi::open(self, payload),
            CMD_VI_CLOSE => vi::close(self, payload),
            CMD_VI_GET_SENSOR_RESOLUTION => vi::sensor_resolution(self, payload),
            CMD_VI_SET_CHANNEL_ATTR => vi::set_channel_attr(self, payload),
            CMD_VI_CAPTURE_ON => vi::capture(self, payload, command, true),
            CMD_VI_CAPTURE_OFF => vi::capture(self, payload, command, false),
            CMD_VI_SET_FLIP_MIRROR => vi::set_flip_mirror(self, payload),
            CMD_OSD_INIT => osd::init(self, payload),
            CMD_OSD_SET_RECT => osd::set_rect(self, payload),
            CMD_OSD_DRAW_STR => osd::draw_str(self, payload),
            CMD_OSD_SET_ENABLE => osd::set_enable(self, payload),
            CMD_OSD_SET_STYLE => osd::set_style(self, payload),
            CMD_ISP_SET_BRIGHTNESS
            | CMD_ISP_SET_CONTRAST
            | CMD_ISP_SET_SATURATION
            | CMD_ISP_SET_SHARPNESS
            | CMD_ISP_SET_IR_FILTER
            | CMD_ISP_SET_WDR
            | CMD_ISP_GET_AE_LUMA
            | CMD_ISP_GET_LUM_FACTOR
            | CMD_ISP_GET_AE_ATTR
            | CMD_ISP_GET_AWB_STAT
            | CMD_ISP_SET_BLC
            | CMD_ISP_SET_WB_TYPE
            | CMD_ISP_SET_MWB_ATTR
            | CMD_ISP_GET_MWB_ATTR
            | CMD_ISP_SET_HUE
            | CMD_ISP_SET_POWER_HZ
            | CMD_ISP_SET_STYLE_ID
            | CMD_ISP_GET_BLC
            | CMD_ISP_AE_GET_RUN_INFO => isp::handle(self, command, payload),
            CMD_VENC_SET_CFG_PATH => venc::set_cfg_path(self, payload),
            CMD_VENC_OPEN => venc::open(self, payload),
            CMD_VENC_CLOSE => venc::close(self, payload),
            CMD_VENC_SET_RC => venc::set_rc(self, payload),
            CMD_VENC_SET_IFRAME => venc::set_iframe(self, payload),
            CMD_VENC_REQUEST_STREAM => venc::request_stream(self, payload),
            CMD_VENC_CANCEL_STREAM => venc::cancel_stream(self, payload),
            CMD_VENC_START_PUSH => venc::start_push(self, payload),
            CMD_VENC_STOP_PUSH => venc::stop_push(self, payload),
            CMD_GET_ERROR_NO => CommandOutcome::Reply {
                status: STATUS_OK,
                payload: decode::error_no_payload(
                    self.last_error.as_ref().map_or(0, |error| error.number),
                ),
            },
            CMD_GET_ERROR_STR => CommandOutcome::Reply {
                status: STATUS_OK,
                payload: decode::error_str_payload(
                    self.last_error.as_ref().map_or("", |error| &error.message),
                ),
            },
            // Known but not implemented until later phases: answer without
            // touching hardware.
            _ => CommandOutcome::Reply {
                status: STATUS_ERROR,
                payload: Vec::new(),
            },
        }
    }

    fn on_exit(&mut self, _ctx: &CommandContext, exit: ServerExit) {
        match exit {
            // Crash-only policy (C `main.c`): exit immediately so the
            // supervisor restarts the pair; the ring keeps its mapping and
            // the sockets keep their paths for the next generation.
            ServerExit::Crash => sys::exit_now(1),
            // CleanShutdown: stop the push workers before the core tears
            // the ring down, then detach the encoder service without joining
            // (the process is exiting; a hung worker must not block it).
            // A wedged worker keeps writing through the ring mapping, so
            // exit hard instead of letting ring Drop unmap under it.
            ServerExit::CleanShutdown => {
                if let Err(err) = self.push.stop_all() {
                    crate::logging::init().error(&format!("push worker stop failed: {err}"));
                }
                if self.push.any_join_pending() {
                    sys::exit_now(1);
                }
                if let Some(service) = self.venc_service.take() {
                    service.detach();
                }
            }
        }
    }
}
