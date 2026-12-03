//! Disc Interface: DVD drive commands, read DMA from the disc image.

use crate::EV_DI_DONE;
use cpu::{Cpu, CPU_HZ};

pub struct Di {
    pub disc: disc::Disc,
    sr: u32,
    cvr: u32,
    cmd: [u32; 3],
    mar: u32,
    length: u32,
    cr: u32,
    immbuf: u32,
    cfg: u32,
    pending: Option<Pending>,
    pub log: bool,
}

struct Pending {
    data: Option<Vec<u8>>,
    imm: Option<u32>,
}

const SR_DEINTMASK: u32 = 2;
const SR_DEINT: u32 = 4;
const SR_TCINTMASK: u32 = 8;
const SR_TCINT: u32 = 16;
const SR_BRKINTMASK: u32 = 32;
const SR_BRKINT: u32 = 64;

/// Simulated drive throughput (bytes per second) and command latency.
const DRIVE_BPS: u64 = 3_125_000 * 2;
const DRIVE_LATENCY: u64 = CPU_HZ / 4000;

impl Di {
    pub fn new(disc: disc::Disc) -> Di {
        Di {
            disc,
            sr: 0,
            cvr: 0,
            cmd: [0; 3],
            mar: 0,
            length: 0,
            cr: 0,
            immbuf: 0,
            cfg: 0,
            pending: None,
            log: std::env::var_os("FSA_LOG_DI").is_some(),
        }
    }

    pub fn irq(&self) -> bool {
        (self.sr & SR_TCINT != 0 && self.sr & SR_TCINTMASK != 0)
            || (self.sr & SR_DEINT != 0 && self.sr & SR_DEINTMASK != 0)
            || (self.sr & SR_BRKINT != 0 && self.sr & SR_BRKINTMASK != 0)
            || (self.cvr & 4 != 0 && self.cvr & 2 != 0)
    }

    pub fn read(&mut self, off: u32) -> u32 {
        match off & 0x3FC {
            0x00 => self.sr,
            0x04 => self.cvr,
            0x08 => self.cmd[0],
            0x0C => self.cmd[1],
            0x10 => self.cmd[2],
            0x14 => self.mar,
            0x18 => self.length,
            0x1C => self.cr,
            0x20 => self.immbuf,
            0x24 => self.cfg,
            _ => 0,
        }
    }

    pub fn write(&mut self, c: &mut Cpu, off: u32, v: u32) {
        match off & 0x3FC {
            0x00 => {
                let clear = v & (SR_DEINT | SR_TCINT | SR_BRKINT);
                self.sr = (self.sr & !clear & !(SR_DEINTMASK | SR_TCINTMASK | SR_BRKINTMASK))
                    | (v & (SR_DEINTMASK | SR_TCINTMASK | SR_BRKINTMASK));
                if v & 1 != 0 {
                    // Break request: abort the pending command.
                    self.pending = None;
                    self.cr &= !1;
                    self.sr |= SR_BRKINT;
                }
            }
            0x04 => {
                self.cvr = (self.cvr & !(v & 4)) & !2 | (v & 2);
            }
            0x08 => self.cmd[0] = v,
            0x0C => self.cmd[1] = v,
            0x10 => self.cmd[2] = v,
            0x14 => self.mar = v & 0x03FF_FFE0,
            0x18 => self.length = v & !0x1F,
            0x1C => {
                self.cr = v & 7;
                if v & 1 != 0 {
                    self.execute(c);
                }
            }
            0x20 => self.immbuf = v,
            0x24 => self.cfg = v,
            _ => {}
        }
    }

    fn execute(&mut self, c: &mut Cpu) {
        let op = self.cmd[0] >> 24;
        let mut delay = DRIVE_LATENCY;
        let mut p = Pending { data: None, imm: None };
        match op {
            0xA8 => {
                let off = (self.cmd[1] as u64) << 2;
                let len = if self.cr & 2 != 0 { self.length } else { self.cmd[2] };
                if self.log {
                    eprintln!("[di] read disc {:08X} len {:X} -> {:08X}", off, len, self.mar);
                }
                let data = self.disc.read_vec(off, len as usize).unwrap_or_else(|_| vec![0; len as usize]);
                delay += len as u64 * CPU_HZ / DRIVE_BPS;
                if self.cr & 2 != 0 {
                    p.data = Some(data);
                } else {
                    p.imm = Some(u32::from_be_bytes([data[0], data[1], data[2], data[3]]));
                }
            }
            0x12 => {
                // Inquiry: drive revision info.
                let mut d = vec![0u8; 0x20];
                d[2..4].copy_from_slice(&0x0002u16.to_be_bytes());
                d[4..8].copy_from_slice(&0x2001_0608u32.to_be_bytes());
                d[8] = 0x61;
                p.data = Some(d[..self.length.min(0x20) as usize].to_vec());
            }
            0xAB => {} // seek
            0xE0 => p.imm = Some(0), // request error: none
            0xE1 => {}               // audio stream: not used by this game
            0xE2 => p.imm = Some(0),
            0xE3 => {} // stop motor
            0xE4 => {} // audio buffer config
            _ => {
                eprintln!("[di] unknown command {:08X} {:08X} {:08X}", self.cmd[0], self.cmd[1], self.cmd[2]);
            }
        }
        self.pending = Some(p);
        c.schedule(delay, EV_DI_DONE, 0);
    }

    pub fn complete(&mut self, c: &mut Cpu, _param: u64) {
        let Some(p) = self.pending.take() else { return };
        if let Some(d) = p.data {
            let n = d.len();
            c.ram_slice_mut(self.mar, n).copy_from_slice(&d);
            self.mar = self.mar.wrapping_add(n as u32);
            self.length = 0;
        }
        if let Some(v) = p.imm {
            self.immbuf = v;
        }
        self.cr &= !1;
        self.sr |= SR_TCINT;
    }
}

impl snap::Field for Pending {
    fn snap(&mut self, s: &mut snap::Snap) {
        snap::fields!(s, self; data, imm);
    }
    fn blank() -> Self {
        Pending { data: None, imm: None }
    }
}

impl Di {
    /// The disc itself is not state (the same image is required to load).
    pub fn snap(&mut self, s: &mut snap::Snap) {
        s.section("di");
        snap::fields!(s, self; sr, cvr, cmd, mar, length, cr, immbuf, cfg, pending);
    }
}
