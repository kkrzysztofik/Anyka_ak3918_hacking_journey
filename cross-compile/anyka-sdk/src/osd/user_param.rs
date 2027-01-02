// SPDX-License-Identifier: GPL-3.0-or-later
//! Serializers for the ISP OSD user-parameter payloads.
//!
//! The layouts mirror what `osd_vpss_wrap.c` leaves in `AK_ISP_USER_PARAM`
//! after its rewrite: every multi-byte field is little-endian and the
//! unused tail of the 128 data bytes stays zero.

use crate::osd::OsdChannel;
use crate::sys::isp::{
    AK_ISP_USER_CID_SET_MAIN_CHANNEL_OSD_CONTEXT_ATTR,
    AK_ISP_USER_CID_SET_MAIN_CHANNEL_OSD_MEM_ATTR, AK_ISP_USER_CID_SET_OSD_COLOR_TABLE_ATTR,
    AK_ISP_USER_CID_SET_SUB_CHANNEL_OSD_CONTEXT_ATTR, AK_ISP_USER_CID_SET_SUB_CHANNEL_OSD_MEM_ATTR,
    IspUserParam,
};

#[cfg(test)]
mod tests;

/// The vendor default 16-entry OSD colour table (Y8U8V8 entries).
pub(crate) const DEFAULT_COLOR_TABLE: [u32; 16] = [
    0x00_0000, 0xff_7f7f, 0x00_7f7f, 0x4c_54ff, 0x95_2b15, 0x1d_ff6b, 0x59_9540, 0x0e_c075,
    0x34_aab5, 0x78_6085, 0x2c_8aa0, 0x68_d535, 0x34_aa5a, 0x43_e9ab, 0x4b_55a5, 0x00_8080,
];

fn mem_cid(channel: OsdChannel) -> u32 {
    match channel {
        OsdChannel::Main => AK_ISP_USER_CID_SET_MAIN_CHANNEL_OSD_MEM_ATTR,
        OsdChannel::Sub => AK_ISP_USER_CID_SET_SUB_CHANNEL_OSD_MEM_ATTR,
    }
}

fn context_cid(channel: OsdChannel) -> u32 {
    match channel {
        OsdChannel::Main => AK_ISP_USER_CID_SET_MAIN_CHANNEL_OSD_CONTEXT_ATTR,
        OsdChannel::Sub => AK_ISP_USER_CID_SET_SUB_CHANNEL_OSD_CONTEXT_ATTR,
    }
}

/// Encodes the 16-entry colour table payload.
pub(crate) fn color_table(table: &[u32; 16]) -> IspUserParam {
    let mut data = [0u8; 128];
    for (index, word) in table.iter().enumerate() {
        data[index * 4..index * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    IspUserParam {
        id: AK_ISP_USER_CID_SET_OSD_COLOR_TABLE_ATTR,
        data,
    }
}

/// Encodes the channel memory attribute: `[u32 dma_paddr][u32 size]`.
pub(crate) fn osd_mem(channel: OsdChannel, phys: u32, size: u32) -> IspUserParam {
    let mut data = [0u8; 128];
    data[0..4].copy_from_slice(&phys.to_le_bytes());
    data[4..8].copy_from_slice(&size.to_le_bytes());
    IspUserParam {
        id: mem_cid(channel),
        data,
    }
}

/// Encodes the channel context attribute:
/// `[u32 bitmap_paddr][u32 width][u32 height][u16 x][u16 y][u16 alpha][u16 enable]`.
// The vendor ABI fixes one scalar per payload field; grouping them would
// only move the unpacking into the caller.
#[allow(clippy::too_many_arguments)]
pub(crate) fn osd_context(
    channel: OsdChannel,
    addr: u32,
    width: u32,
    height: u32,
    x: u16,
    y: u16,
    alpha: u16,
    enable: u16,
) -> IspUserParam {
    let mut data = [0u8; 128];
    data[0..4].copy_from_slice(&addr.to_le_bytes());
    data[4..8].copy_from_slice(&width.to_le_bytes());
    data[8..12].copy_from_slice(&height.to_le_bytes());
    data[12..14].copy_from_slice(&x.to_le_bytes());
    data[14..16].copy_from_slice(&y.to_le_bytes());
    data[16..18].copy_from_slice(&alpha.to_le_bytes());
    data[18..20].copy_from_slice(&enable.to_le_bytes());
    IspUserParam {
        id: context_cid(channel),
        data,
    }
}

/// Encodes the zeroed context attribute that disables a channel.
pub(crate) fn osd_disabled(channel: OsdChannel) -> IspUserParam {
    IspUserParam {
        id: context_cid(channel),
        data: [0; 128],
    }
}
