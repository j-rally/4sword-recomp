//! GX command processor (CP), pixel engine (PE) registers and the FIFO command parser.
//!
//! Commands are parsed as soon as they are complete and handed to a `GpuBackend` (the renderer).
//! The parser tracks the CP vertex-format registers because primitive sizes depend on them.

use cpu::Cpu;

/// What the renderer implements.
pub trait GpuBackend {
    fn load_cp(&mut self, reg: u8, val: u32);
    fn load_xf(&mut self, addr: u16, data: &[u32]);
    /// Indexed XF load: `array` 0..3 (A..D, i.e. pos mtx, nrm mtx, tex mtx, light).
    fn load_xf_indexed(&mut self, ram: &[u8], array: u32, index: u16, addr: u16, count: u16, base: u32, stride: u32) {
        let mut data = Vec::with_capacity(count as usize);
        let start = base.wrapping_add(index as u32 * stride) & 0x01FF_FFFF;
        for k in 0..count as u32 {
            let a = (start + 4 * k) as usize;
            if a + 4 <= ram.len() {
                data.push(u32::from_be_bytes([ram[a], ram[a + 1], ram[a + 2], ram[a + 3]]));
            }
        }
        let _ = array;
        self.load_xf(addr, &data);
    }
    fn load_bp(&mut self, ram: &mut [u8], reg: u8, val: u32);
    /// A primitive: `prim` = opcode & 0xF8, `vat` = opcode & 7, raw vertex bytes.
    fn draw(&mut self, ram: &[u8], cp: &CpState, prim: u8, vat: u8, count: u16, data: &[u8]);
    fn invalidate_vertex_cache(&mut self) {}
    /// Save or load renderer state that came from the guest (registers, texture memory).
    fn snap(&mut self, _s: &mut snap::Snap) {}
}

pub struct NullGpu;
impl GpuBackend for NullGpu {
    fn load_cp(&mut self, _reg: u8, _val: u32) {}
    fn load_xf(&mut self, _addr: u16, _data: &[u32]) {}
    fn load_bp(&mut self, _ram: &mut [u8], _reg: u8, _val: u32) {}
    fn draw(&mut self, _ram: &[u8], _cp: &CpState, _prim: u8, _vat: u8, _count: u16, _data: &[u8]) {}
}

/// CP register file as loaded by LOAD_CP_REG (vertex descriptor, attribute formats, arrays).
#[derive(Clone)]
pub struct CpState {
    pub regs: [u32; 256],
}

impl CpState {
    pub fn vcd_lo(&self) -> u32 {
        self.regs[0x50]
    }
    pub fn vcd_hi(&self) -> u32 {
        self.regs[0x60]
    }
    pub fn vat(&self, n: usize) -> (u32, u32, u32) {
        (self.regs[0x70 + n], self.regs[0x80 + n], self.regs[0x90 + n])
    }
    pub fn array_base(&self, attr: usize) -> u32 {
        self.regs[0xA0 + attr]
    }
    pub fn array_stride(&self, attr: usize) -> u32 {
        self.regs[0xB0 + attr]
    }
}

/// Decoded vertex attribute layout for one VAT entry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct AttrFmt {
    /// 0 none, 1 direct, 2 index8, 3 index16
    pub mode: u8,
    /// component format (0 u8, 1 s8, 2 u16, 3 s16, 4 f32) or color format (0..5)
    pub fmt: u8,
    /// component count flag as in the VAT (meaning depends on attribute)
    pub cnt: u8,
    pub shift: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct VtxFmt {
    pub pnmtx: bool,
    pub texmtx: [bool; 8],
    pub pos: AttrFmt,
    pub nrm: AttrFmt,
    pub nrm_index3: bool,
    pub col: [AttrFmt; 2],
    pub tex: [AttrFmt; 8],
    pub byte_dequant: bool,
}

pub fn comp_size(fmt: u8) -> usize {
    match fmt {
        0 | 1 => 1,
        2 | 3 => 2,
        _ => 4,
    }
}
pub fn color_size(fmt: u8) -> usize {
    match fmt {
        0 | 3 => 2,
        1 | 4 => 3,
        _ => 4,
    }
}

impl VtxFmt {
    pub fn decode(cp: &CpState, vat: usize) -> VtxFmt {
        let lo = cp.vcd_lo();
        let hi = cp.vcd_hi();
        let (a, b, c) = cp.vat(vat);
        let mut f = VtxFmt::default();
        f.pnmtx = lo & 1 != 0;
        for k in 0..8 {
            f.texmtx[k] = lo & (2 << k) != 0;
        }
        f.pos = AttrFmt { mode: ((lo >> 9) & 3) as u8, cnt: (a & 1) as u8, fmt: ((a >> 1) & 7) as u8, shift: ((a >> 4) & 31) as u8 };
        f.nrm = AttrFmt { mode: ((lo >> 11) & 3) as u8, cnt: ((a >> 9) & 1) as u8, fmt: ((a >> 10) & 7) as u8, shift: 0 };
        f.col[0] = AttrFmt { mode: ((lo >> 13) & 3) as u8, cnt: ((a >> 13) & 1) as u8, fmt: ((a >> 14) & 7) as u8, shift: 0 };
        f.col[1] = AttrFmt { mode: ((lo >> 15) & 3) as u8, cnt: ((a >> 17) & 1) as u8, fmt: ((a >> 18) & 7) as u8, shift: 0 };
        let tex_cnt_fmt_shift: [(u32, u32, u32); 8] = [
            ((a >> 21) & 1, (a >> 22) & 7, (a >> 25) & 31),
            (b & 1, (b >> 1) & 7, (b >> 4) & 31),
            ((b >> 9) & 1, (b >> 10) & 7, (b >> 13) & 31),
            ((b >> 18) & 1, (b >> 19) & 7, (b >> 22) & 31),
            ((b >> 27) & 1, (b >> 28) & 7, c & 31),
            ((c >> 5) & 1, (c >> 6) & 7, (c >> 9) & 31),
            ((c >> 14) & 1, (c >> 15) & 7, (c >> 18) & 31),
            ((c >> 23) & 1, (c >> 24) & 7, (c >> 27) & 31),
        ];
        for k in 0..8 {
            let (cn, fm, sh) = tex_cnt_fmt_shift[k];
            f.tex[k] = AttrFmt { mode: ((hi >> (2 * k)) & 3) as u8, cnt: cn as u8, fmt: fm as u8, shift: sh as u8 };
        }
        f.byte_dequant = a & (1 << 30) != 0;
        f.nrm_index3 = a & (1 << 31) != 0;
        f
    }

    /// Size in bytes of one vertex in the command stream.
    pub fn size(&self) -> usize {
        let mut s = self.pnmtx as usize + self.texmtx.iter().filter(|&&t| t).count();
        let idx = |m: u8| if m == 2 { 1 } else { 2 };
        // position
        match self.pos.mode {
            0 => {}
            1 => s += comp_size(self.pos.fmt) * if self.pos.cnt == 1 { 3 } else { 2 },
            m => s += idx(m),
        }
        // normal
        let ncomp = if self.nrm.cnt == 1 { 9 } else { 3 };
        match self.nrm.mode {
            0 => {}
            1 => s += comp_size(self.nrm.fmt) * ncomp,
            m => s += idx(m) * if self.nrm.cnt == 1 && self.nrm_index3 { 3 } else { 1 },
        }
        for c in &self.col {
            match c.mode {
                0 => {}
                1 => s += color_size(c.fmt),
                m => s += idx(m),
            }
        }
        for t in &self.tex {
            match t.mode {
                0 => {}
                1 => s += comp_size(t.fmt) * if t.cnt == 1 { 2 } else { 1 },
                m => s += idx(m),
            }
        }
        s
    }
}

pub struct Gx {
    pub cp: CpState,
    pub backend: Box<dyn GpuBackend>,
    buf: Vec<u8>,
    rd: usize,
    /// Bytes the pending (incomplete) FIFO command needs before it can be parsed.
    need: usize,
    // CP MMIO registers (16-bit)
    cp_mmio: [u16; 0x40],
    // PE
    pe_ctrl: u16,
    pe_token: u16,
    pe_regs: [u16; 0x10],
    pub irq_changed: bool,
    pub stats: GxStats,
}

#[derive(Default, Debug, Clone)]
pub struct GxStats {
    pub draws: u64,
    pub vertices: u64,
    pub bp_writes: u64,
    pub xf_writes: u64,
    pub display_lists: u64,
    pub unknown_ops: u64,
    pub finishes: u64,
}

impl Gx {
    pub fn new() -> Gx {
        Gx {
            cp: CpState { regs: [0; 256] },
            backend: Box::new(NullGpu),
            buf: Vec::with_capacity(1 << 20),
            rd: 0,
            need: 0,
            cp_mmio: [0; 0x40],
            pe_ctrl: 0,
            pe_token: 0,
            pe_regs: [0; 0x10],
            irq_changed: false,
            stats: GxStats::default(),
        }
    }

    pub fn pe_irq(&self) -> (bool, bool) {
        (self.pe_ctrl & 4 != 0 && self.pe_ctrl & 1 != 0, self.pe_ctrl & 8 != 0 && self.pe_ctrl & 2 != 0)
    }
    pub fn cp_irq(&self) -> bool {
        false
    }

    pub fn cp_read(&mut self, _c: &mut Cpu, off: u32) -> u16 {
        let o = ((off & 0x7F) >> 1) as usize;
        match o {
            // Status: GP read idle + command idle; never over/underflow (FIFO is drained synchronously).
            0x00 => 0x000C,
            // Read pointer always equals write pointer; distance 0.
            0x18 => self.cp_mmio[0x1A],
            0x19 => self.cp_mmio[0x1B],
            0x1C => self.cp_mmio[0x1A],
            0x1D => self.cp_mmio[0x1B],
            0x18..=0x1B if false => 0,
            _ => self.cp_mmio[o],
        }
    }
    pub fn cp_write(&mut self, _c: &mut Cpu, off: u32, v: u16, _size: u32, _pi_wptr: u32) {
        let o = ((off & 0x7F) >> 1) as usize;
        self.cp_mmio[o] = v;
    }
    pub fn pe_read(&mut self, off: u32) -> u16 {
        match off & 0xFF {
            0x0A => self.pe_ctrl,
            0x0E => self.pe_token,
            o => self.pe_regs[((o >> 1) & 0xF) as usize],
        }
    }
    pub fn pe_write(&mut self, off: u32, v: u16) {
        match off & 0xFF {
            0x0A => {
                let clear = v & 0xC;
                self.pe_ctrl = (v & 3) | (self.pe_ctrl & 0xC & !clear);
                self.irq_changed = true;
            }
            o => self.pe_regs[((o >> 1) & 0xF) as usize] = v,
        }
    }

    /// Bytes arriving through the gather pipe.
    pub fn fifo_bytes(&mut self, c: &mut Cpu, data: &[u8]) {
        match data.len() {
            4 => self.buf.extend_from_slice(&<[u8; 4]>::try_from(data).unwrap()),
            1 => self.buf.push(data[0]),
            _ => self.buf.extend_from_slice(data),
        }
        if self.buf.len() - self.rd < self.need {
            return;
        }
        self.need = 0;
        let mut rd = self.rd;
        let buf = std::mem::take(&mut self.buf);
        loop {
            match self.parse_one(c, &buf[rd..], 0) {
                Some(n) => rd += n,
                None => break,
            }
        }
        self.buf = buf;
        if rd == self.buf.len() {
            self.buf.clear();
            self.rd = 0;
        } else if rd > 1 << 16 {
            self.buf.drain(..rd);
            self.rd = 0;
        } else {
            self.rd = rd;
        }
    }

    /// Parse one command from `b`. Returns bytes consumed, or None if incomplete.
    fn parse_one(&mut self, c: &mut Cpu, b: &[u8], depth: u32) -> Option<usize> {
        let op = *b.first()?;
        let be32 = |o: usize| u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        match op {
            0x00 => Some(1),
            0x08 => {
                if b.len() < 6 {
                    return None;
                }
                let reg = b[1];
                let v = be32(2);
                self.cp.regs[reg as usize] = v;
                self.backend.load_cp(reg, v);
                Some(6)
            }
            0x10 => {
                if b.len() < 5 {
                    return None;
                }
                let h = be32(1);
                let n = ((h >> 16) & 0xF_FFFF) as usize + 1;
                if b.len() < 5 + 4 * n {
                    return None;
                }
                let data: Vec<u32> = (0..n).map(|k| be32(5 + 4 * k)).collect();
                self.stats.xf_writes += 1;
                self.backend.load_xf(h as u16, &data);
                Some(5 + 4 * n)
            }
            0x20 | 0x28 | 0x30 | 0x38 => {
                if b.len() < 5 {
                    return None;
                }
                let v = be32(1);
                let array = ((op - 0x20) >> 3) as u32;
                let index = (v >> 16) as u16;
                let count = (((v >> 12) & 0xF) + 1) as u16;
                let addr = (v & 0xFFF) as u16;
                let base = self.cp.array_base(12 + array as usize);
                let stride = self.cp.array_stride(12 + array as usize);
                self.backend.load_xf_indexed(&c.ram[..cpu::RAM_SIZE], array, index, addr, count, base, stride);
                Some(5)
            }
            0x40 => {
                if b.len() < 9 {
                    return None;
                }
                let addr = be32(1) & 0x01FF_FFFF;
                let size = be32(5) as usize;
                self.stats.display_lists += 1;
                if depth == 0 {
                    let end = (addr as usize + size).min(cpu::RAM_SIZE);
                    let dl: Vec<u8> = c.ram[addr as usize..end].to_vec();
                    let mut p = 0;
                    while p < dl.len() {
                        match self.parse_one(c, &dl[p..], depth + 1) {
                            Some(n) => p += n,
                            None => break,
                        }
                    }
                }
                Some(9)
            }
            0x44 => Some(1),
            0x48 => {
                self.backend.invalidate_vertex_cache();
                Some(1)
            }
            0x61 => {
                if b.len() < 5 {
                    return None;
                }
                let v = be32(1);
                let reg = (v >> 24) as u8;
                let val = v & 0x00FF_FFFF;
                self.stats.bp_writes += 1;
                self.bp_side_effects(reg, val);
                self.backend.load_bp(&mut c.ram[..cpu::RAM_SIZE], reg, val);
                Some(5)
            }
            0x80..=0xBF => {
                if b.len() < 3 {
                    return None;
                }
                let count = u16::from_be_bytes([b[1], b[2]]);
                let vat = (op & 7) as usize;
                let vsize = VtxFmt::decode(&self.cp, vat).size();
                let total = 3 + vsize * count as usize;
                if b.len() < total {
                    if depth == 0 {
                        // Don't re-parse this command until all of its vertex data has arrived.
                        self.need = total;
                    }
                    return None;
                }
                self.stats.draws += 1;
                self.stats.vertices += count as u64;
                self.backend.draw(&c.ram[..cpu::RAM_SIZE], &self.cp, op & 0xF8, vat as u8, count, &b[3..total]);
                Some(total)
            }
            _ => {
                self.stats.unknown_ops += 1;
                if self.stats.unknown_ops < 16 {
                    eprintln!("[gx] unknown FIFO opcode {:02X}", op);
                }
                Some(1)
            }
        }
    }

    fn bp_side_effects(&mut self, reg: u8, val: u32) {
        match reg {
            0x45 => {
                // PE_DONE (draw done): finish interrupt.
                self.pe_ctrl |= 8;
                self.stats.finishes += 1;
                self.irq_changed = true;
            }
            0x47 => {
                self.pe_token = val as u16;
                self.pe_ctrl |= 4;
                self.irq_changed = true;
            }
            0x48 => {
                self.pe_token = val as u16;
            }
            _ => {}
        }
    }
}

impl Default for Gx {
    fn default() -> Self {
        Self::new()
    }
}

impl Gx {
    /// FIFO parser and CP/PE registers. The backend (renderer) state is snapped separately.
    pub fn snap(&mut self, s: &mut snap::Snap) {
        s.section("gx");
        s.field(&mut self.cp.regs);
        snap::fields!(s, self; buf, rd, need, cp_mmio, pe_ctrl, pe_token, pe_regs, irq_changed);
    }
}
