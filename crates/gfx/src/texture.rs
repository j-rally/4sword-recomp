//! GX texture decoding (all formats) to RGBA8.

pub const FMT_I4: u32 = 0;
pub const FMT_I8: u32 = 1;
pub const FMT_IA4: u32 = 2;
pub const FMT_IA8: u32 = 3;
pub const FMT_RGB565: u32 = 4;
pub const FMT_RGB5A3: u32 = 5;
pub const FMT_RGBA8: u32 = 6;
pub const FMT_C4: u32 = 8;
pub const FMT_C8: u32 = 9;
pub const FMT_C14X2: u32 = 10;
pub const FMT_CMPR: u32 = 14;

/// Block dimensions (width, height) and bits per pixel of a texture format.
pub fn block_info(fmt: u32) -> (u32, u32, u32) {
    match fmt {
        FMT_I4 | FMT_C4 => (8, 8, 4),
        FMT_I8 | FMT_IA4 | FMT_C8 => (8, 4, 8),
        FMT_CMPR => (8, 8, 4),
        _ => (4, 4, 16), // IA8, RGB565, RGB5A3, C14X2; RGBA8 is 4x4 at 32bpp (two planes)
    }
}

/// Size in bytes of one mip level.
pub fn level_size(fmt: u32, w: u32, h: u32) -> usize {
    let (bw, bh, bpp) = block_info(fmt);
    let bx = w.div_ceil(bw);
    let by = h.div_ceil(bh);
    let block_bytes = if fmt == FMT_RGBA8 { 64 } else { (bw * bh * bpp / 8) as usize };
    bx as usize * by as usize * block_bytes
}

#[inline]
fn e5(v: u32) -> u8 {
    ((v << 3) | (v >> 2)) as u8
}
#[inline]
fn e6(v: u32) -> u8 {
    ((v << 2) | (v >> 4)) as u8
}
#[inline]
fn e4(v: u32) -> u8 {
    ((v << 4) | v) as u8
}
#[inline]
fn e3(v: u32) -> u8 {
    ((v << 5) | (v << 2) | (v >> 1)) as u8
}

pub fn rgb565(v: u16) -> [u8; 4] {
    let v = v as u32;
    [e5(v >> 11), e6((v >> 5) & 63), e5(v & 31), 255]
}
pub fn rgb5a3(v: u16) -> [u8; 4] {
    let v = v as u32;
    if v & 0x8000 != 0 {
        [e5((v >> 10) & 31), e5((v >> 5) & 31), e5(v & 31), 255]
    } else {
        [e4((v >> 8) & 15), e4((v >> 4) & 15), e4(v & 15), e3((v >> 12) & 7)]
    }
}
pub fn ia8(v: u16) -> [u8; 4] {
    let i = (v & 0xFF) as u8;
    [i, i, i, (v >> 8) as u8]
}

/// Palette lookup (TLUT format 0 = IA8, 1 = RGB565, 2 = RGB5A3).
pub fn tlut_color(tlut: &[u8], tlut_fmt: u32, idx: usize) -> [u8; 4] {
    let o = idx * 2;
    if o + 1 >= tlut.len() {
        return [0, 0, 0, 0];
    }
    let v = u16::from_be_bytes([tlut[o], tlut[o + 1]]);
    match tlut_fmt {
        0 => ia8(v),
        1 => rgb565(v),
        _ => rgb5a3(v),
    }
}

/// Decode one level. `src` starts at the level's data. Returns w*h RGBA8 pixels.
pub fn decode(src: &[u8], fmt: u32, w: u32, h: u32, tlut: &[u8], tlut_fmt: u32) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let mut out = vec![0u8; w * h * 4];
    let (bw, bh, _) = block_info(fmt);
    let (bw, bh) = (bw as usize, bh as usize);
    let bx_n = w.div_ceil(bw);
    let by_n = h.div_ceil(bh);
    let get = |o: usize| -> u8 { *src.get(o).unwrap_or(&0) };
    let get16 = |o: usize| -> u16 { u16::from_be_bytes([get(o), get(o + 1)]) };
    let put = |out: &mut Vec<u8>, x: usize, y: usize, c: [u8; 4]| {
        if x < w && y < h {
            let i = (y * w + x) * 4;
            out[i..i + 4].copy_from_slice(&c);
        }
    };
    let mut p = 0usize;
    for by in 0..by_n {
        for bx in 0..bx_n {
            match fmt {
                FMT_I4 | FMT_C4 => {
                    for y in 0..8 {
                        for x in 0..8 {
                            let b = get(p + y * 4 + x / 2);
                            let v = if x % 2 == 0 { b >> 4 } else { b & 15 };
                            let c = if fmt == FMT_I4 {
                                let i = e4(v as u32);
                                [i, i, i, i]
                            } else {
                                tlut_color(tlut, tlut_fmt, v as usize)
                            };
                            put(&mut out, bx * 8 + x, by * 8 + y, c);
                        }
                    }
                    p += 32;
                }
                FMT_I8 | FMT_IA4 | FMT_C8 => {
                    for y in 0..4 {
                        for x in 0..8 {
                            let v = get(p + y * 8 + x);
                            let c = match fmt {
                                FMT_I8 => [v, v, v, v],
                                FMT_IA4 => {
                                    let i = e4((v & 15) as u32);
                                    [i, i, i, e4((v >> 4) as u32)]
                                }
                                _ => tlut_color(tlut, tlut_fmt, v as usize),
                            };
                            put(&mut out, bx * 8 + x, by * 4 + y, c);
                        }
                    }
                    p += 32;
                }
                FMT_RGBA8 => {
                    for y in 0..4 {
                        for x in 0..4 {
                            let i = (y * 4 + x) * 2;
                            let a = get(p + i);
                            let r = get(p + i + 1);
                            let g = get(p + 32 + i);
                            let b = get(p + 32 + i + 1);
                            put(&mut out, bx * 4 + x, by * 4 + y, [r, g, b, a]);
                        }
                    }
                    p += 64;
                }
                FMT_CMPR => {
                    for sb in 0..4 {
                        let sx = (sb % 2) * 4;
                        let sy = (sb / 2) * 4;
                        let q = p + sb * 8;
                        let c0 = get16(q);
                        let c1 = get16(q + 2);
                        let mut pal = [[0u8; 4]; 4];
                        pal[0] = rgb565(c0);
                        pal[1] = rgb565(c1);
                        if c0 > c1 {
                            for k in 0..3 {
                                pal[2][k] = ((2 * pal[0][k] as u32 + pal[1][k] as u32) / 3) as u8;
                                pal[3][k] = ((pal[0][k] as u32 + 2 * pal[1][k] as u32) / 3) as u8;
                            }
                            pal[2][3] = 255;
                            pal[3][3] = 255;
                        } else {
                            for k in 0..3 {
                                pal[2][k] = ((pal[0][k] as u32 + pal[1][k] as u32) / 2) as u8;
                            }
                            pal[2][3] = 255;
                            pal[3] = [pal[2][0], pal[2][1], pal[2][2], 0];
                        }
                        for y in 0..4 {
                            let bits = get(q + 4 + y);
                            for x in 0..4 {
                                let idx = (bits >> (6 - 2 * x)) & 3;
                                put(&mut out, bx * 8 + sx + x, by * 8 + sy + y, pal[idx as usize]);
                            }
                        }
                    }
                    p += 32;
                }
                _ => {
                    // 4x4 blocks of 16-bit texels.
                    for y in 0..4 {
                        for x in 0..4 {
                            let v = get16(p + (y * 4 + x) * 2);
                            let c = match fmt {
                                FMT_IA8 => ia8(v),
                                FMT_RGB565 => rgb565(v),
                                FMT_RGB5A3 => rgb5a3(v),
                                _ => tlut_color(tlut, tlut_fmt, (v & 0x3FFF) as usize),
                            };
                            put(&mut out, bx * 4 + x, by * 4 + y, c);
                        }
                    }
                    p += 32;
                }
            }
        }
    }
    out
}

pub fn is_paletted(fmt: u32) -> bool {
    matches!(fmt, FMT_C4 | FMT_C8 | FMT_C14X2)
}

/// Number of palette entries a paletted format can index.
pub fn palette_entries(fmt: u32) -> usize {
    match fmt {
        FMT_C4 => 16,
        FMT_C8 => 256,
        _ => 16384,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rgb5a3_decodes_both_modes() {
        assert_eq!(rgb5a3(0xFFFF), [255, 255, 255, 255]);
        assert_eq!(rgb5a3(0x7FFF), [255, 255, 255, 255]);
        assert_eq!(rgb5a3(0x0F00), [255, 0, 0, 0]);
    }
    #[test]
    fn i8_block_layout() {
        // 8x4 block: byte (y*8+x)
        let src: Vec<u8> = (0..32).collect();
        let out = decode(&src, FMT_I8, 8, 4, &[], 0);
        assert_eq!(out[(1 * 8 + 3) * 4], 11);
    }
    #[test]
    fn rgba8_two_planes() {
        let mut src = vec![0u8; 64];
        src[0] = 0x80; // A
        src[1] = 0x10; // R
        src[32] = 0x20; // G
        src[33] = 0x30; // B
        let out = decode(&src, FMT_RGBA8, 4, 4, &[], 0);
        assert_eq!(&out[0..4], &[0x10, 0x20, 0x30, 0x80]);
    }
    #[test]
    fn sizes() {
        assert_eq!(level_size(FMT_CMPR, 16, 16), 128);
        assert_eq!(level_size(FMT_RGBA8, 4, 4), 64);
        assert_eq!(level_size(FMT_I4, 9, 8), 64);
    }
}
