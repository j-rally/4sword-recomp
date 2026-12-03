//! GameCube ("Flipper") memory-mapped hardware, at register level.
//!
//! The recompiled game (with Nintendo's SDK linked in) drives these registers exactly as on the
//! console. Devices schedule their completions on the CPU's cycle scheduler; `Hw::event`
//! handles them, and `Hw::update_irq` drives the CPU's external interrupt line from the
//! processor interface's cause/mask registers.

pub mod ai;
pub mod di;
pub mod exi;
pub mod gba;
pub mod gx;
pub mod si;
pub mod vi;

use cpu::{Bus, Cpu};
use std::any::Any;

// Scheduler event ids (0 is the CPU decrementer).
pub const EV_VI_LINE: u32 = 1;
pub const EV_DI_DONE: u32 = 2;
pub const EV_AI_DMA: u32 = 3;
pub const EV_DSP: u32 = 4;
pub const EV_SI_DONE: u32 = 5;
pub const EV_EXI_DONE: u32 = 6;
pub const EV_ARAM_DMA: u32 = 7;
pub const EV_AI_STREAM: u32 = 8;

// PI interrupt cause bits.
pub const INT_GPERR: u32 = 1 << 0;
pub const INT_RSW: u32 = 1 << 1;
pub const INT_DI: u32 = 1 << 2;
pub const INT_SI: u32 = 1 << 3;
pub const INT_EXI: u32 = 1 << 4;
pub const INT_AI: u32 = 1 << 5;
pub const INT_DSP: u32 = 1 << 6;
pub const INT_MEM: u32 = 1 << 7;
pub const INT_VI: u32 = 1 << 8;
pub const INT_PE_TOKEN: u32 = 1 << 9;
pub const INT_PE_FINISH: u32 = 1 << 10;
pub const INT_CP: u32 = 1 << 11;
pub const INT_DEBUG: u32 = 1 << 12;
pub const INT_HSP: u32 = 1 << 13;

/// Controller state as the game sees it (already mapped from the host pad).
#[derive(Clone, Copy, Debug)]
pub struct PadState {
    pub connected: bool,
    /// GameCube button bits as in the SI response: 0x0001 Left 0x0002 Right 0x0004 Down 0x0008 Up
    /// 0x0010 Z 0x0020 R 0x0040 L 0x0100 A 0x0200 B 0x0400 X 0x0800 Y 0x1000 Start
    pub buttons: u16,
    pub stick_x: u8,
    pub stick_y: u8,
    pub c_x: u8,
    pub c_y: u8,
    pub trig_l: u8,
    pub trig_r: u8,
}

impl Default for PadState {
    fn default() -> Self {
        PadState { connected: false, buttons: 0, stick_x: 128, stick_y: 128, c_x: 128, c_y: 128, trig_l: 0, trig_r: 0 }
    }
}

/// Things the hardware hands to the host each video field.
#[derive(Default)]
pub struct HostIo {
    /// A video field started: (XFB address to show, width, height).
    pub field_ready: Option<(u32, u32, u32)>,
    /// Rumble requested per port.
    pub rumble: [bool; 4],
    /// Audio from AI DMA (and streaming), interleaved stereo i16 at `audio_rate`.
    pub audio: Vec<i16>,
    pub audio_rate: u32,
}

/// Guest pc and lr (pc << 32 | lr) at the last write-gather burst: tags draws in debug logs.
pub static GATHER_PC: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub struct Hw {
    pub pi_intsr: u32,
    pub pi_intmr: u32,
    pub pi_fifo_base: u32,
    pub pi_fifo_end: u32,
    pub pi_fifo_wptr: u32,
    pub mi: [u16; 0x80],

    pub vi: vi::Vi,
    pub di: di::Di,
    pub si: si::Si,
    pub exi: exi::Exi,
    pub ai: ai::Audio,
    pub gx: gx::Gx,

    pub pads: [PadState; 4],
    pub io: HostIo,
    pub log_unknown: u32,
}

impl Hw {
    pub fn new(disc: disc::Disc) -> Hw {
        Hw {
            pi_intsr: 0,
            pi_intmr: 0,
            pi_fifo_base: 0,
            pi_fifo_end: 0,
            pi_fifo_wptr: 0,
            mi: [0; 0x80],
            vi: vi::Vi::new(),
            di: di::Di::new(disc),
            si: si::Si::new(),
            exi: exi::Exi::new(),
            ai: ai::Audio::new(),
            gx: gx::Gx::new(),
            pads: [PadState::default(); 4],
            io: HostIo::default(),
            log_unknown: 0,
        }
    }

    pub fn raise(&mut self, c: &mut Cpu, bits: u32) {
        self.pi_intsr |= bits;
        self.update_irq(c);
    }
    pub fn lower(&mut self, c: &mut Cpu, bits: u32) {
        self.pi_intsr &= !bits;
        self.update_irq(c);
    }
    /// Recompute the CPU external interrupt line from all device states.
    pub fn update_irq(&mut self, c: &mut Cpu) {
        let line = self.pi_intsr & self.pi_intmr != 0;
        if line && !c.ext_irq {
            c.force_slice_end();
        }
        c.ext_irq = line;
    }
    fn set_level(&mut self, c: &mut Cpu, bit: u32, on: bool) {
        if on {
            self.pi_intsr |= bit;
        } else {
            self.pi_intsr &= !bit;
        }
        self.update_irq(c);
    }
    /// Re-derive level-triggered causes owned by devices.
    pub fn refresh_levels(&mut self, c: &mut Cpu) {
        let vi = self.vi.irq();
        let di = self.di.irq();
        let si = self.si.irq();
        let exi = self.exi.irq();
        let ai = self.ai.ai_irq();
        let dsp = self.ai.dsp_irq();
        let (tok, fin) = self.gx.pe_irq();
        let cp = self.gx.cp_irq();
        self.set_level(c, INT_VI, vi);
        self.set_level(c, INT_DI, di);
        self.set_level(c, INT_SI, si);
        self.set_level(c, INT_EXI, exi);
        self.set_level(c, INT_AI, ai);
        self.set_level(c, INT_DSP, dsp);
        self.set_level(c, INT_PE_TOKEN, tok);
        self.set_level(c, INT_PE_FINISH, fin);
        self.set_level(c, INT_CP, cp);
    }

    pub fn reset_state(&mut self, c: &mut Cpu) {
        self.vi.start(c);
        self.ai.start(c);
    }

    fn pi_read(&mut self, _c: &mut Cpu, off: u32) -> u32 {
        match off & 0xFFC {
            0x00 => self.pi_intsr | (1 << 16), // reset switch not pressed
            0x04 => self.pi_intmr,
            0x0C => self.pi_fifo_base,
            0x10 => self.pi_fifo_end,
            0x14 => self.pi_fifo_wptr,
            0x24 => 0,
            0x2C => 0x2465_00B1, // Flipper revision (retail)
            _ => 0,
        }
    }
    fn pi_write(&mut self, c: &mut Cpu, off: u32, v: u32) {
        match off & 0xFFC {
            0x00 => {
                // Writing 1s clears the edge-triggered RSW/GP/debug causes.
                self.pi_intsr &= !(v & (INT_RSW | INT_GPERR | INT_DEBUG | INT_HSP));
                self.update_irq(c);
            }
            0x04 => {
                self.pi_intmr = v;
                self.update_irq(c);
            }
            0x0C => self.pi_fifo_base = v & 0x03FF_FFE0,
            0x10 => self.pi_fifo_end = v & 0x03FF_FFE0,
            0x14 => self.pi_fifo_wptr = v & 0x07FF_FFE0,
            _ => {}
        }
    }

    /// Gather-pipe write (0xCC008000): bytes go to the PI FIFO in RAM and on to the GPU.
    fn gather_write(&mut self, c: &mut Cpu, data: &[u8]) {
        GATHER_PC.store((c.pc as u64) << 32 | c.lr as u64, std::sync::atomic::Ordering::Relaxed);
        // Copy into the PI FIFO in RAM in runs up to the wrap point.
        let mut rest = data;
        while !rest.is_empty() {
            let w = self.pi_fifo_wptr & 0x03FF_FFFF;
            let room = if self.pi_fifo_end != 0 { (self.pi_fifo_end + 32).saturating_sub(w).max(1) as usize } else { usize::MAX };
            let n = rest.len().min(room);
            let a = w as usize & cpu::RAM_MASK as usize;
            if a + n <= c.ram.len() {
                c.ram[a..a + n].copy_from_slice(&rest[..n]);
            } else {
                for (k, &b) in rest[..n].iter().enumerate() {
                    c.ram[(a + k) & cpu::RAM_MASK as usize] = b;
                }
            }
            self.pi_fifo_wptr += n as u32;
            if self.pi_fifo_end != 0 && (self.pi_fifo_wptr & 0x03FF_FFFF) >= self.pi_fifo_end + 32 {
                self.pi_fifo_wptr = self.pi_fifo_base | (self.pi_fifo_wptr & 0x0400_0000) ^ 0x0400_0000;
            }
            rest = &rest[n..];
        }
        self.gx.fifo_bytes(c, data);
        if self.gx.irq_changed {
            self.gx.irq_changed = false;
            self.refresh_levels(c);
        }
    }

    pub fn event(&mut self, c: &mut Cpu, id: u32, param: u64) {
        match id {
            EV_VI_LINE => {
                if let Some(f) = self.vi.line(c) {
                    self.io.field_ready = Some(f);
                    self.si.vi_field(&self.pads, c.now());
                }
            }
            EV_DI_DONE => self.di.complete(c, param),
            EV_AI_DMA => self.ai.aid_event(c, &mut self.io),
            EV_DSP => self.ai.dsp_event(c, param),
            EV_SI_DONE => self.si.complete(param),
            EV_EXI_DONE => self.exi.complete(c, param),
            EV_ARAM_DMA => self.ai.aram_done(),
            EV_AI_STREAM => self.ai.ai_stream_event(c),
            _ => eprintln!("[hw] unknown event {id}"),
        }
        self.refresh_levels(c);
    }
}

impl Bus for Hw {
    fn read(&mut self, c: &mut Cpu, addr: u32, size: u32) -> u32 {
        let off = addr & 0xFFFF;
        let v = match off {
            0x0000..=0x0FFF => self.gx.cp_read(c, off) as u32,
            0x1000..=0x1FFF => self.gx.pe_read(off) as u32,
            0x2000..=0x2FFF => {
                // VI is 16-bit; 32-bit reads return two halves.
                if size == 4 {
                    ((self.vi.read16(c, off) as u32) << 16) | self.vi.read16(c, off + 2) as u32
                } else {
                    self.vi.read16(c, off) as u32
                }
            }
            0x3000..=0x3FFF => self.pi_read(c, off),
            0x4000..=0x4FFF => self.mi[((off & 0xFF) >> 1) as usize] as u32,
            0x5000..=0x5FFF => {
                if size == 4 {
                    ((self.ai.dsp_read16(c, off) as u32) << 16) | self.ai.dsp_read16(c, off + 2) as u32
                } else {
                    self.ai.dsp_read16(c, off) as u32
                }
            }
            0x6000..=0x63FF => self.di.read(off),
            0x6400..=0x67FF => self.si.read(off, &self.pads),
            0x6800..=0x6BFF => self.exi.read(off),
            0x6C00..=0x6FFF => self.ai.ai_read(c, off),
            _ => {
                if self.log_unknown < 64 {
                    self.log_unknown += 1;
                    eprintln!("[hw] read{} unknown {:08X}", size * 8, addr);
                }
                0
            }
        };
        // Sub-word reads of 32-bit registers.
        match size {
            1 => (v >> (8 * (3 - (addr & 3)))) & 0xFF,
            2 if !matches!(off, 0x0000..=0x2FFF | 0x4000..=0x5FFF) => (v >> (8 * (2 - (addr & 2)))) & 0xFFFF,
            _ => v,
        }
    }

    fn write(&mut self, c: &mut Cpu, addr: u32, size: u32, val: u32) {
        let off = addr & 0xFFFF;
        match off {
            0x0000..=0x0FFF => self.gx.cp_write(c, off, val as u16, size, self.pi_fifo_wptr),
            0x1000..=0x1FFF => self.gx.pe_write(off, val as u16),
            0x2000..=0x2FFF => {
                if size == 4 {
                    self.vi.write16(c, off, (val >> 16) as u16);
                    self.vi.write16(c, off + 2, val as u16);
                } else {
                    self.vi.write16(c, off, val as u16);
                }
            }
            0x3000..=0x3FFF => self.pi_write(c, off, val),
            0x4000..=0x4FFF => self.mi[((off & 0xFF) >> 1) as usize] = val as u16,
            0x5000..=0x5FFF => {
                if size == 4 {
                    self.ai.dsp_write16(c, off, (val >> 16) as u16);
                    self.ai.dsp_write16(c, off + 2, val as u16);
                } else {
                    self.ai.dsp_write16(c, off, val as u16);
                }
            }
            0x6000..=0x63FF => self.di.write(c, off, val),
            0x6400..=0x67FF => self.si.write(c, off, val, &self.pads),
            0x6800..=0x6BFF => self.exi.write(c, off, val),
            0x6C00..=0x6FFF => self.ai.ai_write(c, off, val),
            0x8000..=0x8FFF => {
                let b = val.to_be_bytes();
                self.gather_write(c, &b[(4 - size as usize)..])
            }
            _ => {
                if self.log_unknown < 64 {
                    self.log_unknown += 1;
                    eprintln!("[hw] write{} unknown {:08X} = {:X}", size * 8, addr, val);
                }
            }
        }
        if off < 0x8000 {
            self.refresh_levels(c);
        }
    }

    fn event(&mut self, c: &mut Cpu, id: u32, param: u64) {
        Hw::event(self, c, id, param)
    }

    fn gather(&mut self, c: &mut Cpu, data: &[u8]) {
        self.gather_write(c, data)
    }

    fn as_any(&mut self) -> &mut dyn Any {
        self
    }
}

impl snap::Field for PadState {
    fn snap(&mut self, s: &mut snap::Snap) {
        snap::fields!(s, self; connected, buttons, stick_x, stick_y, c_x, c_y, trig_l, trig_r);
    }
    fn blank() -> Self {
        PadState::default()
    }
}

impl Hw {
    /// Save or load all device state, including the renderer's guest-visible state and the DSP.
    /// Host-side output (`io`) is not state: it is consumed every field.
    pub fn snap(&mut self, s: &mut snap::Snap) {
        s.section("pi");
        snap::fields!(s, self; pi_intsr, pi_intmr, pi_fifo_base, pi_fifo_end, pi_fifo_wptr, mi, pads);
        self.vi.snap(s);
        self.di.snap(s);
        self.si.snap(s);
        self.exi.snap(s);
        self.ai.snap(s);
        self.gx.snap(s);
        s.section("gpu");
        self.gx.backend.snap(s);
        s.section("end");
    }
}
