//! GBA picture processing: one scanline at a time into a 240x160 RGBA frame.

use crate::bus::Bus;

pub const W: usize = 240;
pub const H: usize = 160;

/// A layer pixel: RGB555 colour, or `NONE` when transparent.
const NONE: u16 = 0x8000;

#[derive(Clone)]
pub struct Ppu {
    /// The frame being drawn (0xAARRGGBB).
    pub work: Vec<u32>,
    /// Internal affine reference points for BG2 and BG3 (x, y), 20.8 fixed point.
    pub refs: [(i32, i32); 2],
}

impl Default for Ppu {
    fn default() -> Self {
        Ppu { work: vec![0xFF00_0000; W * H], refs: [(0, 0); 2] }
    }
}

#[derive(Clone, Copy)]
struct ObjPx {
    color: u16,
    prio: u8,
    semi: bool,
}

fn rgb(c: u16) -> u32 {
    let ex = |v: u16| {
        let v = (v & 31) as u32;
        (v << 3) | (v >> 2)
    };
    0xFF00_0000 | ex(c) << 16 | ex(c >> 5) << 8 | ex(c >> 10)
}

fn s28(v: u32) -> i32 {
    ((v << 4) as i32) >> 4
}

impl Ppu {
    fn pal(bus: &Bus, idx: usize) -> u16 {
        u16::from_le_bytes([bus.pal[idx * 2], bus.pal[idx * 2 + 1]]) & 0x7FFF
    }

    /// Latch the affine reference points from their registers (at vblank, or when written).
    pub fn latch_refs(&mut self, bus: &Bus, which: [bool; 2]) {
        for (k, &on) in which.iter().enumerate() {
            if on {
                let base = 0x28 + k as u32 * 0x10;
                self.refs[k] = (s28(bus.io32(base)), s28(bus.io32(base + 4)));
            }
        }
    }

    pub fn render_line(&mut self, bus: &Bus, y: usize) {
        let dispcnt = bus.io16(0);
        let out = &mut self.work[y * W..(y + 1) * W];
        if dispcnt & 0x80 != 0 {
            out.fill(0xFFFF_FFFF);
            return;
        }
        let mode = dispcnt & 7;
        let mut bg = [[NONE; W]; 4];
        let mut present = [false; 4];
        for n in 0..4 {
            if dispcnt & (0x100 << n) == 0 {
                continue;
            }
            match (mode, n) {
                (0, _) | (1, 0) | (1, 1) => {
                    text_bg(bus, n, y, &mut bg[n]);
                    present[n] = true;
                }
                (1, 2) | (2, 2) | (2, 3) => {
                    let r = self.refs[n - 2];
                    affine_bg(bus, n, r, &mut bg[n]);
                    present[n] = true;
                }
                (3, 2) | (4, 2) | (5, 2) => {
                    bitmap_bg(bus, mode, dispcnt, y, &mut bg[2]);
                    present[2] = true;
                }
                _ => {}
            }
        }
        // Affine reference points advance by (PB, PD) per line.
        for k in 0..2 {
            let base = 0x20 + k as u32 * 0x10;
            let pb = bus.io16(base + 2) as i16 as i32;
            let pd = bus.io16(base + 6) as i16 as i32;
            self.refs[k].0 += pb;
            self.refs[k].1 += pd;
        }

        let mut obj = [None::<ObjPx>; W];
        let mut objwin = [false; W];
        if dispcnt & 0x1000 != 0 {
            sprites(bus, dispcnt, y, &mut obj, &mut objwin);
        }

        let win_on = dispcnt & 0xE000 != 0;
        let winin = bus.io16(0x48);
        let winout = bus.io16(0x4A);
        let in_win = |k: u32, x: usize| -> bool {
            let h = bus.io16(0x40 + k * 2);
            let v = bus.io16(0x44 + k * 2);
            let inside = |p: usize, a: u16, b: u16| {
                let (a, b) = (a as usize, b as usize);
                if a <= b {
                    p >= a && p < b
                } else {
                    p >= a || p < b
                }
            };
            inside(x, h >> 8, h & 0xFF) && inside(y, v >> 8, v & 0xFF)
        };
        let bldcnt = bus.io16(0x50);
        let alpha = bus.io16(0x52);
        let eva = (alpha & 31).min(16) as u32;
        let evb = ((alpha >> 8) & 31).min(16) as u32;
        let evy = (bus.io16(0x54) & 31).min(16) as u32;
        let prio = |n: usize| (bus.io16(0x08 + n as u32 * 2) & 3) as u8;
        let backdrop = Ppu::pal(bus, 0);

        for x in 0..W {
            let mask: u16 = if !win_on {
                0x3F
            } else if dispcnt & 0x2000 != 0 && in_win(0, x) {
                winin & 0x3F
            } else if dispcnt & 0x4000 != 0 && in_win(1, x) {
                (winin >> 8) & 0x3F
            } else if dispcnt & 0x8000 != 0 && objwin[x] {
                (winout >> 8) & 0x3F
            } else {
                winout & 0x3F
            };
            // Top two layers: (colour, layer id 0-3 bg / 4 obj / 5 backdrop).
            let mut top = (backdrop, 5u8, 4u8);
            let mut second = (backdrop, 5u8, 4u8);
            let mut semi = false;
            if let Some(o) = obj[x] {
                if mask & 0x10 != 0 {
                    top = (o.color, 4, o.prio);
                    semi = o.semi;
                }
            }
            // Backgrounds in priority order; at equal priority the lower number is on top,
            // and sprites beat backgrounds (they were considered first).
            for p in 0..4u8 {
                for n in 0..4 {
                    if present[n] && mask & (1 << n) != 0 && prio(n) == p && bg[n][x] != NONE {
                        let c = bg[n][x];
                        if p < top.2 || top.1 == 5 {
                            second = top;
                            top = (c, n as u8, p);
                        } else if p < second.2 || second.1 == 5 {
                            second = (c, n as u8, p);
                        }
                    }
                }
            }
            let first_target = bldcnt & (1 << top.1) != 0;
            let second_target = bldcnt & (0x100 << second.1) != 0;
            let mut c = top.0;
            let effects = mask & 0x20 != 0;
            let blend = |a: u16, b: u16| -> u16 {
                let ch = |s: u16| {
                    let x = ((a >> s) & 31) as u32 * eva + ((b >> s) & 31) as u32 * evb;
                    ((x >> 4).min(31) as u16) << s
                };
                ch(0) | ch(5) | ch(10)
            };
            if top.1 == 4 && semi && second_target {
                c = blend(top.0, second.0);
            } else if effects && first_target {
                match (bldcnt >> 6) & 3 {
                    1 if second_target => c = blend(top.0, second.0),
                    2 => {
                        let f = |s: u16| {
                            let v = ((c >> s) & 31) as u32;
                            ((v + ((31 - v) * evy >> 4)) as u16) << s
                        };
                        c = f(0) | f(5) | f(10);
                    }
                    3 => {
                        let f = |s: u16| {
                            let v = ((c >> s) & 31) as u32;
                            ((v - (v * evy >> 4)) as u16) << s
                        };
                        c = f(0) | f(5) | f(10);
                    }
                    _ => {}
                }
            }
            out[x] = rgb(c);
        }
    }
}

fn text_bg(bus: &Bus, n: usize, y: usize, line: &mut [u16; W]) {
    let cnt = bus.io16(0x08 + n as u32 * 2);
    let hofs = (bus.io16(0x10 + n as u32 * 4) & 0x1FF) as usize;
    let vofs = (bus.io16(0x12 + n as u32 * 4) & 0x1FF) as usize;
    let size = cnt >> 14;
    let width = if size & 1 != 0 { 512 } else { 256 };
    let height = if size & 2 != 0 { 512 } else { 256 };
    let cbase = ((cnt >> 2) & 3) as usize * 0x4000;
    let sbase = ((cnt >> 8) & 0x1F) as usize * 0x800;
    let col256 = cnt & 0x80 != 0;
    let yy = (y + vofs) % height;
    let (ty, py0) = (yy / 8, yy % 8);
    for x in 0..W {
        let xx = (x + hofs) % width;
        let tx = xx / 8;
        let sb = tx / 32 + (ty / 32) * (width / 256);
        let ea = sbase + sb * 0x800 + ((ty % 32) * 32 + tx % 32) * 2;
        if ea + 1 >= 0x10000 {
            continue;
        }
        let e = u16::from_le_bytes([bus.vram[ea], bus.vram[ea + 1]]);
        let tile = (e & 0x3FF) as usize;
        let px = if e & 0x400 != 0 { 7 - xx % 8 } else { xx % 8 };
        let py = if e & 0x800 != 0 { 7 - py0 } else { py0 };
        let c = if col256 {
            let a = cbase + tile * 64 + py * 8 + px;
            if a >= 0x10000 {
                continue;
            }
            bus.vram[a] as usize
        } else {
            let a = cbase + tile * 32 + py * 4 + px / 2;
            if a >= 0x10000 {
                continue;
            }
            let b = bus.vram[a];
            let nib = if px & 1 != 0 { b >> 4 } else { b & 15 } as usize;
            if nib == 0 {
                0
            } else {
                ((e >> 12) as usize) * 16 + nib
            }
        };
        if c != 0 {
            line[x] = Ppu::pal(bus, c);
        }
    }
}

fn affine_bg(bus: &Bus, n: usize, r: (i32, i32), line: &mut [u16; W]) {
    let cnt = bus.io16(0x08 + n as u32 * 2);
    let base = 0x20 + (n as u32 - 2) * 0x10;
    let pa = bus.io16(base) as i16 as i32;
    let pc = bus.io16(base + 4) as i16 as i32;
    let size = 128i32 << (cnt >> 14);
    let wrap = cnt & 0x2000 != 0;
    let cbase = ((cnt >> 2) & 3) as usize * 0x4000;
    let sbase = ((cnt >> 8) & 0x1F) as usize * 0x800;
    for x in 0..W {
        let mut tx = (r.0 + pa * x as i32) >> 8;
        let mut ty = (r.1 + pc * x as i32) >> 8;
        if wrap {
            tx = tx.rem_euclid(size);
            ty = ty.rem_euclid(size);
        } else if tx < 0 || ty < 0 || tx >= size || ty >= size {
            continue;
        }
        let ma = sbase + (ty / 8 * (size / 8) + tx / 8) as usize;
        if ma >= 0x10000 {
            continue;
        }
        let tile = bus.vram[ma] as usize;
        let a = cbase + tile * 64 + (ty % 8 * 8 + tx % 8) as usize;
        if a >= 0x10000 {
            continue;
        }
        let c = bus.vram[a] as usize;
        if c != 0 {
            line[x] = Ppu::pal(bus, c);
        }
    }
}

fn bitmap_bg(bus: &Bus, mode: u16, dispcnt: u16, y: usize, line: &mut [u16; W]) {
    let page = if dispcnt & 0x10 != 0 { 0xA000 } else { 0 };
    for x in 0..W {
        match mode {
            3 => {
                let a = (y * W + x) * 2;
                line[x] = u16::from_le_bytes([bus.vram[a], bus.vram[a + 1]]) & 0x7FFF;
            }
            4 => {
                let c = bus.vram[page + y * W + x] as usize;
                if c != 0 {
                    line[x] = Ppu::pal(bus, c);
                }
            }
            _ => {
                if x < 160 && y < 128 {
                    let a = page + (y * 160 + x) * 2;
                    line[x] = u16::from_le_bytes([bus.vram[a], bus.vram[a + 1]]) & 0x7FFF;
                }
            }
        }
    }
}

const OBJ_SIZE: [[(i32, i32); 4]; 3] = [
    [(8, 8), (16, 16), (32, 32), (64, 64)],
    [(16, 8), (32, 8), (32, 16), (64, 32)],
    [(8, 16), (8, 32), (16, 32), (32, 64)],
];

fn sprites(bus: &Bus, dispcnt: u16, y: usize, line: &mut [Option<ObjPx>; W], win: &mut [bool; W]) {
    let one_d = dispcnt & 0x40 != 0;
    let bitmap_mode = dispcnt & 7 >= 3;
    let rd16 = |o: usize| u16::from_le_bytes([bus.oam[o], bus.oam[o + 1]]);
    let y = y as i32;
    for i in 0..128 {
        let a0 = rd16(i * 8);
        let a1 = rd16(i * 8 + 2);
        let a2 = rd16(i * 8 + 4);
        let affine = a0 & 0x100 != 0;
        if !affine && a0 & 0x200 != 0 {
            continue;
        }
        let shape = (a0 >> 14) as usize;
        if shape == 3 {
            continue;
        }
        let (w, h) = OBJ_SIZE[shape][(a1 >> 14) as usize];
        let double = affine && a0 & 0x200 != 0;
        let (bw, bh) = if double { (w * 2, h * 2) } else { (w, h) };
        let mut oy = (a0 & 0xFF) as i32;
        if oy + bh > 256 {
            oy -= 256;
        }
        if y < oy || y >= oy + bh {
            continue;
        }
        let mut ox = (a1 & 0x1FF) as i32;
        if ox >= 240 {
            ox -= 512;
        }
        let mode = (a0 >> 10) & 3;
        let col256 = a0 & 0x2000 != 0;
        let tile0 = (a2 & 0x3FF) as i32;
        if bitmap_mode && tile0 < 512 {
            continue;
        }
        let prio = ((a2 >> 10) & 3) as u8;
        let palbank = (a2 >> 12) as usize;
        let (pa, pb, pc, pd) = if affine {
            let g = ((a1 >> 9) & 31) as usize * 32;
            (rd16(g + 6) as i16 as i32, rd16(g + 14) as i16 as i32, rd16(g + 22) as i16 as i32, rd16(g + 30) as i16 as i32)
        } else {
            (256, 0, 0, 256)
        };
        let ly = y - oy;
        for px in 0..bw {
            let sx = ox + px;
            if !(0..240).contains(&sx) {
                continue;
            }
            let (tx, ty) = if affine {
                let dx = px - bw / 2;
                let dy = ly - bh / 2;
                (((pa * dx + pb * dy) >> 8) + w / 2, ((pc * dx + pd * dy) >> 8) + h / 2)
            } else {
                let tx = if a1 & 0x1000 != 0 { w - 1 - px } else { px };
                let ty = if a1 & 0x2000 != 0 { h - 1 - ly } else { ly };
                (tx, ty)
            };
            if tx < 0 || ty < 0 || tx >= w || ty >= h {
                continue;
            }
            let step = if col256 { 2 } else { 1 };
            let row = if one_d { (w / 8) * step } else { 32 };
            let tile = (tile0 + (ty / 8) * row + (tx / 8) * step) & 0x3FF;
            let c = if col256 {
                let a = 0x10000 + tile as usize * 32 + (ty % 8 * 8 + tx % 8) as usize;
                let v = *bus.vram.get(a).unwrap_or(&0) as usize;
                if v == 0 {
                    0
                } else {
                    256 + v
                }
            } else {
                let a = 0x10000 + tile as usize * 32 + (ty % 8 * 4 + tx % 8 / 2) as usize;
                let b = *bus.vram.get(a).unwrap_or(&0);
                let nib = if tx & 1 != 0 { b >> 4 } else { b & 15 } as usize;
                if nib == 0 {
                    0
                } else {
                    256 + palbank * 16 + nib
                }
            };
            if c == 0 {
                continue;
            }
            let sx = sx as usize;
            if mode == 2 {
                win[sx] = true;
                continue;
            }
            let replace = match line[sx] {
                None => true,
                Some(o) => prio < o.prio,
            };
            if replace {
                line[sx] = Some(ObjPx { color: Ppu::pal(bus, c), prio, semi: mode == 1 });
            }
        }
    }
}
