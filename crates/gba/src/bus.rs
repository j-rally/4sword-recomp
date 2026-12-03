//! GBA memory map, I/O registers, DMA and the JOY BUS (link cable to the GameCube) registers.

pub const IRQ_VBLANK: u16 = 1;
pub const IRQ_HBLANK: u16 = 2;
pub const IRQ_VCOUNT: u16 = 4;
pub const IRQ_SERIAL: u16 = 0x80;

/// The BIOS area: only the IRQ vector and the BIOS IRQ handler are needed (software interrupts
/// are handled in Rust). The handler is the standard one: save r0-r3/r12/lr, call the user
/// handler at [0x03FFFFFC], restore, return from the exception.
fn bios_image() -> Vec<u8> {
    let mut b = vec![0u8; 0x4000];
    let mut put = |a: usize, w: u32| b[a..a + 4].copy_from_slice(&w.to_le_bytes());
    put(0x18, 0xEA00_0042); // b 0x128
    put(0x128, 0xE92D_500F); // stmfd sp!, {r0-r3, r12, lr}
    put(0x12C, 0xE3A0_0301); // mov r0, #0x04000000
    put(0x130, 0xE28F_E000); // add lr, pc, #0
    put(0x134, 0xE510_F004); // ldr pc, [r0, #-4]
    put(0x138, 0xE8BD_500F); // ldmfd sp!, {r0-r3, r12, lr}
    put(0x13C, 0xE25E_F004); // subs pc, lr, #4
    b
}

#[derive(Clone, Copy, Default)]
pub struct Dma {
    src: u32,
    dst: u32,
    count: u32,
    ctrl: u16,
}

#[derive(Clone)]
pub struct Bus {
    bios: Vec<u8>,
    pub ewram: Vec<u8>,
    pub iwram: Vec<u8>,
    pub pal: Vec<u8>,
    pub vram: Vec<u8>,
    pub oam: Vec<u8>,
    /// Raw I/O register storage (registers with side effects are kept in the fields below).
    pub io: Vec<u8>,
    /// Wait cycles accumulated by the current instruction.
    pub wait: u32,
    /// Pressed GBA buttons (1 = pressed).
    pub keys: u16,
    pub ie: u16,
    pub if_: u16,
    pub ime: bool,
    pub halted: bool,
    /// DISPSTAT status bits 0-2 (vblank, hblank, vcount match).
    pub disp_flags: u16,
    pub vcount: u16,
    pub joycnt: u16,
    pub joystat: u8,
    pub joy_recv: u32,
    pub joy_trans: u32,
    dma: [Dma; 4],
    /// Set when the affine reference points were written (the PPU relatches them).
    pub affine_dirty: [bool; 2],
}

impl Default for Bus {
    fn default() -> Self {
        Bus {
            bios: bios_image(),
            ewram: vec![0; 0x40000],
            iwram: vec![0; 0x8000],
            pal: vec![0; 0x400],
            vram: vec![0; 0x18000],
            oam: vec![0; 0x400],
            io: vec![0; 0x400],
            wait: 0,
            keys: 0,
            ie: 0,
            if_: 0,
            ime: false,
            halted: false,
            disp_flags: 0,
            vcount: 0,
            joycnt: 0,
            joystat: 0,
            joy_recv: 0,
            joy_trans: 0,
            dma: [Dma::default(); 4],
            affine_dirty: [false; 2],
        }
    }
}

fn vram_off(a: u32) -> usize {
    let o = (a & 0x1FFFF) as usize;
    if o >= 0x18000 {
        o - 0x8000
    } else {
        o
    }
}

impl Bus {
    pub fn irq_pending(&self) -> bool {
        self.ie & self.if_ != 0
    }
    pub fn raise(&mut self, bits: u16) {
        self.if_ |= bits;
    }

    fn cost(&mut self, a: u32, wide: bool) {
        self.wait += match a >> 24 {
            2 => {
                if wide {
                    5
                } else {
                    2
                }
            }
            5 | 6 if wide => 1,
            8..=0xD => 4,
            _ => 0,
        };
    }

    pub fn io16(&self, off: u32) -> u16 {
        let o = (off & 0x3FE) as usize;
        u16::from_le_bytes([self.io[o], self.io[o + 1]])
    }
    pub fn io32(&self, off: u32) -> u32 {
        self.io16(off) as u32 | (self.io16(off + 2) as u32) << 16
    }

    // ---------------- reads ----------------

    pub fn read8(&mut self, a: u32) -> u8 {
        self.cost(a, false);
        match a >> 24 {
            0 => *self.bios.get(a as usize).unwrap_or(&0),
            2 => self.ewram[(a & 0x3FFFF) as usize],
            3 => self.iwram[(a & 0x7FFF) as usize],
            4 => {
                let v = self.io_read16(a & 0x3FE);
                (v >> ((a & 1) * 8)) as u8
            }
            5 => self.pal[(a & 0x3FF) as usize],
            6 => self.vram[vram_off(a)],
            7 => self.oam[(a & 0x3FF) as usize],
            8..=0xD => (((a >> 1) & 0xFFFF) >> ((a & 1) * 8)) as u8,
            _ => 0,
        }
    }

    pub fn read16(&mut self, a: u32) -> u16 {
        self.cost(a, false);
        let a = a & !1;
        let le = |m: &[u8], o: usize| u16::from_le_bytes([m[o], m[o + 1]]);
        match a >> 24 {
            0 => {
                if (a as usize) < self.bios.len() {
                    le(&self.bios, a as usize)
                } else {
                    0
                }
            }
            2 => le(&self.ewram, (a & 0x3FFFF) as usize),
            3 => le(&self.iwram, (a & 0x7FFF) as usize),
            4 => self.io_read16(a & 0x3FE),
            5 => le(&self.pal, (a & 0x3FF) as usize),
            6 => le(&self.vram, vram_off(a)),
            7 => le(&self.oam, (a & 0x3FF) as usize),
            8..=0xD => ((a >> 1) & 0xFFFF) as u16,
            _ => 0,
        }
    }

    pub fn read32(&mut self, a: u32) -> u32 {
        self.cost(a, true);
        let w = self.wait;
        let a = a & !3;
        let v = self.read16(a) as u32 | (self.read16(a + 2) as u32) << 16;
        self.wait = w;
        v
    }

    fn io_read16(&mut self, o: u32) -> u16 {
        match o {
            0x004 => (self.io16(4) & 0xFFF8) | self.disp_flags,
            0x006 => self.vcount,
            0x130 => !self.keys & 0x3FF,
            0x140 => self.joycnt,
            0x150 | 0x152 => {
                self.joystat &= !0x02;
                (self.joy_recv >> ((o - 0x150) * 8)) as u16
            }
            0x154 | 0x156 => (self.joy_trans >> ((o - 0x154) * 8)) as u16,
            0x158 => self.joystat as u16,
            0x200 => self.ie,
            0x202 => self.if_,
            0x208 => self.ime as u16,
            0x0B0..=0x0DF => {
                if (o - 0xB0) % 12 == 10 {
                    self.dma[((o - 0xB0) / 12) as usize].ctrl
                } else {
                    0
                }
            }
            _ => self.io16(o),
        }
    }

    // ---------------- writes ----------------

    pub fn write8(&mut self, a: u32, v: u8) {
        self.cost(a, false);
        match a >> 24 {
            2 => self.ewram[(a & 0x3FFFF) as usize] = v,
            3 => self.iwram[(a & 0x7FFF) as usize] = v,
            4 => {
                let o = a & 0x3FF;
                match o {
                    0x202 | 0x203 => self.if_ &= !((v as u16) << ((o & 1) * 8)),
                    0x301 => self.halted = true,
                    0x140 => self.io_write16(0x140, v as u16),
                    0x141 => {}
                    _ => {
                        let cur = self.io16(o & !1);
                        let n = if o & 1 != 0 { (cur & 0x00FF) | (v as u16) << 8 } else { (cur & 0xFF00) | v as u16 };
                        self.io_write16(o & !1, n);
                    }
                }
            }
            5 => {
                let o = (a & 0x3FE) as usize;
                self.pal[o] = v;
                self.pal[o + 1] = v;
            }
            6 => {
                // Byte writes to background VRAM write the byte to both halves; to OBJ VRAM
                // they are ignored.
                let o = vram_off(a) & !1;
                if o < 0x10000 {
                    self.vram[o] = v;
                    self.vram[o + 1] = v;
                }
            }
            _ => {}
        }
    }

    pub fn write16(&mut self, a: u32, v: u16) {
        self.cost(a, false);
        let a = a & !1;
        let b = v.to_le_bytes();
        let put = |m: &mut [u8], o: usize| m[o..o + 2].copy_from_slice(&b);
        match a >> 24 {
            2 => put(&mut self.ewram, (a & 0x3FFFF) as usize),
            3 => put(&mut self.iwram, (a & 0x7FFF) as usize),
            4 => self.io_write16(a & 0x3FE, v),
            5 => put(&mut self.pal, (a & 0x3FF) as usize),
            6 => {
                let o = vram_off(a);
                put(&mut self.vram, o)
            }
            7 => put(&mut self.oam, (a & 0x3FF) as usize),
            _ => {}
        }
    }

    pub fn write32(&mut self, a: u32, v: u32) {
        self.cost(a, true);
        let w = self.wait;
        let a = a & !3;
        if a >> 24 == 4 && a & 0x3FF == 0x154 {
            self.joy_trans = v;
            self.joystat |= 0x08;
        } else {
            self.write16(a, v as u16);
            self.write16(a + 2, (v >> 16) as u16);
        }
        self.wait = w;
    }

    fn io_write16(&mut self, o: u32, v: u16) {
        let raw = (o & 0x3FE) as usize;
        match o {
            0x004 => {
                let n = (v & 0xFFF8) | (self.io16(4) & 7);
                self.io[raw..raw + 2].copy_from_slice(&n.to_le_bytes());
            }
            0x006 => {}
            0x140 => self.joycnt = (self.joycnt & !(v & 7)) & !0x40 | (v & 0x40),
            0x150 | 0x152 => {}
            0x154 => self.joy_trans = (self.joy_trans & 0xFFFF_0000) | v as u32,
            0x156 => {
                self.joy_trans = (self.joy_trans & 0xFFFF) | (v as u32) << 16;
                self.joystat |= 0x08;
            }
            0x158 => self.joystat = (self.joystat & 0x0A) | (v as u8 & 0x30),
            0x200 => self.ie = v,
            0x202 => self.if_ &= !v,
            0x208 => self.ime = v & 1 != 0,
            0x300 => {
                self.io[raw] = v as u8;
                self.halted = true;
            }
            _ => {
                self.io[raw..raw + 2].copy_from_slice(&v.to_le_bytes());
                if (0x28..0x30).contains(&o) {
                    self.affine_dirty[0] = true;
                } else if (0x38..0x40).contains(&o) {
                    self.affine_dirty[1] = true;
                }
                if (0xB0..0xE0).contains(&o) && (o - 0xB0) % 12 == 10 {
                    self.dma_control(((o - 0xB0) / 12) as usize, v);
                }
            }
        }
    }

    // ---------------- DMA ----------------

    fn dma_control(&mut self, ch: usize, v: u16) {
        let old = self.dma[ch].ctrl;
        self.dma[ch].ctrl = v;
        if v & 0x8000 != 0 && old & 0x8000 == 0 {
            let base = 0xB0 + ch as u32 * 12;
            let src = self.io32(base) & if ch == 0 { 0x07FF_FFFF } else { 0x0FFF_FFFF };
            let dst = self.io32(base + 4) & if ch == 3 { 0x0FFF_FFFF } else { 0x07FF_FFFF };
            let count = self.dma_count(ch);
            let d = &mut self.dma[ch];
            d.src = src;
            d.dst = dst;
            d.count = count;
            if (v >> 12) & 3 == 0 {
                self.run_dma(ch);
            }
        }
    }

    fn dma_count(&self, ch: usize) -> u32 {
        let c = self.io16(0xB8 + ch as u32 * 12) as u32;
        match (ch, c) {
            (3, 0) => 0x10000,
            (_, 0) => 0x4000,
            (3, c) => c,
            (_, c) => c & 0x3FFF,
        }
    }

    /// Start the enabled DMAs with the given timing (1 = vblank, 2 = hblank).
    pub fn trigger_dma(&mut self, timing: u16) {
        for ch in 0..4 {
            let c = self.dma[ch].ctrl;
            if c & 0x8000 != 0 && (c >> 12) & 3 == timing {
                self.run_dma(ch);
            }
        }
    }

    fn run_dma(&mut self, ch: usize) {
        let d = self.dma[ch];
        let word = d.ctrl & 0x400 != 0;
        let unit = if word { 4 } else { 2 };
        let step = |mode: u16| -> i32 {
            match mode {
                0 | 3 => unit,
                1 => -unit,
                _ => 0,
            }
        };
        let ds = step((d.ctrl >> 5) & 3);
        let ss = step((d.ctrl >> 7) & 3);
        let (mut s, mut t) = (d.src, d.dst);
        let w = self.wait;
        for _ in 0..d.count {
            if word {
                let v = self.read32(s & !3);
                self.write32(t & !3, v);
            } else {
                let v = self.read16(s & !1);
                self.write16(t & !1, v);
            }
            s = s.wrapping_add(ss as u32);
            t = t.wrapping_add(ds as u32);
        }
        self.wait = w + d.count * 2;
        let count = self.dma_count(ch);
        let dm = &mut self.dma[ch];
        dm.src = s;
        dm.dst = t;
        let repeat = d.ctrl & 0x200 != 0 && (d.ctrl >> 12) & 3 != 0;
        if repeat {
            dm.count = count;
            if (d.ctrl >> 5) & 3 == 3 {
                self.dma[ch].dst = self.io32(0xB4 + ch as u32 * 12) & 0x0FFF_FFFF;
            }
        } else {
            let c = d.ctrl & !0x8000;
            self.dma[ch].ctrl = c;
            let o = 0xBA + ch * 12;
            self.io[o..o + 2].copy_from_slice(&c.to_le_bytes());
        }
        if d.ctrl & 0x4000 != 0 {
            self.raise(1 << (8 + ch));
        }
    }

    pub fn snap(&mut self, s: &mut snap::Snap) {
        s.section("gba-bus");
        snap::fields!(s, self; ewram, iwram, pal, vram, oam, io, keys, ie, if_, ime, halted, disp_flags, vcount, joycnt, joystat, joy_recv, joy_trans, affine_dirty);
        for d in &mut self.dma {
            snap::fields!(s, d; src, dst, count, ctrl);
        }
    }
}
