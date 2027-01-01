// SPDX-License-Identifier: GPL-3.0-or-later
//! Fixed-point H.264 rate control for the Hantro 8290 encoder.
//!
//! Ported from OpenIPC/linux `drivers/media/platform/anyka/ak-venc-rc.c`,
//! copyright (C) 2026 Alex Zhang, GPL-2.0-or-later. Integer-only: no
//! allocations, register accesses, or hardware dependency.

use thiserror::Error;

const RC_Q8: i32 = 256;
const RC_QP_MAX: u32 = 51;
const RC_BPP_ANCHOR_Q16: u32 = 5832;
const RC_MAD_MIN: u32 = 4;
const RC_MAD_MAX: u32 = 40;
const RC_STEP_Q8: i32 = 3 * RC_Q8;
const RC_CPLX_DIV: i32 = 4;
const RC_CPLX_DIV_I: i32 = 2;
const RC_SKIP_MB_DIV: u32 = 2;
const RC_EVID_STEP_Q8: i32 = 4 * RC_Q8;
const RC_EVID_UP_Q8: i32 = 3 * RC_Q8;
const RC_EVID_DOWN_Q8: i32 = 6 * RC_Q8;
const RC_EVID_CAP_Q8: i32 = 12 * RC_Q8;
const RC_DOWN_MAX: i32 = 1;
const RC_HOLD_FRAMES: u32 = 2;
const RC_CREDIT_FRAMES: u32 = 2;
/// QP added after each output-buffer overflow; not part of the reference.
const RC_OVERFLOW_STEP_Q8: i32 = 4 * RC_Q8;
/// How fast that penalty decays per completed frame, indexed like `have`.
const RC_OVERFLOW_DECAY_Q8: [i32; 2] = [RC_Q8 / 4, RC_Q8];

pub const CHECKPOINTS: usize = 10;
pub const ERRORS: usize = 6;
pub const DELTAS: usize = 7;

/// Per-macroblock QP stage. The two active stages are alternatives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MbRcMode {
    Off,
    #[default]
    Mad,
    Checkpoint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum RcError {
    #[error("invalid rate-control configuration")]
    InvalidConfig,
}

/// Frame-level rate-control configuration. `bucket_size == 0` means one
/// second of bitrate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RcConfig {
    pub width: u32,
    pub height: u32,
    pub bitrate: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub gop_len: u32,
    pub bucket_size: u32,
    pub frame_rc: bool,
    pub cbr: bool,
    pub i_weight: u32,
    pub intra_qp_delta: i32,
    pub fixed_i_qp: u32,
    pub fixed_p_qp: u32,
    pub qp_min: u32,
    pub qp_max: u32,
    pub mb_rc: MbRcMode,
    pub mad_qp_delta: i32,
    pub mad_threshold: u32,
    pub mad_adapt: bool,
}

impl Default for RcConfig {
    fn default() -> Self {
        Self {
            width: 0,
            height: 0,
            bitrate: 2_000_000,
            fps_num: 25,
            fps_den: 1,
            gop_len: 50,
            bucket_size: 0,
            frame_rc: false,
            cbr: false,
            i_weight: 6,
            intra_qp_delta: -4,
            fixed_i_qp: 30,
            fixed_p_qp: 30,
            qp_min: 20,
            qp_max: RC_QP_MAX,
            mb_rc: MbRcMode::Mad,
            mad_qp_delta: -2,
            mad_threshold: 12,
            mad_adapt: true,
        }
    }
}

/// Per-frame values the register layer writes. Unused checkpoint fields are
/// zero when the stage is not active.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RcFrame {
    pub qp: u32,
    pub qp_min: u32,
    pub qp_max: u32,
    pub target_bits: u32,
    pub mad_qp_delta: i32,
    pub mad_threshold: u32,
    pub checkpoint_distance: u32,
    pub checkpoint_target: [u16; CHECKPOINTS],
    pub checkpoint_error: [i16; ERRORS],
    pub checkpoint_delta_qp: [i8; DELTAS],
}

impl Default for RcFrame {
    fn default() -> Self {
        Self {
            qp: 0,
            qp_min: 0,
            qp_max: 0,
            target_bits: 0,
            mad_qp_delta: 0,
            mad_threshold: 0,
            checkpoint_distance: 0,
            checkpoint_target: [0; CHECKPOINTS],
            checkpoint_error: [0; ERRORS],
            checkpoint_delta_qp: [0; DELTAS],
        }
    }
}

/// Statistics read back after a frame completes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RcResult {
    pub bits: u32,
    pub qp_sum_div2: u32,
    pub mb_count: u32,
    pub rlc_div4: u32,
    pub mad_under: u32,
}

/// Running controller state and history for one encode session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rc {
    cfg: RcConfig,
    mb_total: u32,
    mb_rows: u32,
    bits_per_pic: u32,
    bucket_size: u32,
    credit: u32,
    bucket: i32,
    gop_credit: i32,
    seed_qp_q8: i32,
    prev_bits: [u32; 2],
    prev_qp_q8: [i32; 2],
    req_qp_q8: [i32; 2],
    target_bits: [u32; 2],
    cplx_q8: [i32; 2],
    have: [bool; 2],
    qp_hold_q8: i32,
    last_qp_q8: i32,
    qp_bias_q8: i32,
    evidence_q8: i32,
    skip_bits: u32,
    hold: u32,
    intra_hold: u32,
    quiet: bool,
    bits_per_cw_q8: u32,
    mad_threshold: u32,
    overflow_q8: [i32; 2],
}

impl Rc {
    pub fn new(cfg: RcConfig) -> Result<Self, RcError> {
        let mut rc = Self {
            cfg: RcConfig::default(),
            mb_total: 0,
            mb_rows: 0,
            bits_per_pic: 0,
            bucket_size: 0,
            credit: 0,
            bucket: 0,
            gop_credit: 0,
            seed_qp_q8: 0,
            prev_bits: [0; 2],
            prev_qp_q8: [0; 2],
            req_qp_q8: [0; 2],
            target_bits: [0; 2],
            cplx_q8: [0; 2],
            have: [false; 2],
            qp_hold_q8: 0,
            last_qp_q8: 0,
            qp_bias_q8: 0,
            evidence_q8: 0,
            skip_bits: 0,
            hold: 0,
            intra_hold: 0,
            quiet: false,
            bits_per_cw_q8: 0,
            mad_threshold: 0,
            overflow_q8: [0; 2],
        };
        rc.reset(cfg)?;
        Ok(rc)
    }

    pub fn reset(&mut self, cfg: RcConfig) -> Result<(), RcError> {
        self.apply_cfg(&cfg)?;
        self.bucket = 0;
        self.gop_credit = 0;
        self.bits_per_cw_q8 = 6 * RC_Q8 as u32;
        self.mad_threshold = cfg.mad_threshold;
        self.prev_bits = [0; 2];
        self.prev_qp_q8 = [0; 2];
        self.cplx_q8 = [0; 2];
        self.target_bits = [0; 2];
        self.req_qp_q8 = [0; 2];
        self.have = [false; 2];
        self.qp_hold_q8 = self.seed_qp_q8;
        self.last_qp_q8 = 0;
        self.qp_bias_q8 = 0;
        self.evidence_q8 = 0;
        self.hold = 0;
        self.intra_hold = 0;
        self.quiet = false;
        self.overflow_q8 = [0; 2];
        Ok(())
    }

    pub fn reconfigure(&mut self, cfg: RcConfig) -> Result<(), RcError> {
        let old_mb_rc = self.cfg.mb_rc;
        let old_mad_delta = self.cfg.mad_qp_delta;
        self.apply_cfg(&cfg)?;
        if cfg.mb_rc != old_mb_rc || cfg.mad_qp_delta != old_mad_delta {
            self.qp_bias_q8 = 0;
        }
        self.bucket = clamp_i32(self.bucket, -(self.credit as i32), self.bucket_size as i32);
        self.qp_hold_q8 = clamp_i32(
            self.qp_hold_q8,
            (cfg.qp_min as i32) * RC_Q8,
            (cfg.qp_max as i32) * RC_Q8,
        );
        self.mad_threshold = self.mad_threshold.clamp(RC_MAD_MIN, RC_MAD_MAX);
        Ok(())
    }

    pub fn before(&mut self, intra: bool, frame: &mut RcFrame) {
        let idx = if intra { 1 } else { 0 };
        frame.qp_min = self.cfg.qp_min;
        frame.qp_max = self.cfg.qp_max;
        frame.mad_qp_delta = 0;
        frame.mad_threshold = self.mad_threshold;
        frame.checkpoint_distance = 0;
        frame.checkpoint_target = [0; CHECKPOINTS];
        frame.checkpoint_error = [0; ERRORS];
        frame.checkpoint_delta_qp = [0; DELTAS];

        frame.target_bits = self.target_bits(intra);
        self.target_bits[idx] = frame.target_bits;

        let mut qp_q8: i32;
        if !self.cfg.frame_rc {
            let fixed = if intra {
                self.cfg.fixed_i_qp
            } else {
                self.cfg.fixed_p_qp
            };
            qp_q8 = fixed as i32 * RC_Q8;
        } else if self.have[idx] {
            qp_q8 = 6 * (self.cplx_q8[idx] - log2_q8(frame.target_bits));
            if !intra {
                qp_q8 = self.inter_qp(qp_q8);
            } else if self.have[0] && !self.quiet {
                let floor_q8 = self.qp_hold_q8 + self.cfg.intra_qp_delta * RC_Q8;
                if qp_q8 < floor_q8 {
                    qp_q8 = floor_q8;
                }
            }
        } else if intra {
            let base = if self.have[0] {
                self.qp_hold_q8
            } else {
                self.seed_qp_q8
            };
            qp_q8 = base + self.cfg.intra_qp_delta * RC_Q8;
        } else if self.have[1] {
            qp_q8 = self.prev_qp_q8[1] - self.cfg.intra_qp_delta * RC_Q8;
        } else {
            qp_q8 = self.seed_qp_q8;
        }

        if !intra && self.cfg.frame_rc {
            self.qp_hold_q8 = clamp_i32(
                qp_q8,
                (self.cfg.qp_min as i32) * RC_Q8,
                (self.cfg.qp_max as i32) * RC_Q8,
            );
            qp_q8 = self.qp_hold_q8 - self.qp_bias_q8;
            if qp_q8 < self.last_qp_q8 - RC_STEP_Q8 {
                qp_q8 = self.last_qp_q8 - RC_STEP_Q8;
                self.hold = RC_HOLD_FRAMES;
            }
        }

        qp_q8 = clamp_i32(
            qp_q8 + self.overflow_q8[idx],
            (self.cfg.qp_min as i32) * RC_Q8,
            (self.cfg.qp_max as i32) * RC_Q8,
        );
        frame.qp = (qp_q8 >> 8) as u32;
        self.req_qp_q8[idx] = (frame.qp as i32) * RC_Q8;

        match self.cfg.mb_rc {
            MbRcMode::Mad => frame.mad_qp_delta = self.cfg.mad_qp_delta,
            MbRcMode::Checkpoint => self.checkpoints(frame.target_bits, frame),
            MbRcMode::Off => {}
        }
    }

    /// Record that a frame overran its output buffer. Nothing is learned from
    /// such a frame, so without this the retry would pick the same QP and
    /// overflow again. The penalty decays as frames of that type complete.
    pub fn overflow(&mut self, intra: bool) {
        let penalty = &mut self.overflow_q8[usize::from(intra)];
        *penalty = (*penalty + RC_OVERFLOW_STEP_Q8).min(RC_QP_MAX as i32 * RC_Q8);
    }

    pub fn after(&mut self, intra: bool, result: &RcResult) {
        let idx = if intra { 1 } else { 0 };
        if result.mb_count == 0 {
            return;
        }
        self.overflow_q8[idx] = (self.overflow_q8[idx] - RC_OVERFLOW_DECAY_Q8[idx]).max(0);
        self.prev_bits[idx] = result.bits;
        self.prev_qp_q8[idx] = ((u64::from(result.qp_sum_div2) * 2 * RC_Q8 as u64)
            / u64::from(result.mb_count)) as i32;
        if !intra {
            self.qp_bias_q8 += (self.prev_qp_q8[idx] - self.req_qp_q8[idx] - self.qp_bias_q8) / 4;
        }
        self.last_qp_q8 = self.prev_qp_q8[idx];

        self.learn_complexity(intra, result);
        if intra {
            self.intra_hold = 1;
        }

        self.update_bucket(intra, result.bits);
        if !intra {
            self.adapt_mb_stage(result);
        }
    }

    /// Fold a completed frame into the complexity estimate, unless it was
    /// skipped or follows a QP step or an intra frame.
    fn learn_complexity(&mut self, intra: bool, result: &RcResult) {
        let idx = usize::from(intra);
        let mut learn = result.bits > if intra { 0 } else { self.skip_bits };
        if !intra {
            self.quiet = !learn;
            if self.hold > 0 {
                learn = false;
                self.hold -= 1;
            }
            if self.intra_hold > 0 {
                learn = false;
                self.intra_hold = 0;
            }
        }

        if learn {
            let cplx = log2_q8(result.bits) + self.prev_qp_q8[idx] / 6;
            let div = if intra { RC_CPLX_DIV_I } else { RC_CPLX_DIV };
            if self.have[idx] {
                self.cplx_q8[idx] += (cplx - self.cplx_q8[idx]) / div;
            } else {
                self.cplx_q8[idx] = cplx;
            }
            self.have[idx] = true;
        }
    }

    /// Charge a frame to the leaky bucket, spreading intra cost over the GOP.
    fn update_bucket(&mut self, intra: bool, bits: u32) {
        let budget = self.frame_budget(intra);
        let drift = if intra {
            let d = i64::from(self.bucket) + i64::from(bits) - i64::from(budget)
                + i64::from(self.gop_credit);
            self.gop_credit = if budget > self.bits_per_pic {
                (budget - self.bits_per_pic) as i32
            } else {
                0
            };
            d
        } else {
            let mut pay = i64::from(self.bits_per_pic) - i64::from(budget);
            if pay > 0 {
                if pay > i64::from(self.gop_credit) {
                    pay = i64::from(self.gop_credit);
                }
                self.gop_credit -= pay as i32;
            } else {
                pay = 0;
            }
            i64::from(self.bucket) + i64::from(bits) - (i64::from(self.bits_per_pic) - pay)
        };
        let drift = drift.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        self.bucket = clamp_i32(drift, -(self.credit as i32), self.bucket_size as i32);
    }

    /// Track bits per codeword and the MAD threshold from an inter frame.
    fn adapt_mb_stage(&mut self, result: &RcResult) {
        if result.rlc_div4 != 0 {
            let q8 = rc_mul_div(result.bits, RC_Q8 as u32, result.rlc_div4.saturating_mul(4));
            if q8 != 0 {
                let updated =
                    self.bits_per_cw_q8 as i32 + ((q8 as i32 - self.bits_per_cw_q8 as i32) / 4);
                self.bits_per_cw_q8 = updated as u32;
            }
        }

        if self.cfg.mb_rc == MbRcMode::Mad && self.cfg.mad_adapt {
            if u64::from(result.mad_under) * 4 < u64::from(result.mb_count) {
                if self.mad_threshold < RC_MAD_MAX {
                    self.mad_threshold += 1;
                }
            } else if u64::from(result.mad_under) * 2 > u64::from(result.mb_count)
                && self.mad_threshold > RC_MAD_MIN
            {
                self.mad_threshold -= 1;
            }
        }
    }

    fn apply_cfg(&mut self, cfg: &RcConfig) -> Result<(), RcError> {
        if cfg.width == 0
            || cfg.height == 0
            || cfg.fps_num == 0
            || cfg.fps_den == 0
            || cfg.bitrate == 0
            || cfg.gop_len == 0
            || cfg.i_weight == 0
            || cfg.qp_min > cfg.qp_max
            || cfg.qp_max > RC_QP_MAX
            || cfg.fixed_i_qp > RC_QP_MAX
            || cfg.fixed_p_qp > RC_QP_MAX
            || cfg.intra_qp_delta.unsigned_abs() > RC_QP_MAX
            || !(-8..=7).contains(&cfg.mad_qp_delta)
            || cfg.mad_threshold > 63
        {
            return Err(RcError::InvalidConfig);
        }
        let mb_cols = cfg.width.div_ceil(16);
        let mb_rows = cfg.height.div_ceil(16);
        let mb_total = mb_cols.checked_mul(mb_rows).ok_or(RcError::InvalidConfig)?;
        let bits_per_pic = cfg.bitrate / rc_fps(cfg);
        if bits_per_pic == 0 {
            return Err(RcError::InvalidConfig);
        }
        let bucket_size = if cfg.bucket_size != 0 {
            cfg.bucket_size
        } else {
            cfg.bitrate
        };
        // The bucket level is tracked as i32.
        if i32::try_from(bucket_size).is_err() {
            return Err(RcError::InvalidConfig);
        }
        let credit = bits_per_pic
            .saturating_mul(RC_CREDIT_FRAMES)
            .min(bucket_size);
        let skip_bits = mb_total / RC_SKIP_MB_DIV;
        let pixels = cfg
            .width
            .checked_mul(cfg.height)
            .ok_or(RcError::InvalidConfig)?;
        let seed = (38 * RC_Q8)
            - 6 * (log2_q8(bits_per_pic) - log2_q8(pixels) - log2_q8(RC_BPP_ANCHOR_Q16)
                + (16 * RC_Q8));
        let seed_qp_q8 = clamp_i32(
            seed,
            (cfg.qp_min as i32) * RC_Q8,
            (cfg.qp_max as i32) * RC_Q8,
        );
        self.cfg = *cfg;
        self.mb_rows = mb_rows;
        self.mb_total = mb_total;
        self.bits_per_pic = bits_per_pic;
        self.bucket_size = bucket_size;
        self.credit = credit;
        self.skip_bits = skip_bits;
        self.seed_qp_q8 = seed_qp_q8;
        Ok(())
    }

    fn inter_qp(&mut self, mut want_q8: i32) -> i32 {
        let mut floor_q8 = 0;
        let mut quiet_relax = false;
        if self.hold != 0 {
            return self.qp_hold_q8;
        }
        if self.quiet {
            if !self.have[1] || self.bucket > 0 {
                return self.qp_hold_q8;
            }
            floor_q8 = self.prev_qp_q8[1] - self.cfg.intra_qp_delta * RC_Q8;
            floor_q8 = clamp_i32(
                floor_q8,
                (self.cfg.qp_min as i32) * RC_Q8,
                (self.cfg.qp_max as i32) * RC_Q8,
            );
            if self.qp_hold_q8 <= floor_q8 {
                return self.qp_hold_q8;
            }
            want_q8 = floor_q8;
            quiet_relax = true;
        } else if self.intra_hold != 0 {
            return self.qp_hold_q8;
        }

        let err = clamp_i32(want_q8 - self.qp_hold_q8, -RC_EVID_STEP_Q8, RC_EVID_STEP_Q8);
        self.evidence_q8 = clamp_i32(self.evidence_q8 + err, -RC_EVID_CAP_Q8, RC_EVID_CAP_Q8);
        if self.evidence_q8 >= RC_EVID_UP_Q8 {
            let mut steps = self.evidence_q8 / RC_EVID_UP_Q8;
            if steps * RC_Q8 > RC_STEP_Q8 {
                steps = RC_STEP_Q8 / RC_Q8;
            }
            self.evidence_q8 -= steps * RC_EVID_UP_Q8;
            self.qp_hold_q8 += steps * RC_Q8;
        } else if self.evidence_q8 <= -RC_EVID_DOWN_Q8 {
            let mut steps = -self.evidence_q8 / RC_EVID_DOWN_Q8;
            if steps > RC_DOWN_MAX {
                steps = RC_DOWN_MAX;
            }
            self.evidence_q8 += steps * RC_EVID_DOWN_Q8;
            self.qp_hold_q8 -= steps * RC_Q8;
            if quiet_relax && self.qp_hold_q8 <= floor_q8 {
                self.qp_hold_q8 = floor_q8;
                if self.evidence_q8 < 0 {
                    self.evidence_q8 = 0;
                }
            }
            self.hold = RC_HOLD_FRAMES;
        }
        self.qp_hold_q8
    }

    fn frame_budget(&self, intra: bool) -> u32 {
        let gop = self.cfg.gop_len;
        let den = self.cfg.i_weight.saturating_add(gop).saturating_sub(1);
        let mut p = (self.bits_per_pic / den).saturating_mul(gop)
            + ((self.bits_per_pic % den).saturating_mul(gop)) / den;
        if p == 0 {
            p = 1;
        }
        if intra {
            p.saturating_mul(self.cfg.i_weight)
        } else {
            p
        }
    }

    fn target_bits(&self, intra: bool) -> u32 {
        let base = self.frame_budget(intra);
        let mut horizon = rc_fps(&self.cfg) / 2;
        if horizon == 0 {
            horizon = 1;
        }
        let target = i64::from(base) - i64::from(self.bucket) / i64::from(horizon);
        let (lo, hi) = if self.cfg.cbr {
            (i64::from(base - base / 4), i64::from(base + base / 4))
        } else {
            (i64::from(base / 2), i64::from(base) * 4)
        };
        target.clamp(lo, hi) as u32
    }

    fn checkpoints(&self, target: u32, frame: &mut RcFrame) {
        let ladder: [i8; DELTAS] = [-3, -2, -1, 0, 1, 2, 3];
        let mut points = if self.mb_rows > 1 {
            self.mb_rows - 1
        } else {
            1
        };
        if points > CHECKPOINTS as u32 {
            points = CHECKPOINTS as u32;
        }
        let dist = self.mb_total / (points + 1);
        if dist == 0 {
            return;
        }
        let words = rc_mul_div(target, RC_Q8 as u32, self.bits_per_cw_q8);
        let t = words / (points + 1) / 2;
        frame.checkpoint_distance = dist;
        for (i, slot) in frame.checkpoint_target.iter_mut().enumerate() {
            let n = if (i as u32) < points {
                i as u32 + 1
            } else {
                points
            };
            let v = (words / (points + 1)) * n / 32;
            *slot = v.min(65535) as u16;
        }
        for (i, slot) in frame.checkpoint_error.iter_mut().enumerate() {
            let mut steps = i as i32 - 3;
            if steps >= 0 {
                steps += 1;
            }
            let v = steps * (t / 4) as i32;
            *slot = clamp_i32(v, -32768, 32767) as i16;
        }
        frame.checkpoint_delta_qp = ladder;
    }
}

pub fn log2_q8(x: u32) -> i32 {
    if x == 0 {
        return 0;
    }
    let n = 31 - x.leading_zeros();
    let mut m = if n >= 30 {
        u64::from(x) >> (n - 30)
    } else {
        u64::from(x) << (30 - n)
    };
    let mut frac = 0i32;
    for _ in 0..8 {
        m = (m * m) >> 30;
        frac <<= 1;
        if m >= (2u64 << 30) {
            m >>= 1;
            frac |= 1;
        }
    }
    ((n << 8) as i32) + frac
}

pub fn dmv_penalty_1p(qp: u32) -> u32 {
    const FRAC: [u32; 6] = [65536, 73562, 82570, 92682, 104032, 116772];
    let n = qp + 6;
    (((1u64 << (n / 6)) * u64::from(FRAC[(n % 6) as usize])) >> 16) as u32
}

pub fn dmv_penalty_4p(qp: u32) -> u32 {
    (u64::from(dmv_penalty_1p(qp)) * 31 / 32) as u32
}

pub fn skip_penalty(qp: u32) -> u32 {
    interp_30_43(qp, 38, 11)
}

pub fn intra4x4_favor(qp: u32) -> u32 {
    interp_30_43(qp, 41, 32)
}

fn clamp_i32(value: i32, lo: i32, hi: i32) -> i32 {
    if value < lo {
        lo
    } else if value > hi {
        hi
    } else {
        value
    }
}

fn rc_mul_div(a: u32, b: u32, c: u32) -> u32 {
    if c == 0 {
        return 0;
    }
    (a / c)
        .saturating_mul(b)
        .saturating_add(((a % c).saturating_mul(b)) / c)
}

fn rc_fps(cfg: &RcConfig) -> u32 {
    let mut fps = cfg.fps_num.saturating_add(cfg.fps_den / 2) / cfg.fps_den;
    if fps == 0 {
        fps = 1;
    }
    if fps > 240 {
        fps = 240;
    }
    fps
}

fn interp_30_43(qp: u32, at30: u32, at43: u32) -> u32 {
    let span = at30 - at43;
    let qp = qp.clamp(30, 43);
    (at30 * 13 - span * (qp - 30) + 6) / 13
}

#[cfg(test)]
mod tests;
