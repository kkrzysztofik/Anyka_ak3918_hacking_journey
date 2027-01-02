//! VI (sensor video) command handlers.
//!
//! Each handler follows the C daemon's order of operations: payload length
//! checks first, then object-table resolution (`VD_STATUS_STALE_EPOCH` on a
//! stale token), then the SDK call. The table borrow ends before the error
//! cell is touched, so a failure can be recorded without a borrow conflict.
//!
//! The SDK's `Vi` is `Arc`-shared: dropping the table entry closes the last
//! clone, and a second clone of a live `Vi` does not close the device the
//! first clone still holds (pinned by the anyka-sdk tests, not here — a
//! `Vi` cannot be constructed on the host).

#[cfg(test)]
mod tests;

use anyka_sdk::vi::{ChannelAttr, Rect, Resolution, Vi};

use crate::backend::{Backend, BackendObject};
use crate::handlers::decode;
use crate::object::ObjectKind;
use crate::protocol::{
    CMD_VI_CLOSE, CMD_VI_GET_SENSOR_RESOLUTION, CMD_VI_MATCH_SENSOR, CMD_VI_OPEN,
    CMD_VI_SET_CHANNEL_ATTR, CMD_VI_SET_FLIP_MIRROR, STATUS_ERROR, STATUS_OK,
    VD_STATUS_STALE_EPOCH,
};
use crate::server::CommandOutcome;

/// A `STATUS_ERROR` reply with no payload.
fn error_reply() -> CommandOutcome {
    CommandOutcome::Reply {
        status: STATUS_ERROR,
        payload: Vec::new(),
    }
}

/// A `VD_STATUS_STALE_EPOCH` reply with no payload.
fn stale_reply() -> CommandOutcome {
    CommandOutcome::Reply {
        status: VD_STATUS_STALE_EPOCH,
        payload: Vec::new(),
    }
}

/// Convert the 12 decoded channel-attr `i32`s into a [`ChannelAttr`].
///
/// Layout (C `video_channel_attr`, packed LE): crop left/top/width/height,
/// then main width/height/max width/max height, then the same six for sub.
/// The crop origin stays signed (C passes it through as `int`); every
/// dimension must be non-negative; the max fields are ignored because the
/// SDK reports no channel maximums.
pub(crate) fn channel_attr_from(values: [i32; 12]) -> Option<ChannelAttr> {
    Some(ChannelAttr {
        crop: Rect {
            left: values[0],
            top: values[1],
            width: u32::try_from(values[2]).ok()?,
            height: u32::try_from(values[3]).ok()?,
        },
        main: Resolution {
            width: u32::try_from(values[4]).ok()?,
            height: u32::try_from(values[5]).ok()?,
        },
        sub: Resolution {
            width: u32::try_from(values[8]).ok()?,
            height: u32::try_from(values[9]).ok()?,
        },
    })
}

/// `CMD_VI_MATCH_SENSOR`: load the sensor config from the payload path.
///
/// C calls `ak_vi_match_sensor(path)` and answers its return code; here a
/// failed load answers `STATUS_ERROR` and records the last error.
pub(crate) fn match_sensor(backend: &mut Backend, payload: &[u8]) -> CommandOutcome {
    use std::os::unix::ffi::OsStrExt;

    let bytes = decode::sensor_path(payload);
    let path = std::path::Path::new(std::ffi::OsStr::from_bytes(&bytes));
    match anyka_sdk::isp::SensorCfg::load(path) {
        Ok(cfg) => {
            backend.sensor_cfg = Some(cfg);
            CommandOutcome::Reply {
                status: STATUS_OK,
                payload: Vec::new(),
            }
        }
        Err(err) => {
            backend.record_error(CMD_VI_MATCH_SENSOR, &err);
            error_reply()
        }
    }
}

/// `CMD_VI_OPEN`: open the sensor video device and register it.
///
/// The wire payload is one `i32` device type; only `VIDEO_DEV0` (0) exists,
/// and the Rust SDK opens the device itself instead of taking the C vendor
/// enum. A missing sensor config or a full object table is a precondition
/// failure: `STATUS_ERROR` without recording (the C daemon only records
/// hardware failures).
pub(crate) fn open(backend: &mut Backend, payload: &[u8]) -> CommandOutcome {
    let Some(dev_type) = decode::i32_at(payload, 0) else {
        return error_reply();
    };
    if dev_type != 0 {
        return error_reply();
    }
    let Some(sensor_cfg) = backend.sensor_cfg.clone() else {
        return error_reply();
    };
    let pool = match backend.ion_pool.clone() {
        Some(pool) => pool,
        None => match anyka_sdk::sys::ion::IonPool::new() {
            Ok(pool) => {
                backend.ion_pool = Some(pool.clone());
                pool
            }
            Err(err) => {
                backend.record_error(CMD_VI_OPEN, &err);
                return error_reply();
            }
        },
    };
    match Vi::open(&sensor_cfg, pool) {
        Ok(vi) => match backend
            .objects
            .register(ObjectKind::Vi, BackendObject::Vi(vi))
        {
            Ok(token) => {
                backend.live_vi = Some(token);
                CommandOutcome::Reply {
                    status: STATUS_OK,
                    payload: decode::token_payload(token),
                }
            }
            Err(err) => {
                backend.record_error(CMD_VI_OPEN, &err);
                error_reply()
            }
        },
        Err(err) => {
            backend.record_error(CMD_VI_OPEN, &err);
            error_reply()
        }
    }
}

/// `CMD_VI_CLOSE`: unregister the object, dropping its `Vi` clone.
///
/// C destroys the OSD buffers before closing the VI (`osd_shutdown` after a
/// successful resolve), so the OSD session is dropped while the VI is still
/// alive; a stale token answers before touching a live OSD, as C does.
pub(crate) fn close(backend: &mut Backend, payload: &[u8]) -> CommandOutcome {
    let Some(token) = decode::u64_at(payload, 0) else {
        return error_reply();
    };
    if backend.objects.resolve(token, ObjectKind::Vi).is_err() {
        return stale_reply();
    }
    // VI_CLOSE first stops the dependent push/OSD/VENC state: the push
    // workers write through the ring and the encoder service owns capture
    // threads bound to this VI handle, so both must be down before the last
    // VI clone closes the device. A failed stop may leave a worker alive
    // (join-pending or timed out), so the close aborts and the token stays
    // tracked — C keeps the object on a failed ak_vi_close for the same
    // reason.
    if let Err(err) = backend.push.stop_all() {
        backend.record_error(CMD_VI_CLOSE, &err);
        return error_reply();
    }
    // stop() joins both encoder threads before returning, so a failure here
    // only reports a worker problem; the hardware is already quiescent.
    if let Some(mut service) = backend.venc_service.take()
        && let Err(err) = service.stop()
    {
        backend.record_error(CMD_VI_CLOSE, &err);
    }
    backend.clear_venc_tokens();
    backend.osd = None;
    match backend.objects.unregister(token, ObjectKind::Vi) {
        Some(_) => {
            if backend.live_vi == Some(token) {
                backend.live_vi = None;
            }
            CommandOutcome::Reply {
                status: STATUS_OK,
                payload: Vec::new(),
            }
        }
        None => stale_reply(),
    }
}

/// `CMD_VI_GET_SENSOR_RESOLUTION`: report the sensor resolution.
///
/// The response is four `i32`s — width, height, and the two max fields,
/// zero because the SDK reports no sensor maximums (the C vendor struct has
/// them; the wire layout is unchanged).
pub(crate) fn sensor_resolution(backend: &mut Backend, payload: &[u8]) -> CommandOutcome {
    let Some(token) = decode::u64_at(payload, 0) else {
        return error_reply();
    };
    let result = {
        let Ok(vi) = backend.objects.resolve(token, ObjectKind::Vi) else {
            return stale_reply();
        };
        let BackendObject::Vi(vi) = vi else {
            // Unreachable: resolve validated the token kind.
            return error_reply();
        };
        vi.sensor_resolution()
    };
    match result {
        Ok(resolution) => CommandOutcome::Reply {
            status: STATUS_OK,
            payload: decode::resolution_payload(resolution.width, resolution.height),
        },
        Err(err) => {
            backend.record_error(CMD_VI_GET_SENSOR_RESOLUTION, &err);
            error_reply()
        }
    }
}

/// `CMD_VI_SET_CHANNEL_ATTR`: apply crop/main/sub channel attributes.
pub(crate) fn set_channel_attr(backend: &mut Backend, payload: &[u8]) -> CommandOutcome {
    let Some(token) = decode::u64_at(payload, 0) else {
        return error_reply();
    };
    let Some(values) = decode::channel_values(payload, 8) else {
        return error_reply();
    };
    let result = {
        let Ok(vi) = backend.objects.resolve(token, ObjectKind::Vi) else {
            return stale_reply();
        };
        let Some(attr) = channel_attr_from(values) else {
            return error_reply();
        };
        let BackendObject::Vi(vi) = vi else {
            // Unreachable: resolve validated the token kind.
            return error_reply();
        };
        vi.set_channel_attr(attr)
    };
    match result {
        Ok(()) => CommandOutcome::Reply {
            status: STATUS_OK,
            payload: Vec::new(),
        },
        Err(err) => {
            backend.record_error(CMD_VI_SET_CHANNEL_ATTR, &err);
            error_reply()
        }
    }
}

/// `CMD_VI_CAPTURE_ON` / `CMD_VI_CAPTURE_OFF`: start or stop capture.
pub(crate) fn capture(
    backend: &mut Backend,
    payload: &[u8],
    command: i32,
    on: bool,
) -> CommandOutcome {
    let Some(token) = decode::u64_at(payload, 0) else {
        return error_reply();
    };
    let result = {
        let Ok(vi) = backend.objects.resolve(token, ObjectKind::Vi) else {
            return stale_reply();
        };
        let BackendObject::Vi(vi) = vi else {
            // Unreachable: resolve validated the token kind.
            return error_reply();
        };
        if on {
            vi.capture_on()
        } else {
            // OSD disable ioctls must run while capture is still active; after
            // capture stops they can block in the ISP driver. Normal onvif
            // teardown sends VI_CAPTURE_OFF before VI_CLOSE, so drop OSD here.
            backend.osd = None;
            vi.capture_off()
        }
    };
    match result {
        Ok(()) => CommandOutcome::Reply {
            status: STATUS_OK,
            payload: Vec::new(),
        },
        Err(err) => {
            backend.record_error(command, &err);
            error_reply()
        }
    }
}

/// `CMD_VI_SET_FLIP_MIRROR`: apply image flip/mirror.
pub(crate) fn set_flip_mirror(backend: &mut Backend, payload: &[u8]) -> CommandOutcome {
    let Some(token) = decode::u64_at(payload, 0) else {
        return error_reply();
    };
    let Some((flip, mirror)) = decode::flip_mirror(payload) else {
        return error_reply();
    };
    let result = {
        let Ok(vi) = backend.objects.resolve(token, ObjectKind::Vi) else {
            return stale_reply();
        };
        let BackendObject::Vi(vi) = vi else {
            // Unreachable: resolve validated the token kind.
            return error_reply();
        };
        vi.set_flip_mirror(flip, mirror)
    };
    match result {
        Ok(()) => CommandOutcome::Reply {
            status: STATUS_OK,
            payload: Vec::new(),
        },
        Err(err) => {
            backend.record_error(CMD_VI_SET_FLIP_MIRROR, &err);
            error_reply()
        }
    }
}
