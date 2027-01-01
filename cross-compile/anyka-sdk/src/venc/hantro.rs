// SPDX-License-Identifier: GPL-3.0-or-later
//! Userspace Hantro 8290 hardware back end.
//!
//! The register window comes from `/dev/uio0`, DMA buffers from the ION pool,
//! and clock/reset from the Anyka system-register ioctl. Completion is polled
//! from status swreg1 instead of using the vendor kernel driver's wait ioctl.

use std::time::{Duration, Instant};

use thiserror::Error;

use crate::h264::job::{CompletedFrame, EncoderConfig, EncoderError, H264Encoder};
use crate::h264::rc::{RcConfig, RcResult};
use crate::h264::registers::{self, H8290Status, decode_result_words, status};
use crate::sys::ion::{IonBuffer, IonError, IonPool};
use crate::sys::uio::{MappedRegs, UioDevice, UioError};

const HX280_PHYS_BASE: u32 = 0x2002_0000;
const HX280_MAP_SIZE: usize = 0x1000;
const HX280_MIN_WINDOW: usize = (registers::LAST_WRITTEN_REG + 1) * 4;
const HX280_ASIC_ID: u32 = 0x8290_0760;
const STATUS_REGISTER_OFFSET: usize = 4;
const IRQ_LINE: u32 = 1;
const SYSCTRL_CLOCK_GATE: u32 = 0x0800_001c;
const SYSCTRL_SOFT_RESET: u32 = 0x0800_0020;
const VIDEO_CLOCK_BIT: u32 = 1 << 20;
const POLL_INTERVAL: Duration = Duration::from_micros(100);

#[derive(Debug, Error)]
pub enum HantroError {
    #[error("UIO error: {0}")]
    Uio(#[from] UioError),
    #[error("ION error: {0}")]
    Ion(#[from] IonError),
    #[error("encoder error: {0}")]
    Encode(#[from] EncoderError),
    #[error("unexpected encoder ASIC ID: {0:#010x}")]
    UnexpectedAsicId(u32),
    #[error("timed out waiting for the encoder after {0:?}")]
    Timeout(Duration),
    #[error("encoder stopped with status {0:?}")]
    Status(H8290Status),
    #[error("buffer too small: need {need} bytes, got {got}")]
    BufferTooSmall { need: usize, got: usize },
}

/// Physical address and length of one encoder input slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HantroInput {
    phys: u32,
    len: usize,
}

impl HantroInput {
    #[allow(dead_code)] // connected by the VENC service in Task 2.
    pub(crate) fn new(phys: u32, len: usize) -> Option<Self> {
        (phys != 0 && len != 0).then_some(Self { phys, len })
    }

    pub(crate) fn phys(self) -> u32 {
        self.phys
    }

    pub(crate) fn len(self) -> usize {
        self.len
    }
}
/// One Hantro 8290 core, shared by all encoder sessions in the process.
pub struct HantroDevice {
    uio: UioDevice,
    regs: MappedRegs,
    powered: bool,
}

impl HantroDevice {
    pub fn open() -> Result<Self, HantroError> {
        let uio = UioDevice::open()?;
        let regs = uio.map_by_phys(HX280_PHYS_BASE, HX280_MAP_SIZE)?;
        if regs.len() < HX280_MIN_WINDOW {
            return Err(UioError::WindowTooSmall {
                actual: regs.len(),
                minimum: HX280_MIN_WINDOW,
            }
            .into());
        }
        let mut device = Self {
            uio,
            regs,
            powered: false,
        };
        device.power_on()?;
        let id = device.regs.read_u32(0);
        if id != HX280_ASIC_ID {
            return Err(HantroError::UnexpectedAsicId(id));
        }
        Ok(device)
    }

    /// Program one frame, wake the core, wait for completion, and feed the
    /// result back into the session's rate controller.
    pub fn encode(
        &mut self,
        session: &mut HantroSession,
        input: &IonBuffer,
        output: &mut IonBuffer,
        timeout: Duration,
    ) -> Result<CompletedFrame, HantroError> {
        self.encode_input(
            session,
            HantroInput {
                phys: input.phys(),
                len: input.len(),
            },
            output,
            timeout,
        )
    }

    pub(crate) fn encode_input(
        &mut self,
        session: &mut HantroSession,
        input: HantroInput,
        output: &mut IonBuffer,
        timeout: Duration,
    ) -> Result<CompletedFrame, HantroError> {
        if !self.powered {
            self.power_on()?;
        }
        if input.len() < session.input_bytes {
            return Err(HantroError::BufferTooSmall {
                need: session.input_bytes,
                got: input.len(),
            });
        }
        let job = session.encoder.program_frame(
            input.phys(),
            output.phys(),
            output.len(),
            session.scratch.phys(),
        )?;
        let header_len = job.header_len();
        if header_len > output.len() {
            return Err(HantroError::BufferTooSmall {
                need: header_len,
                got: output.len(),
            });
        }
        if header_len != 0 {
            output.bytes_mut()[..header_len].copy_from_slice(job.header());
        }
        job.registers
            .write_frame(|offset, value| self.regs.write_u32(offset as usize, value));
        let result = match self.wait_frame(timeout) {
            Ok(result) => result,
            Err(HantroError::Status(H8290Status::BufferFull)) => {
                session.encoder.overflow_frame()?;
                return Err(HantroError::Status(H8290Status::BufferFull));
            }
            Err(error) => {
                session.encoder.abort_frame()?;
                // The core may be wedged or still own the bus. Reset it before
                // the caller gets its buffers back. If that fails, `powered`
                // stays false and the next frame tries again.
                self.power_off();
                let _ = self.power_on();
                return Err(error);
            }
        };
        Ok(session.encoder.finish_frame(&result)?)
    }

    fn power_on(&mut self) -> Result<(), UioError> {
        if self.powered {
            return Ok(());
        }
        self.uio
            .sysreg_write(SYSCTRL_CLOCK_GATE, VIDEO_CLOCK_BIT, VIDEO_CLOCK_BIT)?;
        self.uio
            .sysreg_write(SYSCTRL_SOFT_RESET, VIDEO_CLOCK_BIT, VIDEO_CLOCK_BIT)?;
        self.uio
            .sysreg_write(SYSCTRL_CLOCK_GATE, 0, VIDEO_CLOCK_BIT)?;
        self.uio
            .sysreg_write(SYSCTRL_SOFT_RESET, 0, VIDEO_CLOCK_BIT)?;
        self.powered = true;
        Ok(())
    }

    fn power_off(&mut self) {
        if self.powered {
            let _ = self
                .uio
                .sysreg_write(SYSCTRL_CLOCK_GATE, VIDEO_CLOCK_BIT, VIDEO_CLOCK_BIT);
            self.powered = false;
        }
    }

    fn stop_core(&self) {
        let offset = registers::ENABLE_REG * 4;
        let enable = self.regs.read_u32(offset);
        self.regs.write_u32(offset, enable & !1);
    }

    fn wait_frame(&self, timeout: Duration) -> Result<RcResult, HantroError> {
        let start = Instant::now();
        loop {
            let status_word = self.regs.read_u32(STATUS_REGISTER_OFFSET);
            if status_word & IRQ_LINE != 0 {
                self.regs
                    .write_u32(STATUS_REGISTER_OFFSET, status_word & !IRQ_LINE);
                let state = status(status_word);
                match state {
                    H8290Status::FrameReady => {
                        let stream_limit = self.regs.read_u32(
                            registers::H8290_STREAM_BUFFER_LIMIT_64BIT_ADDRESSES_OUTPUT_STREAM_SIZE_B
                                .reg()
                                * 4,
                        );
                        let qp_sum = self
                            .regs
                            .read_u32(registers::H8290_QP_SUM_DIV2_OUTPUT.reg() * 4);
                        let rlc = self
                            .regs
                            .read_u32(registers::H8290_RLC_CODEWORD_COUNT_DIV4_OUTPUT.reg() * 4);
                        let mb_count = self
                            .regs
                            .read_u32(registers::H8290_MB_COUNT_OUTPUT.reg() * 4);
                        return Ok(decode_result_words(stream_limit, qp_sum, rlc, mb_count));
                    }
                    H8290Status::Running => {}
                    H8290Status::BusError | H8290Status::BufferFull => {
                        self.stop_core();
                        return Err(HantroError::Status(state));
                    }
                    H8290Status::SwReset => {
                        return Err(HantroError::Status(state));
                    }
                }
            }
            if start.elapsed() >= timeout {
                self.stop_core();
                return Err(HantroError::Timeout(timeout));
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    }
}

impl Drop for HantroDevice {
    fn drop(&mut self) {
        if self.powered {
            self.stop_core();
            self.power_off();
        }
    }
}

/// One H.264 session's state plus its persistent DMA scratch allocation.
pub struct HantroSession {
    encoder: H264Encoder,
    scratch: IonBuffer,
    input_bytes: usize,
}

impl HantroSession {
    pub fn new(
        video: EncoderConfig,
        rc_cfg: RcConfig,
        pool: &IonPool,
    ) -> Result<Self, HantroError> {
        let encoder = H264Encoder::new(video, rc_cfg)?;
        let scratch = pool.alloc(encoder.scratch_bytes())?;
        let row = if video.input_row_length != 0 {
            video.input_row_length
        } else {
            video.width
        };
        let input_bytes = registers::input_bytes(row, video.height);
        if input_bytes == 0 {
            return Err(EncoderError::InvalidConfig.into());
        }
        Ok(Self {
            encoder,
            scratch,
            input_bytes,
        })
    }

    pub fn encoder(&self) -> &H264Encoder {
        &self.encoder
    }

    // No `encoder_mut`: replacing the encoder with one for another resolution
    // would leave `scratch` and `input_bytes` too small for its DMA.

    /// Code the next frame as an IDR.
    pub fn request_intra(&mut self) {
        self.encoder.request_intra();
    }

    /// Change rate control from the next frame on; the geometry is fixed.
    pub fn reconfigure(&mut self, rc_cfg: RcConfig) -> Result<(), HantroError> {
        Ok(self.encoder.reconfigure(rc_cfg)?)
    }

    /// Input image bytes required by this session (main or sub channel).
    pub fn input_bytes(&self) -> usize {
        self.input_bytes
    }

    pub fn scratch(&self) -> &IonBuffer {
        &self.scratch
    }
}

#[cfg(test)]
mod tests;
