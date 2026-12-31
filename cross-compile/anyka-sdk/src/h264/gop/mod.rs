// SPDX-License-Identifier: GPL-3.0-or-later
//! Which frames the encoder codes intra.
//!
//! Ported from OpenIPC/linux `ak-venc-gop.h`, copyright (C) 2026 Alex Zhang,
//! GPL-2.0-or-later.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Gop {
    pub gop: u32,
    since_idr: u32,
    force: bool,
}

impl Gop {
    pub fn new(gop: u32) -> Self {
        Self {
            gop,
            since_idr: 0,
            force: false,
        }
    }

    pub fn is_intra(&self) -> bool {
        !(self.since_idr != 0 && self.since_idr < self.gop)
    }

    pub fn request_intra(&mut self) {
        self.force = true;
    }

    pub fn forced(&self) -> bool {
        self.force
    }

    pub fn forced_done(&mut self) {
        self.force = false;
    }

    pub fn advance(&mut self, intra: bool) {
        if intra {
            self.since_idr = 1;
        } else {
            self.since_idr = self.since_idr.saturating_add(1);
        }
    }

    pub fn restart(&mut self) {
        self.since_idr = 0;
    }
}

#[cfg(test)]
mod tests;
