//! Video Interface: line timing, display interrupts, framebuffer addresses.

use crate::EV_VI_LINE;
use cpu::{Cpu, CPU_HZ};

pub struct Vi {
    pub regs: [u16; 0x80],
    /// Current line within the frame, 1-based (1..=lines_per_frame).
    pub vct: u32,
    line_cycles: u64,
    last_line_time: u64,
}

impl Vi {
    pub fn new() -> Vi {
        let mut v = Vi { regs: [0; 0x80], vct: 1, line_cycles: 0, last_line_time: 0 };
        v.recompute_timing();
        v
    }

    fn interlaced(&self) -> bool {
        // DCR bit 2: NIN (non-interlaced).
        self.regs[1] & 4 == 0
    }
    fn is_pal(&self) -> bool {
        (self.regs[1] >> 8) & 3 == 1
    }
    pub fn lines_per_frame(&self) -> u32 {
        let base = if self.is_pal() { 625 } else { 525 };
        if self.interlaced() { base } else { base - 1 }
    }
    fn recompute_timing(&mut self) {
        // NTSC: 59.94 fields/s (262.5 lines per field interlaced / 262 progressive-on-NTSC).
        let (fields_per_sec, lines_per_field) = if self.is_pal() { (50.0, 312.5) } else { (59.94, 262.5) };
        let lines_per_sec: f64 = fields_per_sec * lines_per_field;
        self.line_cycles = (CPU_HZ as f64 / lines_per_sec) as u64;
    }

    pub fn start(&mut self, c: &mut Cpu) {
        self.last_line_time = c.now();
        c.schedule(self.line_cycles, EV_VI_LINE, 0);
    }

    /// Advance one line. Returns Some((xfb, width, height)) when a new field begins.
    pub fn line(&mut self, c: &mut Cpu) -> Option<(u32, u32, u32)> {
        self.last_line_time = c.now();
        c.schedule(self.line_cycles, EV_VI_LINE, 0);
        self.vct += 1;
        let lpf = self.lines_per_frame();
        if self.vct > lpf {
            self.vct = 1;
        }
        // Display interrupts DI0..DI3: VCT in bits 16..25 of the 32-bit register, enable bit 28,
        // status bit 31.
        for k in 0..4 {
            let hi = self.regs[0x18 + 2 * k] as u32;
            let vct = hi & 0x3FF;
            if vct == self.vct {
                self.regs[0x18 + 2 * k] |= 0x8000;
            }
        }
        let half = (lpf + 1) / 2;
        if self.vct == 1 || (self.interlaced() && self.vct == half + 1) {
            let top = self.vct == 1;
            let fbl = if top { self.reg32(0x1C) } else { self.reg32(0x24) };
            let mut addr = fbl & 0x00FF_FFFF;
            // Bit 28 (POFF): address is in 32-byte units.
            if fbl & (1 << 28) != 0 {
                addr = (fbl & 0x00FF_FFFF) << 5;
            }
            // HSW (0x48): WPL (bits 8..14) = picture width in 16-pixel units.
            let wpl = ((self.regs[0x24] >> 8) & 0x7F) as u32;
            let w = if wpl > 0 { wpl * 16 } else { 640 };
            let acv = ((self.regs[0x00] >> 4) & 0x3FF) as u32; // active video lines per field
            let h = if self.interlaced() { acv * 2 } else { acv };
            return Some((addr, w, h.max(1)));
        }
        None
    }

    pub fn reg32(&self, off: u32) -> u32 {
        let i = (off >> 1) as usize;
        ((self.regs[i] as u32) << 16) | self.regs[i + 1] as u32
    }

    pub fn irq(&self) -> bool {
        (0..4).any(|k| {
            let hi = self.regs[0x18 + 2 * k];
            hi & 0x8000 != 0 && hi & 0x1000 != 0
        })
    }

    pub fn read16(&mut self, c: &mut Cpu, off: u32) -> u16 {
        let o = (off & 0xFF) as usize;
        match o {
            0x2C => {
                // DPV: current vertical position (1-based) - derive from time within the line.
                self.vct as u16
            }
            0x2E => {
                let into = c.now().saturating_sub(self.last_line_time);
                let htr_len = (self.regs[3] & 0x3FF).max(1) as u64; // HTR0.HLW: half-line width
                (1 + (into * htr_len * 2 / self.line_cycles.max(1)) as u16).min(htr_len as u16 * 2)
            }
            _ => self.regs[o >> 1],
        }
    }

    pub fn write16(&mut self, _c: &mut Cpu, off: u32, v: u16) {
        let o = (off & 0xFF) as usize;
        match o {
            0x30 | 0x34 | 0x38 | 0x3C => {
                // DIn high half: writing with bit 15 clear acknowledges the interrupt.
                self.regs[o >> 1] = v;
            }
            0x02 => {
                self.regs[1] = v;
                self.recompute_timing();
            }
            _ => self.regs[o >> 1] = v,
        }
    }
}

impl Default for Vi {
    fn default() -> Self {
        Self::new()
    }
}

impl Vi {
    pub fn snap(&mut self, s: &mut snap::Snap) {
        s.section("vi");
        snap::fields!(s, self; regs, vct, line_cycles, last_line_time);
    }
}
