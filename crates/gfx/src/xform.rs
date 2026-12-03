//! Transform unit (XF): vertex transform, lighting and texture-coordinate generation on the CPU.

use crate::vertex::InVertex;
use bytemuck::{Pod, Zeroable};

/// One vertex as handed to the GPU: clip position, two colour channels (0..255), 8 texcoords.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Debug, Default)]
pub struct OutVertex {
    pub pos: [f32; 4],
    pub col0: [f32; 4],
    pub col1: [f32; 4],
    pub tex: [[f32; 4]; 8],
}

pub struct Xf {
    pub mem: Box<[u32; 0x800]>,  // 0x0000..0x0800
    pub regs: Box<[u32; 0x100]>, // 0x1000..0x1100
}

impl Default for Xf {
    fn default() -> Self {
        Self::new()
    }
}

#[inline]
fn f(v: u32) -> f32 {
    f32::from_bits(v)
}
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn normalize(v: [f32; 3]) -> [f32; 3] {
    let l = dot3(v, v).sqrt();
    if l > 0.0 {
        [v[0] / l, v[1] / l, v[2] / l]
    } else {
        v
    }
}
fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn rgba(v: u32) -> [f32; 4] {
    [(v >> 24) as f32, ((v >> 16) & 255) as f32, ((v >> 8) & 255) as f32, (v & 255) as f32]
}

/// EFB-space information needed to place vertices.
pub struct ScreenSetup {
    /// Scissor offset (BP 0x59) in pixels, already doubled.
    pub off_x: f32,
    pub off_y: f32,
    /// Widescreen: native pixels the field (world) draws move left by, so the wider view stays
    /// on the area's map instead of showing what lies beyond its edge.
    pub pan: f32,
}

impl Xf {
    pub fn new() -> Xf {
        Xf { mem: Box::new([0; 0x800]), regs: Box::new([0; 0x100]) }
    }

    pub fn write(&mut self, addr: u16, data: &[u32]) {
        for (k, &v) in data.iter().enumerate() {
            let a = addr as usize + k;
            if a < 0x800 {
                self.mem[a] = v;
            } else if (0x1000..0x1100).contains(&a) {
                self.regs[a - 0x1000] = v;
            }
        }
    }

    pub(crate) fn reg(&self, a: usize) -> u32 {
        self.regs[(a - 0x1000) & 0xFF]
    }
    pub(crate) fn regf(&self, a: usize) -> f32 {
        f(self.reg(a))
    }

    fn row(&self, word: usize) -> [f32; 4] {
        let w = word & 0x7FF;
        [f(self.mem[w]), f(self.mem[(w + 1) & 0x7FF]), f(self.mem[(w + 2) & 0x7FF]), f(self.mem[(w + 3) & 0x7FF])]
    }
    fn mul34(&self, base: usize, v: [f32; 4]) -> [f32; 3] {
        let r0 = self.row(base);
        let r1 = self.row(base + 4);
        let r2 = self.row(base + 8);
        [
            r0[0] * v[0] + r0[1] * v[1] + r0[2] * v[2] + r0[3] * v[3],
            r1[0] * v[0] + r1[1] * v[1] + r1[2] * v[2] + r1[3] * v[3],
            r2[0] * v[0] + r2[1] * v[1] + r2[2] * v[2] + r2[3] * v[3],
        ]
    }
    fn mul_nrm(&self, idx: u8, n: [f32; 3]) -> [f32; 3] {
        let base = 0x400 + (idx as usize & 31) * 3;
        let m = |i: usize| f(self.mem[(base + i) & 0x7FF]);
        [
            m(0) * n[0] + m(1) * n[1] + m(2) * n[2],
            m(3) * n[0] + m(4) * n[1] + m(5) * n[2],
            m(6) * n[0] + m(7) * n[1] + m(8) * n[2],
        ]
    }

    pub fn num_colors(&self) -> u32 {
        self.reg(0x1009) & 3
    }
    pub fn num_texgens(&self) -> u32 {
        (self.reg(0x103F) & 15).min(8)
    }

    /// Transform a batch of vertices into clip space for an EFB of 640x528. Returns the draw's
    /// horizontal extent in native pixels when it is a field (world) draw.
    pub fn transform(&self, verts: &[InVertex], scr: &ScreenSetup, out: &mut Vec<OutVertex>) -> Option<(f32, f32)> {
        // Projection
        let p: [f32; 6] = std::array::from_fn(|i| self.regf(0x1020 + i));
        let ortho = self.reg(0x1026) != 0;
        let (vw, vh, zr, vx, vy, fz) = (
            self.regf(0x101A),
            self.regf(0x101B),
            self.regf(0x101C),
            self.regf(0x101D),
            self.regf(0x101E),
            self.regf(0x101F),
        );
        let ncol = self.num_colors();
        let ntex = self.num_texgens();
        let dual = self.reg(0x1012) & 1 != 0;
        // Widescreen: native x maps into a target `pad` pixels wider on each side.
        let pad = crate::wide_pad() as f32;
        let half_w = crate::efb_w_total() as f32 / 2.0;
        // The field is drawn with a centred orthographic projection; the HUD, menus and
        // full-screen effects with one of the screen's own size (2/608 wide, from the corner).
        let world = ortho && p[1] == 0.0 && p[3] == 0.0 && (p[0] - 2.0 / crate::SCREEN_W as f32).abs() > 1e-5;
        let shift = if world { pad - scr.pan } else { pad };
        let first = out.len();
        let (mut min_sx, mut max_sx) = (f32::MAX, f32::MIN);
        for v in verts {
            let base = v.pnmtx as usize * 4;
            let pe = self.mul34(base, [v.pos[0], v.pos[1], v.pos[2], 1.0]);
            let (cx, cy, cz, cw) = if ortho {
                (p[0] * pe[0] + p[1], p[2] * pe[1] + p[3], p[4] * pe[2] + p[5], 1.0)
            } else {
                (p[0] * pe[0] + p[1] * pe[2], p[2] * pe[1] + p[3] * pe[2], p[4] * pe[2] + p[5], -pe[2])
            };
            // Viewport to EFB pixels, then to wgpu NDC.
            let iw = if cw != 0.0 { 1.0 / cw } else { 1.0 };
            let sx = vx + cx * iw * vw - scr.off_x;
            let sy = vy + cy * iw * vh - scr.off_y;
            let depth = (fz + zr * cz * iw) / 16_777_216.0;
            min_sx = min_sx.min(sx);
            max_sx = max_sx.max(sx);
            let nx = (sx + shift) / half_w - 1.0;
            let ny = 1.0 - sy / 264.0;
            let mut o = OutVertex { pos: [nx * cw, ny * cw, depth * cw, cw], ..Default::default() };

            // Normals in eye space.
            let n0 = if v.has_nrm { normalize(self.mul_nrm(v.pnmtx, v.nrm[0])) } else { [0.0, 0.0, 1.0] };
            // Colour channels.
            for ch in 0..2usize {
                let c = if (ch as u32) < ncol.max(1) { self.light_channel(ch, v, pe, n0) } else { [0.0; 4] };
                if ch == 0 {
                    o.col0 = c;
                } else {
                    o.col1 = c;
                }
            }
            // Texture coordinates.
            for t in 0..ntex as usize {
                o.tex[t] = self.texgen(t, v, pe, n0, dual);
            }
            out.push(o);
        }
        // A 2D draw spanning the whole original screen width (fades, full-screen effects,
        // redraws of EFB copies) is stretched to the full widescreen width.
        let sw = crate::SCREEN_W as f32;
        if pad > 0.0 && ortho && min_sx.abs() <= 2.0 && max_sx >= sw - 2.0 && max_sx <= 642.0 {
            for o in &mut out[first..] {
                let sx = (o.pos[0] / o.pos[3] + 1.0) * half_w - shift;
                o.pos[0] = (sx / (sw / 2.0) - 1.0) * o.pos[3];
            }
        }
        (world && !verts.is_empty()).then_some((min_sx, max_sx))
    }

    fn light_channel(&self, ch: usize, v: &InVertex, pos: [f32; 3], nrm: [f32; 3]) -> [f32; 4] {
        let cctl = self.reg(0x100E + ch);
        let actl = self.reg(0x1010 + ch);
        let vc = v.col[ch];
        let vcol = [vc[0] as f32, vc[1] as f32, vc[2] as f32, vc[3] as f32];
        let matreg = rgba(self.reg(0x100C + ch));
        let ambreg = rgba(self.reg(0x100A + ch));
        let mut out = [0.0f32; 4];
        // colour (rgb)
        {
            let mat = if cctl & 1 != 0 { vcol } else { matreg };
            if cctl & 2 != 0 {
                let amb = if cctl & 0x40 != 0 { vcol } else { ambreg };
                let mut acc = [amb[0], amb[1], amb[2]];
                let mask = ((cctl >> 2) & 15) | (((cctl >> 11) & 15) << 4);
                for l in 0..8 {
                    if mask & (1 << l) != 0 {
                        let (c, s) = self.light(l, pos, nrm, cctl);
                        for k in 0..3 {
                            acc[k] += c[k] * s;
                        }
                    }
                }
                for k in 0..3 {
                    let a = acc[k].clamp(0.0, 255.0).round() as i32;
                    out[k] = ((mat[k] as i32 * (a + (a >> 7))) >> 8) as f32;
                }
            } else {
                out[0] = mat[0];
                out[1] = mat[1];
                out[2] = mat[2];
            }
        }
        // alpha
        {
            let mat = if actl & 1 != 0 { vcol[3] } else { matreg[3] };
            if actl & 2 != 0 {
                let amb = if actl & 0x40 != 0 { vcol[3] } else { ambreg[3] };
                let mut acc = amb;
                let mask = ((actl >> 2) & 15) | (((actl >> 11) & 15) << 4);
                for l in 0..8 {
                    if mask & (1 << l) != 0 {
                        let (c, s) = self.light(l, pos, nrm, actl);
                        acc += c[3] * s;
                    }
                }
                let a = acc.clamp(0.0, 255.0).round() as i32;
                out[3] = ((mat as i32 * (a + (a >> 7))) >> 8) as f32;
            } else {
                out[3] = mat;
            }
        }
        out
    }

    /// Light `l` contribution: (light colour 0..255, scale).
    fn light(&self, l: usize, pos: [f32; 3], nrm: [f32; 3], ctl: u32) -> ([f32; 4], f32) {
        let b = 0x600 + (l & 7) * 0x10;
        let color = rgba(self.mem[b + 3]);
        let cosatt = [f(self.mem[b + 4]), f(self.mem[b + 5]), f(self.mem[b + 6])];
        let distatt = [f(self.mem[b + 7]), f(self.mem[b + 8]), f(self.mem[b + 9])];
        let lpos = [f(self.mem[b + 10]), f(self.mem[b + 11]), f(self.mem[b + 12])];
        let ldir_reg = [f(self.mem[b + 13]), f(self.mem[b + 14]), f(self.mem[b + 15])];
        let diffuse = (ctl >> 7) & 3;
        let attn_fn = (ctl >> 9) & 3;
        let mut ldir = sub3(lpos, pos);
        let mut attn = 1.0f32;
        match attn_fn {
            1 => {
                // specular
                ldir = normalize(ldir);
                let a = if dot3(ldir, nrm) >= 0.0 { dot3(ldir_reg, nrm).max(0.0) } else { 0.0 };
                let da = if diffuse == 0 { normalize(distatt) } else { distatt };
                let num = (cosatt[0] + cosatt[1] * a + cosatt[2] * a * a).max(0.0);
                let den = da[0] + da[1] * a + da[2] * a * a;
                attn = if den != 0.0 { num / den } else { 0.0 };
            }
            3 => {
                // spot
                let d2 = dot3(ldir, ldir);
                let d = d2.sqrt();
                if d > 0.0 {
                    ldir = [ldir[0] / d, ldir[1] / d, ldir[2] / d];
                }
                let a = dot3(ldir, ldir_reg).max(0.0);
                let num = (cosatt[0] + cosatt[1] * a + cosatt[2] * a * a).max(0.0);
                let den = distatt[0] + distatt[1] * d + distatt[2] * d2;
                attn = if den != 0.0 { num / den } else { 0.0 };
            }
            _ => {
                ldir = normalize(ldir);
            }
        }
        let dif = match diffuse {
            0 => 1.0,
            1 => dot3(ldir, nrm),
            _ => dot3(ldir, nrm).max(0.0),
        };
        (color, attn * dif)
    }

    fn texgen(&self, t: usize, v: &InVertex, pos: [f32; 3], nrm: [f32; 3], dual: bool) -> [f32; 4] {
        let cfg = self.reg(0x1040 + t);
        let stq = cfg & 2 != 0;
        let abc1 = cfg & 4 != 0;
        let ty = (cfg >> 4) & 7;
        let row = (cfg >> 7) & 31;
        let src: [f32; 4] = match row {
            0 => [v.pos[0], v.pos[1], v.pos[2], 1.0],
            1 => [v.nrm[0][0], v.nrm[0][1], v.nrm[0][2], 1.0],
            2 => [v.col[0][0] as f32 / 255.0, v.col[0][1] as f32 / 255.0, 1.0, 1.0],
            3 => [v.nrm[1][0], v.nrm[1][1], v.nrm[1][2], 1.0],
            4 => [v.nrm[2][0], v.nrm[2][1], v.nrm[2][2], 1.0],
            r @ 5..=12 => {
                let tc = v.tex[(r - 5) as usize];
                [tc[0], tc[1], 1.0, 1.0]
            }
            _ => [0.0, 0.0, 1.0, 1.0],
        };
        let mut src = src;
        if !abc1 {
            src[2] = 1.0;
        }
        let _ = (pos, nrm);
        let mut c: [f32; 3] = match ty {
            0 => {
                let base = v.texmtx[t] as usize * 4;
                let r0 = self.row(base);
                let r1 = self.row(base + 4);
                let s = r0[0] * src[0] + r0[1] * src[1] + r0[2] * src[2] + r0[3] * src[3];
                let tt = r1[0] * src[0] + r1[1] * src[1] + r1[2] * src[2] + r1[3] * src[3];
                let q = if stq {
                    let r2 = self.row(base + 8);
                    r2[0] * src[0] + r2[1] * src[1] + r2[2] * src[2] + r2[3] * src[3]
                } else {
                    1.0
                };
                [s, tt, q]
            }
            1 => {
                // Emboss: source texcoord (light offset approximated as none).
                let srcgen = ((cfg >> 12) & 7) as usize;
                let tc = if srcgen < t { [0.0, 0.0] } else { v.tex[srcgen.min(7)] };
                [tc[0], tc[1], 1.0]
            }
            2 => [v.col[0][0] as f32 / 255.0, v.col[0][1] as f32 / 255.0, 1.0],
            _ => [v.col[1][0] as f32 / 255.0, v.col[1][1] as f32 / 255.0, 1.0],
        };
        if dual && ty == 0 {
            let post = self.reg(0x1050 + t);
            if post & 0x100 != 0 {
                c = normalize(c);
            }
            let base = 0x500 + (post as usize & 63) * 4;
            c = self.mul34(base, [c[0], c[1], c[2], 1.0]);
        }
        if !stq {
            // ST projection: no perspective divide.
            c[2] = 1.0;
        } else if c[2] == 0.0 {
            // Hardware special case for q == 0.
            c = [(c[0] / 2.0).clamp(-1.0, 1.0), (c[1] / 2.0).clamp(-1.0, 1.0), 1.0];
        }
        [c[0], c[1], c[2], 1.0]
    }
}
