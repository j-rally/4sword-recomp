//! Vertex loader: raw GX vertex stream -> decoded attributes.

use hw::gx::{AttrFmt, CpState, VtxFmt};

#[derive(Clone, Copy, Default, Debug)]
pub struct InVertex {
    pub pnmtx: u8,
    pub texmtx: [u8; 8],
    pub pos: [f32; 3],
    pub nrm: [[f32; 3]; 3],
    pub col: [[u8; 4]; 2],
    pub tex: [[f32; 2]; 8],
    pub has_nrm: bool,
}

struct Reader<'a> {
    b: &'a [u8],
    p: usize,
}
impl<'a> Reader<'a> {
    fn u8(&mut self) -> u8 {
        let v = *self.b.get(self.p).unwrap_or(&0);
        self.p += 1;
        v
    }
    fn u16(&mut self) -> u16 {
        let v = u16::from_be_bytes([*self.b.get(self.p).unwrap_or(&0), *self.b.get(self.p + 1).unwrap_or(&0)]);
        self.p += 2;
        v
    }
    fn u32(&mut self) -> u32 {
        ((self.u16() as u32) << 16) | self.u16() as u32
    }
}

fn read_comp(r: &mut Reader, fmt: u8, scale: f32) -> f32 {
    match fmt {
        0 => r.u8() as f32 * scale,
        1 => r.u8() as i8 as f32 * scale,
        2 => r.u16() as f32 * scale,
        3 => r.u16() as i16 as f32 * scale,
        _ => f32::from_bits(r.u32()),
    }
}

fn read_color(r: &mut Reader, fmt: u8) -> [u8; 4] {
    let e5 = |v: u32| ((v << 3) | (v >> 2)) as u8;
    let e6 = |v: u32| ((v << 2) | (v >> 4)) as u8;
    let e4 = |v: u32| ((v << 4) | v) as u8;
    match fmt {
        0 => {
            let v = r.u16() as u32;
            [e5(v >> 11), e6((v >> 5) & 63), e5(v & 31), 255]
        }
        1 => [r.u8(), r.u8(), r.u8(), 255],
        2 => {
            let c = [r.u8(), r.u8(), r.u8(), 255];
            r.u8();
            c
        }
        3 => {
            let v = r.u16() as u32;
            [e4(v >> 12), e4((v >> 8) & 15), e4((v >> 4) & 15), e4(v & 15)]
        }
        4 => {
            let v = ((r.u8() as u32) << 16) | ((r.u8() as u32) << 8) | r.u8() as u32;
            [e6(v >> 18), e6((v >> 12) & 63), e6((v >> 6) & 63), e6(v & 63)]
        }
        _ => [r.u8(), r.u8(), r.u8(), r.u8()],
    }
}

/// Reader positioned at an indexed array element in RAM.
fn array_reader<'a>(ram: &'a [u8], cp: &CpState, attr: usize, idx: u32) -> Reader<'a> {
    let base = (cp.array_base(attr) & 0x01FF_FFFF) as usize;
    let stride = cp.array_stride(attr) as usize & 0xFF;
    let p = base + idx as usize * stride;
    Reader { b: ram, p: p.min(ram.len()) }
}

fn index(r: &mut Reader, mode: u8) -> u32 {
    if mode == 2 { r.u8() as u32 } else { r.u16() as u32 }
}

pub fn decode(ram: &[u8], cp: &CpState, fmt: &VtxFmt, data: &[u8], count: usize, out: &mut Vec<InVertex>) {
    let vsize = fmt.size();
    let mi_a = cp.regs[0x30];
    let mi_b = cp.regs[0x40];
    let def_pn = (mi_a & 63) as u8;
    let def_tex = [
        ((mi_a >> 6) & 63) as u8,
        ((mi_a >> 12) & 63) as u8,
        ((mi_a >> 18) & 63) as u8,
        ((mi_a >> 24) & 63) as u8,
        (mi_b & 63) as u8,
        ((mi_b >> 6) & 63) as u8,
        ((mi_b >> 12) & 63) as u8,
        ((mi_b >> 18) & 63) as u8,
    ];
    let pscale = 1.0 / (1u32 << fmt.pos.shift) as f32;
    let nscale = match fmt.nrm.fmt {
        1 => 1.0 / 64.0,
        3 => 1.0 / 16384.0,
        0 => 1.0 / 128.0,
        2 => 1.0 / 32768.0,
        _ => 1.0,
    };
    for v in 0..count {
        let mut r = Reader { b: data, p: v * vsize };
        let mut iv = InVertex { pnmtx: def_pn, texmtx: def_tex, col: [[255; 4]; 2], ..Default::default() };
        if fmt.pnmtx {
            iv.pnmtx = r.u8() & 63;
        }
        for k in 0..8 {
            if fmt.texmtx[k] {
                iv.texmtx[k] = r.u8() & 63;
            }
        }
        // Position
        let pc = if fmt.pos.cnt == 1 { 3 } else { 2 };
        let mut read_pos = |rr: &mut Reader| {
            for k in 0..pc {
                iv.pos[k] = read_comp(rr, fmt.pos.fmt, pscale);
            }
        };
        match fmt.pos.mode {
            0 => {}
            1 => read_pos(&mut r),
            m => {
                let i = index(&mut r, m);
                let mut ar = array_reader(ram, cp, 0, i);
                read_pos(&mut ar);
            }
        }
        // Normal(s)
        if fmt.nrm.mode != 0 {
            iv.has_nrm = true;
            let n = if fmt.nrm.cnt == 1 { 3 } else { 1 };
            let csize = hw::gx::comp_size(fmt.nrm.fmt);
            match fmt.nrm.mode {
                1 => {
                    for k in 0..n {
                        for c in 0..3 {
                            iv.nrm[k][c] = read_comp(&mut r, fmt.nrm.fmt, nscale);
                        }
                    }
                }
                m => {
                    if n == 3 && fmt.nrm_index3 {
                        for k in 0..3 {
                            let i = index(&mut r, m);
                            let mut ar = array_reader(ram, cp, 1, i);
                            for c in 0..3 {
                                iv.nrm[k][c] = read_comp(&mut ar, fmt.nrm.fmt, nscale);
                            }
                        }
                    } else {
                        let i = index(&mut r, m);
                        let mut ar = array_reader(ram, cp, 1, i);
                        for k in 0..n {
                            for c in 0..3 {
                                iv.nrm[k][c] = read_comp(&mut ar, fmt.nrm.fmt, nscale);
                            }
                        }
                        let _ = csize;
                    }
                }
            }
        }
        // Colors
        for k in 0..2 {
            let a: AttrFmt = fmt.col[k];
            match a.mode {
                0 => {}
                1 => iv.col[k] = read_color(&mut r, a.fmt),
                m => {
                    let i = index(&mut r, m);
                    let mut ar = array_reader(ram, cp, 2 + k, i);
                    iv.col[k] = read_color(&mut ar, a.fmt);
                }
            }
        }
        // Texture coordinates
        for k in 0..8 {
            let a = fmt.tex[k];
            if a.mode == 0 {
                continue;
            }
            let sc = 1.0 / (1u32 << a.shift) as f32;
            let n = if a.cnt == 1 { 2 } else { 1 };
            let mut read_tc = |rr: &mut Reader| {
                for c in 0..n {
                    iv.tex[k][c] = read_comp(rr, a.fmt, sc);
                }
            };
            match a.mode {
                1 => read_tc(&mut r),
                m => {
                    let i = index(&mut r, m);
                    let mut ar = array_reader(ram, cp, 4 + k, i);
                    read_tc(&mut ar);
                }
            }
        }
        out.push(iv);
    }
}
