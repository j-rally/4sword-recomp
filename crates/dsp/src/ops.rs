//! DSP main instructions.

use crate::*;

#[inline]
fn conv40(v: i64) -> i64 {
    (v << 24) >> 24
}
#[inline]
fn carry_add(a: i64, res: i64) -> bool {
    (a as u64) > (res as u64)
}
#[inline]
fn carry_sub(a: i64, res: i64) -> bool {
    (a as u64) >= (res as u64)
}
#[inline]
fn overflow(a: i64, b: i64, res: i64) -> bool {
    ((a ^ res) & (b ^ res)) < 0
}

/// Is `opc` a two-word instruction?
pub fn is_two_word(opc: u16) -> bool {
    match opc >> 12 {
        0 => {
            let lo = opc & 0x00E0;
            if opc & 0xFF00 == 0 {
                matches!(lo, 0x60 | 0x80 | 0xC0 | 0xE0)
            } else if opc & 0xFE00 == 0x0200 {
                let x = opc & 0xFF;
                matches!(opc & 0xFEFF, 0x0200 | 0x0220 | 0x0240 | 0x0260 | 0x0280 | 0x02A0 | 0x02C0)
                    || (opc & 0xFF00 == 0x0200 && (x & 0xF0 == 0x90 || x & 0xF0 == 0xB0))
            } else {
                false
            }
        }
        1 => matches!(opc & 0xFF00, 0x1100 | 0x1600),
        _ => false,
    }
}

#[inline(always)]
fn skip_inst(d: &mut Dsp) {
    let next = d.imem(d.pc);
    d.pc = d.pc.wrapping_add(if is_two_word(next) { 2 } else { 1 });
}

#[inline(never)]
pub fn execute(d: &mut Dsp, opc: u16, ctx: &mut Ctx) {
    execute_const(d, opc, ctx)
}

/// `execute`, forced inline: called with a constant opcode (generated per-ucode-address
/// handlers, crate `dsp_code`), every decode `match` folds away to straight-line code.
#[inline(always)]
pub fn execute_const(d: &mut Dsp, opc: u16, ctx: &mut Ctx) {
    if opc >= 0x3000 {
        let ext = if opc >> 12 == 3 { opc & 0x7F } else { opc & 0xFF };
        let o = crate::ext::pre(d, ext, ctx);
        main_ext(d, opc);
        crate::ext::post(d, ext, o);
        return;
    }
    main_low(d, opc, ctx);
}

/// Opcodes 0x0000..0x2FFF (not extendable).
#[inline(always)]
fn main_low(d: &mut Dsp, opc: u16, ctx: &mut Ctx) {
    match opc >> 12 {
        0 => op0(d, opc, ctx),
        1 => op1(d, opc, ctx),
        _ => {
            // 0x2xxx: LRS / SRSH / SRS
            let addr = (d.cr << 8) | (opc & 0xFF);
            if opc & 0x0800 == 0 {
                let r = R_AXL0 + ((opc >> 8) & 7) as usize;
                let v = d.dmem_read(addr, ctx);
                d.write_reg(r, v);
            } else if opc & 0x0C00 == 0x0800 {
                let r = R_ACH0 + ((opc >> 8) & 1) as usize;
                let v = d.read_reg(r);
                d.dmem_write(addr, v, ctx);
            } else {
                let r = R_ACL0 + ((opc >> 8) & 3) as usize;
                let v = d.read_reg(r);
                d.dmem_write(addr, v, ctx);
            }
        }
    }
}

#[inline(always)]
fn op0(d: &mut Dsp, opc: u16, ctx: &mut Ctx) {
    if opc & 0xFF00 == 0 {
        let r = (opc & 3) as usize;
        match opc & 0xFC {
            0x00 => {
                if opc == 0x21 {
                    d.halted = true;
                    d.pc = d.pc.wrapping_sub(1);
                }
            }
            0x04 => d.ar[r] = d.ar_minus1(r),
            0x08 => d.ar[r] = d.ar_plus1(r),
            0x0C => d.ar[r] = d.inc_ar(r, (d.ix[r] as i16).wrapping_neg()),
            0x10..=0x1C => {
                let s = ((opc >> 2) & 3) as usize;
                d.ar[r] = d.inc_ar(r, d.ix[s] as i16);
            }
            0x20 => {
                if opc == 0x21 {
                    d.halted = true;
                    d.pc = d.pc.wrapping_sub(1);
                }
            }
            0x40..=0x5C => {
                let cnt = d.read_reg((opc & 0x1F) as usize);
                let pc = d.pc;
                if cnt != 0 {
                    d.push(0, pc);
                    d.push(2, pc);
                    d.push(3, cnt);
                } else {
                    skip_inst(d);
                }
            }
            0x60..=0x7C => {
                let cnt = d.read_reg((opc & 0x1F) as usize);
                let end = d.fetch();
                bloop(d, cnt, end);
            }
            0x80..=0x9C => {
                let v = d.fetch();
                d.write_reg((opc & 0x1F) as usize, v);
            }
            0xC0..=0xDC => {
                let a = d.fetch();
                let v = d.dmem_read(a, ctx);
                d.write_reg((opc & 0x1F) as usize, v);
            }
            0xE0..=0xFC => {
                let a = d.fetch();
                let v = d.read_reg((opc & 0x1F) as usize);
                d.dmem_write(a, v, ctx);
            }
            _ => unknown(d, opc),
        }
        return;
    }
    match opc & 0xFE00 {
        0x0200 => {
            let acc = ((opc >> 8) & 1) as usize;
            let lo = opc & 0xFF;
            if opc & 0x0100 == 0 {
                // Conditional flow control lives only in 0x02xx.
                match lo & 0xF0 {
                    0x70 => {
                        if !d.cond(opc) {
                            skip_inst(d);
                        }
                        return;
                    }
                    0x90 => {
                        let dest = d.fetch();
                        if d.cond(opc) {
                            d.pc = dest;
                        }
                        return;
                    }
                    0xB0 => {
                        let dest = d.fetch();
                        if d.cond(opc) {
                            let pc = d.pc;
                            d.push(0, pc);
                            d.pc = dest;
                        }
                        return;
                    }
                    0xD0 => {
                        if d.cond(opc) {
                            d.pc = d.pop(0);
                        }
                        return;
                    }
                    0xF0 => {
                        if d.cond(opc) {
                            d.sr = d.pop(1);
                            d.pc = d.pop(0);
                        }
                        return;
                    }
                    _ => {}
                }
                if opc == 0x02CA {
                    // LSRN: ac0 >>= ac1.m (logical)
                    let accm = d.ac[1].m;
                    let shift = shift_amount(accm);
                    let mut a = (d.get_acc(0) as u64) & 0xFF_FFFF_FFFF;
                    if shift > 0 {
                        a >>= shift;
                    } else if shift < 0 {
                        a <<= -shift;
                    }
                    d.set_acc(0, a as i64);
                    let v = d.get_acc(0);
                    d.flags64(v, false, false);
                    return;
                }
                if opc == 0x02CB {
                    let accm = d.ac[1].m;
                    let shift = shift_amount(accm);
                    let mut a = d.get_acc(0);
                    if shift > 0 {
                        a >>= shift;
                    } else if shift < 0 {
                        a <<= -shift;
                    }
                    d.set_acc(0, a);
                    let v = d.get_acc(0);
                    d.flags64(v, false, false);
                    return;
                }
            }
            if lo & 0xF0 == 0x10 {
                // ILRR family: $acD.m = IMEM[$arS]
                let s = (opc & 3) as usize;
                let v = d.imem(d.ar[s]);
                d.write_reg(R_ACM0 + acc, v);
                match opc & 0x0C {
                    0x4 => d.ar[s] = d.ar_minus1(s),
                    0x8 => d.ar[s] = d.ar_plus1(s),
                    0xC => d.ar[s] = d.ar_plus_ix(s),
                    _ => {}
                }
                return;
            }
            match lo {
                0x00 => {
                    let imm = (d.fetch() as i16 as i64) << 16;
                    let a = d.get_acc(acc);
                    let res = conv40(a + imm);
                    d.set_acc(acc, res);
                    d.flags64(res, carry_add(a, res), overflow(a, imm, res));
                }
                0x20 | 0x40 | 0x60 => {
                    let imm = d.fetch();
                    let m = d.ac[acc].m;
                    d.ac[acc].m = match lo {
                        0x20 => m ^ imm,
                        0x40 => m & imm,
                        _ => m | imm,
                    };
                    let a = d.get_acc(acc);
                    d.flags16(d.ac[acc].m as i16, a != a as i32 as i64);
                }
                0x80 => {
                    let imm = (d.fetch() as i16 as i64) << 16;
                    let a = d.get_acc(acc);
                    let res = conv40(a - imm);
                    d.flags64(res, carry_sub(a, res), overflow(a, -imm, res));
                }
                0xA0 => {
                    let imm = d.fetch();
                    let z = d.ac[acc].m & imm == 0;
                    d.set_lz(z);
                }
                0xC0 => {
                    let imm = d.fetch();
                    let z = d.ac[acc].m & imm == imm;
                    d.set_lz(z);
                }
                _ => unknown(d, opc),
            }
        }
        0x0400 => {
            let acc = ((opc >> 8) & 1) as usize;
            let imm = ((opc as u8 as i8) as i64) << 16;
            let a = d.get_acc(acc);
            let res = conv40(a + imm);
            d.set_acc(acc, res);
            d.flags64(res, carry_add(a, res), overflow(a, imm, res));
        }
        0x0600 => {
            let acc = ((opc >> 8) & 1) as usize;
            let imm = ((opc as u8 as i8) as i64) << 16;
            let a = d.get_acc(acc);
            let res = conv40(a - imm);
            d.flags64(res, carry_sub(a, res), overflow(a, -imm, res));
        }
        _ => {
            // 0x0800..0x0FFF: LRIS $(D+24), #I
            let r = R_AXL0 + ((opc >> 8) & 7) as usize;
            d.write_reg(r, (opc as u8 as i8) as i16 as u16);
        }
    }
}

#[inline(always)]
fn shift_amount(v: u16) -> i32 {
    if v & 0x3F == 0 {
        0
    } else if v & 0x40 != 0 {
        -0x40 + (v & 0x3F) as i32
    } else {
        (v & 0x3F) as i32
    }
}

#[inline(always)]
fn bloop(d: &mut Dsp, cnt: u16, end: u16) {
    if cnt != 0 {
        let pc = d.pc;
        d.push(0, pc);
        d.push(2, end);
        d.push(3, cnt);
    } else {
        d.pc = end;
        skip_inst(d);
    }
}

#[inline(always)]
fn op1(d: &mut Dsp, opc: u16, ctx: &mut Ctx) {
    match opc & 0xFF00 {
        0x1000 => {
            let cnt = opc & 0xFF;
            let pc = d.pc;
            if cnt != 0 {
                d.push(0, pc);
                d.push(2, pc);
                d.push(3, cnt);
            } else {
                skip_inst(d);
            }
        }
        0x1100 => {
            let cnt = opc & 0xFF;
            let end = d.fetch();
            bloop(d, cnt, end);
        }
        0x1200 => d.sr &= !(1 << ((opc & 7) + 6)),
        0x1300 => d.sr |= 1 << ((opc & 7) + 6),
        0x1400 | 0x1500 => {
            let acc = ((opc >> 8) & 1) as usize;
            let imm = (opc & 0x3F) as u32;
            let a = d.get_acc(acc);
            let res = match opc & 0xC0 {
                0x00 => a << imm,
                0x40 => {
                    let sh = if imm != 0 { 0x40 - imm } else { 0 };
                    (((a as u64) & 0xFF_FFFF_FFFF) >> sh) as i64
                }
                0x80 => a << imm,
                _ => {
                    let sh = if imm != 0 { 0x40 - imm } else { 0 };
                    a >> sh
                }
            };
            d.set_acc(acc, res);
            let v = d.get_acc(acc);
            d.flags64(v, false, false);
        }
        0x1600 => {
            let addr = (opc as u8 as i8) as i16 as u16;
            let imm = d.fetch();
            d.dmem_write(addr, imm, ctx);
        }
        0x1700 => {
            let r = ((opc >> 5) & 7) as usize;
            if d.cond(opc) {
                let dest = d.read_reg(r);
                if opc & 0x10 != 0 {
                    let pc = d.pc;
                    d.push(0, pc);
                }
                d.pc = dest;
            }
        }
        0x1800 | 0x1900 => {
            let dr = (opc & 0x1F) as usize;
            let s = ((opc >> 5) & 3) as usize;
            let a = d.ar[s];
            let v = d.dmem_read(a, ctx);
            d.write_reg(dr, v);
            match opc & 0x0180 {
                0x0080 => d.ar[s] = d.ar_minus1(s),
                0x0100 => d.ar[s] = d.ar_plus1(s),
                0x0180 => d.ar[s] = d.ar_plus_ix(s),
                _ => {}
            }
        }
        0x1A00 | 0x1B00 => {
            let sr = (opc & 0x1F) as usize;
            let dd = ((opc >> 5) & 3) as usize;
            let v = d.read_reg(sr);
            let a = d.ar[dd];
            d.dmem_write(a, v, ctx);
            match opc & 0x0180 {
                0x0080 => d.ar[dd] = d.ar_minus1(dd),
                0x0100 => d.ar[dd] = d.ar_plus1(dd),
                0x0180 => d.ar[dd] = d.ar_plus_ix(dd),
                _ => {}
            }
        }
        _ => {
            // 0x1C00..0x1FFF: MRR $D, $S
            let dr = ((opc >> 5) & 0x1F) as usize;
            let sr = (opc & 0x1F) as usize;
            let v = d.read_reg(sr);
            d.write_reg(dr, v);
        }
    }
}

fn unknown(d: &mut Dsp, opc: u16) {
    eprintln!("[dsp] unknown opcode {:04X} at {:04X}", opc, d.pc.wrapping_sub(1));
}

/// Extendable instructions 0x3000..0xFFFF (main part).
#[inline(always)]
fn main_ext(d: &mut Dsp, opc: u16) {
    let b8 = ((opc >> 8) & 1) as usize;
    let b9 = ((opc >> 9) & 1) as usize;
    let b11 = ((opc >> 11) & 1) as usize;
    let b12 = ((opc >> 12) & 1) as usize;
    match opc >> 12 {
        0x3 => {
            let dd = b8;
            if opc & 0x80 == 0 {
                match (opc >> 10) & 3 {
                    0 | 1 | 2 => {
                        let s = d.ax[b9].0;
                        let m = d.ac[dd].m;
                        d.ac[dd].m = match (opc >> 10) & 3 {
                            0 => m ^ s,
                            1 => m & s,
                            _ => m | s,
                        };
                    }
                    _ => {
                        let s = d.ac[1 - dd].m;
                        let m = d.ac[dd].m;
                        d.ac[dd].m = if b9 == 0 { m & s } else { m | s };
                    }
                }
                let a = d.get_acc(dd);
                d.flags16(d.ac[dd].m as i16, a != a as i32 as i64);
            } else {
                match (opc >> 10) & 3 {
                    0 => {
                        if b9 == 0 {
                            d.ac[dd].m ^= d.ac[1 - dd].m;
                        } else {
                            d.ac[dd].m = !d.ac[dd].m;
                        }
                        let a = d.get_acc(dd);
                        d.flags16(d.ac[dd].m as i16, a != a as i32 as i64);
                    }
                    k => {
                        let (amount, arith) = match k {
                            1 => (d.ax[b9].0, false),
                            2 => (d.ax[b9].0, true),
                            _ => (d.ac[1 - dd].m, b9 == 1),
                        };
                        let shift = shift_amount(amount);
                        let res = if arith {
                            let a = d.get_acc(dd);
                            if shift > 0 {
                                a << shift
                            } else if shift < 0 {
                                a >> -shift
                            } else {
                                a
                            }
                        } else {
                            let a = (d.get_acc(dd) as u64) & 0xFF_FFFF_FFFF;
                            (if shift > 0 {
                                a << shift
                            } else if shift < 0 {
                                a >> -shift
                            } else {
                                a
                            }) as i64
                        };
                        d.set_acc(dd, res);
                        let v = d.get_acc(dd);
                        d.flags64(v, false, false);
                    }
                }
            }
        }
        0x4 | 0x5 => {
            let sub = opc >> 12 == 5;
            let dd = b8;
            let a = d.get_acc(dd);
            let b: i64 = match (opc >> 9) & 7 {
                0..=3 => {
                    let r = R_AXL0 + ((opc >> 9) & 3) as usize;
                    let v = match r {
                        R_AXL0 | R_AXL1 | R_AXH0 | R_AXH1 => d.read_reg(r),
                        _ => d.read_reg(r),
                    };
                    (v as i16 as i64) << 16
                }
                4 | 5 => d.get_ax(b9),
                6 => d.get_acc(1 - dd),
                _ => d.get_prod(),
            };
            let res = if sub { conv40(a - b) } else { conv40(a + b) };
            d.set_acc(dd, res);
            if sub {
                d.flags64(res, carry_sub(a, res), overflow(a, -b, res));
            } else {
                d.flags64(res, carry_add(a, res), overflow(a, b, res));
            }
        }
        0x6 => {
            let dd = b8;
            let v: i64 = match (opc >> 9) & 7 {
                0..=3 => {
                    let r = R_AXL0 + ((opc >> 9) & 3) as usize;
                    (d.read_reg(r) as i16 as i64) << 16
                }
                4 | 5 => d.get_ax(b9),
                6 => d.get_acc(1 - dd),
                _ => d.get_prod(),
            };
            d.set_acc(dd, v);
            let r = d.get_acc(dd);
            d.flags64(r, false, false);
        }
        0x7 => {
            let dd = b8;
            let a = d.get_acc(dd);
            match (opc >> 9) & 7 {
                0 | 1 => {
                    let b = d.ax[b9].1 as i64;
                    let res = conv40(a + b);
                    d.set_acc(dd, res);
                    d.flags64(res, carry_add(a, res), overflow(a, b, res));
                }
                2 | 3 => {
                    let b = if (opc >> 9) & 7 == 2 { 0x10000 } else { 1 };
                    let res = conv40(a + b);
                    d.set_acc(dd, res);
                    d.flags64(res, carry_add(a, res), overflow(a, b, res));
                }
                4 | 5 => {
                    let b = if (opc >> 9) & 7 == 4 { 0x10000 } else { 1 };
                    let res = conv40(a - b);
                    d.set_acc(dd, res);
                    d.flags64(res, carry_sub(a, res), overflow(a, -b, res));
                }
                6 => {
                    let res = conv40(0 - a);
                    d.set_acc(dd, res);
                    d.flags64(res, carry_sub(0, res), overflow(0, -a, res));
                }
                _ => {
                    let res = conv40(-d.get_prod());
                    d.set_acc(dd, res);
                    d.flags64(res, false, false);
                }
            }
        }
        0x8 => match (opc >> 8) & 0xF {
            0x0 | 0x8 => {}
            0x1 | 0x9 => {
                d.set_acc(b11, 0);
                d.flags64(0, false, false);
            }
            0x2 => {
                let a = d.get_acc(0);
                let b = d.get_acc(1);
                let res = conv40(a - b);
                d.flags64(res, carry_sub(a, res), overflow(a, -b, res));
            }
            0x3 => {
                let h = d.ax[0].0;
                let p = d.mul(h, h);
                d.set_prod(p);
            }
            0x4 => d.set_prod(0),
            0x5 => {
                let p = d.get_prod();
                d.flags64(p, false, false);
            }
            0x6 | 0x7 => {
                let v = d.ax[b8].0 as i16;
                d.flags16(v, false);
            }
            0xA => d.sr &= !SR_MUL_MODIFY,
            0xB => d.sr |= SR_MUL_MODIFY,
            0xC => d.sr &= !SR_MUL_UNSIGNED,
            0xD => d.sr |= SR_MUL_UNSIGNED,
            0xE => d.sr &= !SR_40_MODE_BIT,
            0xF => d.sr |= SR_40_MODE_BIT,
            _ => unknown(d, opc),
        },
        0x9 => {
            let s = b11;
            match (opc >> 8) & 7 {
                0 => {
                    let p = d.mul(d.ax[s].1, d.ax[s].0);
                    d.set_prod(p);
                }
                1 => {
                    let a = d.get_acc(s) >> 16;
                    d.set_acc(s, a);
                    let v = d.get_acc(s);
                    d.flags64(v, false, false);
                }
                k => {
                    let r = b8;
                    let acc = match k & 6 {
                        2 => d.round_prod() & !0xFFFF,
                        4 => d.get_acc(r) + d.get_prod(),
                        _ => d.get_prod(),
                    };
                    let p = d.mul(d.ax[s].1, d.ax[s].0);
                    d.set_acc(r, acc);
                    d.set_prod(p);
                    let v = d.get_acc(r);
                    d.flags64(v, false, false);
                }
            }
        }
        0xA | 0xB => {
            let s = b12 as u8; // ax0.l / ax0.h
            let t = b11 as u8; // ax1.l / ax1.h
            match (opc >> 8) & 7 {
                0 => {
                    let v1 = if s == 0 { d.ax[0].1 } else { d.ax[0].0 };
                    let v2 = if t == 0 { d.ax[1].1 } else { d.ax[1].0 };
                    let p = d.mulx(s, t, v1, v2);
                    d.set_prod(p);
                }
                1 => {
                    let r = b11;
                    if opc >> 12 == 0xA {
                        // ABS
                        let mut a = d.get_acc(r);
                        if a < 0 {
                            a = 0 - a;
                        }
                        d.set_acc(r, a);
                        let v = d.get_acc(r);
                        d.flags64(v, false, false);
                    } else {
                        // TST
                        let v = d.get_acc(r);
                        d.flags64(v, false, false);
                    }
                }
                k => {
                    let r = b8;
                    let acc = match k & 6 {
                        2 => d.round_prod() & !0xFFFF,
                        4 => d.get_acc(r) + d.get_prod(),
                        _ => d.get_prod(),
                    };
                    let v1 = if s == 0 { d.ax[0].1 } else { d.ax[0].0 };
                    let v2 = if t == 0 { d.ax[1].1 } else { d.ax[1].0 };
                    let p = d.mulx(s, t, v1, v2);
                    d.set_acc(r, acc);
                    d.set_prod(p);
                    let v = d.get_acc(r);
                    d.flags64(v, false, false);
                }
            }
        }
        0xC | 0xD => match (opc >> 8) & 7 {
            0 => {
                let (s, t) = (b12, b11);
                let p = d.mul(d.ac[s].m, d.ax[t].0);
                d.set_prod(p);
            }
            1 => {
                // CMPAR $acS, $axR.h
                let (r, s) = (b12, b11);
                let a = d.get_acc(s);
                let b = (d.ax[r].0 as i16 as i64) << 16;
                let res = conv40(a - b);
                d.flags64(res, carry_sub(a, res), overflow(a, -b, res));
            }
            k => {
                let (s, t, r) = (b12, b11, b8);
                let acc = match k & 6 {
                    2 => d.round_prod() & !0xFFFF,
                    4 => d.get_acc(r) + d.get_prod(),
                    _ => d.get_prod(),
                };
                let p = d.mul(d.ac[s].m, d.ax[t].0);
                d.set_acc(r, acc);
                d.set_prod(p);
                let v = d.get_acc(r);
                d.flags64(v, false, false);
            }
        },
        0xE => {
            let (s, t) = (b9, b8);
            let p = match (opc >> 10) & 3 {
                0 | 1 => {
                    let v1 = if s == 0 { d.ax[0].1 } else { d.ax[0].0 };
                    let v2 = if t == 0 { d.ax[1].1 } else { d.ax[1].0 };
                    let m = d.mul(v1, v2);
                    if (opc >> 10) & 3 == 0 { d.get_prod() + m } else { d.get_prod() - m }
                }
                k => {
                    let m = d.mul(d.ac[s].m, d.ax[t].0);
                    if k == 2 { d.get_prod() + m } else { d.get_prod() - m }
                }
            };
            d.set_prod(p);
        }
        _ => match (opc >> 9) & 7 {
            0 => {
                let a = d.get_acc(b8) << 16;
                d.set_acc(b8, a);
                let v = d.get_acc(b8);
                d.flags64(v, false, false);
            }
            1 => {
                let m = d.mul(d.ax[b8].1, d.ax[b8].0);
                let p = d.get_prod() + m;
                d.set_prod(p);
            }
            2 => {
                let a = ((d.get_acc(b8) as u64) & 0xFF_FFFF_FFFF) >> 16;
                d.set_acc(b8, a as i64);
                let v = d.get_acc(b8);
                d.flags64(v, false, false);
            }
            3 => {
                let m = d.mul(d.ax[b8].1, d.ax[b8].0);
                let p = d.get_prod() - m;
                d.set_prod(p);
            }
            4 | 5 => {
                // ADDPAXZ $acD, $axS.h
                let dd = b8;
                let old = d.get_prod();
                let prod = d.round_prod() & !0xFFFF;
                let ax = (d.ax[b9].0 as i16 as i64) << 16;
                let res = conv40(prod + ax);
                d.set_acc(dd, res);
                d.flags64(res, carry_add(old, res), false);
            }
            6 => {
                // CLRL: round $acR to the high 24 bits
                let a = round40(d.get_acc(b8));
                d.set_acc(b8, a);
                let v = d.get_acc(b8);
                d.flags64(v, false, false);
            }
            _ => {
                // MOVPZ
                let p = d.round_prod() & !0xFFFF;
                d.set_acc(b8, p);
                let v = d.get_acc(b8);
                d.flags64(v, false, false);
            }
        },
    }
}
