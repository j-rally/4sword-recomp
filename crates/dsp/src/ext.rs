//! DSP extended (parallel) instructions in the low byte of 0x3000..0xFFFF opcodes.
//! `pre` runs before the main instruction: memory accesses happen and stores read registers
//! there, and the values to write back are captured. `post` runs after the main instruction
//! and writes them, in the same order the hardware's write-back does. Splitting it this way
//! (instead of a run-time log) lets a constant opcode compile down to plain register moves.

use crate::*;

/// Values captured by `pre` for `post`.
pub struct ExtOut {
    v: [u16; 4],
    /// 40-bit mode at the time of the load (decides how an $acX.m load is extended).
    sr40: bool,
}

#[inline(always)]
pub fn pre(d: &mut Dsp, ext: u16, ctx: &mut Ctx) -> ExtOut {
    let x = ext as usize;
    let mut v = [0u16; 4];
    let sr40 = d.sr & SR_40_MODE_BIT != 0;
    match ext {
        0x00..=0x03 => {}
        0x04..=0x07 => v[0] = d.ar_minus1(x & 3),
        0x08..=0x0B => v[0] = d.ar_plus1(x & 3),
        0x0C..=0x0F => v[0] = d.ar_plus_ix(x & 3),
        0x10..=0x1F => {
            // MV $(D+24), $(S+28)
            v[0] = d.read_reg(R_ACL0 + (x & 3));
        }
        0x20..=0x3F => {
            // S / SN: MEM[$arD] = $(S+28)
            let dr = x & 3;
            let val = d.read_reg(R_ACL0 + ((x >> 3) & 3));
            let a = d.ar[dr];
            d.dmem_write(a, val, ctx);
            v[0] = if ext & 4 != 0 { d.ar_plus_ix(dr) } else { d.ar_plus1(dr) };
        }
        0x40..=0x7F => {
            // L / LN: $(D+24) = MEM[$arS]
            let sr = x & 3;
            let a = d.ar[sr];
            v[0] = d.dmem_read(a, ctx);
            v[1] = if ext & 4 != 0 { d.ar_plus_ix(sr) } else { d.ar_plus1(sr) };
        }
        0x80..=0xBF => {
            // LS (store to ar3, load from ar0) / SL (store to ar0, load from ar3).
            let s = R_ACM0 + (x & 1);
            let n = ext & 4 != 0; // ar0 += ix0
            let m = ext & 8 != 0; // ar3 += ix3
            let val = d.read_reg(s);
            let (st, ld) = if ext & 2 == 0 { (d.ar[3], d.ar[0]) } else { (d.ar[0], d.ar[3]) };
            d.dmem_write(st, val, ctx);
            v[0] = d.dmem_read(ld, ctx);
            v[1] = if m { d.ar_plus_ix(3) } else { d.ar_plus1(3) };
            v[2] = if n { d.ar_plus_ix(0) } else { d.ar_plus1(0) };
        }
        _ => {
            // 0xC0..0xFF: LD / LDAX families.
            let n = ext & 4 != 0;
            let m = ext & 8 != 0;
            let sr = if ext & 3 == 3 { (x >> 5) & 1 } else { x & 3 };
            let a = d.ar[sr];
            v[0] = d.dmem_read(a, ctx);
            let a3 = d.ar[3];
            v[1] = d.dmem_read(a3, ctx);
            v[2] = if n { d.ar_plus_ix(sr) } else { d.ar_plus1(sr) };
            v[3] = if m { d.ar_plus_ix(3) } else { d.ar_plus1(3) };
        }
    }
    ExtOut { v, sr40 }
}

/// Ext-op load into a register, with 40-bit-mode sign extension for $acX.m.
#[inline(always)]
fn load(d: &mut Dsp, sr40: bool, r: usize, v: u16) {
    if (r == R_ACM0 || r == R_ACM1) && sr40 {
        let i = r - R_ACM0;
        d.write_reg(R_ACH0 + i, if v & 0x8000 != 0 { 0xFFFF } else { 0 });
        d.write_reg(r, v);
        d.write_reg(R_ACL0 + i, 0);
    } else {
        d.write_reg(r, v);
    }
}

#[inline(always)]
pub fn post(d: &mut Dsp, ext: u16, o: ExtOut) {
    let x = ext as usize;
    let v = o.v;
    match ext {
        0x00..=0x03 => {}
        0x04..=0x0F => d.write_reg(x & 3, v[0]),
        0x10..=0x1F => d.write_reg(R_AXL0 + ((x >> 2) & 3), v[0]),
        0x20..=0x3F => d.write_reg(x & 3, v[0]),
        0x40..=0x7F => {
            load(d, o.sr40, R_AXL0 + ((x >> 3) & 7), v[0]);
            d.write_reg(x & 3, v[1]);
        }
        0x80..=0xBF => {
            load(d, o.sr40, R_AXL0 + ((x >> 4) & 3), v[0]);
            d.write_reg(3, v[1]);
            d.write_reg(0, v[2]);
        }
        _ => {
            if ext & 3 == 3 {
                // LDAX $axR, @$arS: axR.h = MEM[arS], axR.l = MEM[ar3]
                let rr = (x >> 4) & 1;
                d.write_reg(R_AXH0 + rr, v[0]);
                d.write_reg(R_AXL0 + rr, v[1]);
                d.write_reg((x >> 5) & 1, v[2]);
            } else {
                // LD $ax0.D, $ax1.R, @$arS
                let dr = (x >> 5) & 1;
                let rr = (x >> 4) & 1;
                d.write_reg(R_AXL0 + (dr << 1), v[0]);
                d.write_reg(R_AXL1 + (rr << 1), v[1]);
                d.write_reg(x & 3, v[2]);
            }
            d.write_reg(3, v[3]);
        }
    }
}
