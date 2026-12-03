//! A small Game Boy Advance that runs the program the game uploads over the link cable.
//!
//! Only what that program needs is here: the ARM7TDMI (ARM and Thumb), memory, DMA, interrupts,
//! the display (tile, affine and bitmap modes, sprites, windows, blending), the keypad and the
//! JOY BUS link registers. BIOS calls are done in Rust, so no BIOS image is needed. Sound is
//! ignored. Everything is deterministic: the GBA advances only when the host clocks it.

pub mod bios;
pub mod bus;
pub mod cpu;
pub mod ppu;

use bus::{Bus, IRQ_HBLANK, IRQ_SERIAL, IRQ_VBLANK, IRQ_VCOUNT};
use cpu::{Arm, MODE_IRQ, MODE_SVC, MODE_SYS};
use ppu::Ppu;

pub use ppu::{H, W};

/// GBA CPU clock (Hz).
pub const CLOCK: u64 = 16_777_216;
const LINE: u32 = 1232;
const HDRAW: u32 = 960;

#[derive(Clone)]
pub struct Gba {
    pub cpu: Arm,
    pub bus: Bus,
    pub ppu: Ppu,
    /// Cycles run since power-on.
    pub cycles: u64,
    line_cycle: u32,
    in_hblank: bool,
    /// The last complete frame (0xAARRGGBB, 240x160).
    pub frame: Vec<u32>,
    /// Frames completed.
    pub frames: u64,
}

impl Gba {
    /// A GBA that has just received `image` by multiboot: the program is at 0x02000000 and
    /// starts at its entry point (0x020000C0), the link already in JOY BUS mode.
    pub fn boot(image: &[u8]) -> Gba {
        let mut g = Gba {
            cpu: Arm::default(),
            bus: Bus::default(),
            ppu: Ppu::default(),
            cycles: 0,
            line_cycle: 0,
            in_hblank: false,
            frame: vec![0xFF00_0000; W * H],
            frames: 0,
        };
        let n = image.len().min(g.bus.ewram.len());
        g.bus.ewram[..n].copy_from_slice(&image[..n]);
        g.cpu.set_banked_sp(MODE_SVC, 0x0300_7FE0);
        g.cpu.set_banked_sp(MODE_IRQ, 0x0300_7FA0);
        g.cpu.set_banked_sp(MODE_SYS, 0x0300_7F00);
        g.cpu.pc = 0x0200_00C0;
        g.bus.io[0x134..0x136].copy_from_slice(&0xC000u16.to_le_bytes());
        g
    }

    /// Run until `target` cycles since power-on.
    pub fn run_to(&mut self, target: u64) {
        while self.cycles < target {
            let n = if self.bus.halted {
                if self.bus.irq_pending() {
                    self.bus.halted = false;
                    continue;
                }
                let next = if self.in_hblank { LINE - self.line_cycle } else { HDRAW - self.line_cycle };
                (next as u64).min(target - self.cycles).max(1) as u32
            } else {
                if self.bus.ime && self.bus.irq_pending() && self.cpu.irq_enabled() {
                    self.cpu.irq();
                }
                let n = self.cpu.step(&mut self.bus);
                if self.bus.affine_dirty != [false; 2] {
                    let d = self.bus.affine_dirty;
                    self.ppu.latch_refs(&self.bus, d);
                    self.bus.affine_dirty = [false; 2];
                }
                n
            };
            self.advance(n);
        }
    }

    fn advance(&mut self, n: u32) {
        self.cycles += n as u64;
        self.line_cycle += n;
        loop {
            if !self.in_hblank && self.line_cycle >= HDRAW {
                self.in_hblank = true;
                self.bus.disp_flags |= 2;
                if self.bus.io16(4) & 0x10 != 0 {
                    self.bus.raise(IRQ_HBLANK);
                }
                let y = self.bus.vcount as usize;
                if y < H {
                    self.ppu.render_line(&self.bus, y);
                    self.bus.trigger_dma(2);
                }
            } else if self.line_cycle >= LINE {
                self.line_cycle -= LINE;
                self.in_hblank = false;
                self.bus.disp_flags &= !2;
                self.bus.vcount = (self.bus.vcount + 1) % 228;
                let v = self.bus.vcount;
                if v == H as u16 {
                    self.bus.disp_flags |= 1;
                    if self.bus.io16(4) & 0x08 != 0 {
                        self.bus.raise(IRQ_VBLANK);
                    }
                    self.bus.trigger_dma(1);
                    self.frame.copy_from_slice(&self.ppu.work);
                    self.frames += 1;
                    self.ppu.latch_refs(&self.bus, [true, true]);
                } else if v == 227 {
                    self.bus.disp_flags &= !1;
                }
                let stat = self.bus.io16(4);
                if v == stat >> 8 {
                    self.bus.disp_flags |= 4;
                    if stat & 0x20 != 0 {
                        self.bus.raise(IRQ_VCOUNT);
                    }
                } else {
                    self.bus.disp_flags &= !4;
                }
            } else {
                break;
            }
        }
    }

    fn joy_irq(&mut self) {
        if self.bus.joycnt & 0x40 != 0 {
            self.bus.raise(IRQ_SERIAL);
        }
    }

    /// One JOY BUS command from the GameCube (command byte + payload). Returns the reply, as the
    /// link hardware gives it; the GBA program sees the interrupt when it next runs.
    pub fn joy(&mut self, out: &[u8]) -> Vec<u8> {
        match out.first().copied().unwrap_or(0) {
            0xFF => {
                let r = vec![0x00, 0x04, self.bus.joystat];
                self.bus.joycnt |= 1;
                self.joy_irq();
                r
            }
            0x00 => vec![0x00, 0x04, self.bus.joystat],
            0x14 => {
                let mut r = self.bus.joy_trans.to_le_bytes().to_vec();
                r.push(self.bus.joystat);
                self.bus.joystat &= !0x08;
                self.bus.joycnt |= 4;
                self.joy_irq();
                r
            }
            0x15 => {
                let b = |k: usize| out.get(k).copied().unwrap_or(0);
                self.bus.joy_recv = u32::from_le_bytes([b(1), b(2), b(3), b(4)]);
                self.bus.joystat |= 0x02;
                self.bus.joycnt |= 2;
                self.joy_irq();
                vec![self.bus.joystat]
            }
            _ => vec![],
        }
    }

    /// The last frame as a binary PPM image.
    pub fn frame_ppm(&self) -> Vec<u8> {
        let mut v = format!("P6\n{W} {H}\n255\n").into_bytes();
        for &p in &self.frame {
            v.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
        }
        v
    }

    pub fn snap(&mut self, s: &mut snap::Snap) {
        s.section("gba");
        self.cpu.snap(s);
        self.bus.snap(s);
        snap::fields!(s, self; cycles, line_cycle, in_hblank, frame, frames);
        let w = &mut self.ppu;
        snap::fields!(s, w; work, refs);
    }
}
