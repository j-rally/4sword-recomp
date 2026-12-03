//! Semantics of every non-branch Gekko instruction, as `fn(&mut Cpu, raw_instruction)`.
//!
//! The recompiler emits calls with the raw instruction word as a literal, so after inlining
//! all field extraction folds to constants. Branches/`sc`/`rfi` are handled by the callers.
#![allow(clippy::many_single_char_names)]

use crate::*;

// ---------------------------------------------------------------- field helpers
#[inline(always)] pub const fn f_rd(i: u32) -> u32 { (i >> 21) & 31 }
#[inline(always)] pub const fn f_ra(i: u32) -> u32 { (i >> 16) & 31 }
#[inline(always)] pub const fn f_rb(i: u32) -> u32 { (i >> 11) & 31 }
#[inline(always)] pub const fn f_rc(i: u32) -> u32 { (i >> 6) & 31 }
#[inline(always)] pub const fn f_simm(i: u32) -> u32 { i as u16 as i16 as i32 as u32 }
#[inline(always)] pub const fn f_uimm(i: u32) -> u32 { i & 0xFFFF }
#[inline(always)] pub const fn f_rcb(i: u32) -> bool { i & 1 != 0 }
#[inline(always)] pub const fn f_oe(i: u32) -> bool { i & 0x400 != 0 }
#[inline(always)] pub const fn f_crfd(i: u32) -> u32 { (i >> 23) & 7 }
#[inline(always)] pub const fn f_crfs(i: u32) -> u32 { (i >> 18) & 7 }
#[inline(always)] pub const fn f_spr(i: u32) -> u32 { ((i >> 16) & 31) | ((i >> 6) & 0x3E0) }

#[inline(always)]
pub const fn rot_mask(mb: u32, me: u32) -> u32 {
    let m = (0xFFFF_FFFFu32 >> mb) ^ (0x7FFF_FFFFu32 >> me);
    if me < mb { !m } else { m }
}

#[inline(always)]
fn rc(c: &mut Cpu, i: u32, v: u32) {
    if f_rcb(i) {
        c.set_cr0(v);
    }
}
#[inline(always)]
fn set_ov(c: &mut Cpu, ov: bool) {
    if ov {
        c.xer |= XER_OV | XER_SO;
    } else {
        c.xer &= !XER_OV;
    }
}

// ---------------------------------------------------------------- integer arithmetic
#[inline(always)] pub fn addi(c: &mut Cpu, i: u32) { let v = c.r0(f_ra(i)).wrapping_add(f_simm(i)); c.set_r(f_rd(i), v); }
#[inline(always)] pub fn addis(c: &mut Cpu, i: u32) { let v = c.r0(f_ra(i)).wrapping_add(i << 16); c.set_r(f_rd(i), v); }
#[inline(always)] pub fn addic(c: &mut Cpu, i: u32) {
    let a = c.r(f_ra(i)); let (v, ca) = a.overflowing_add(f_simm(i));
    c.set_r(f_rd(i), v); c.set_ca(ca);
}
#[inline(always)] pub fn addic_rc(c: &mut Cpu, i: u32) { addic(c, i); let v = c.r(f_rd(i)); c.set_cr0(v); }
#[inline(always)] pub fn subfic(c: &mut Cpu, i: u32) {
    let a = c.r(f_ra(i)); let imm = f_simm(i);
    let v = imm.wrapping_sub(a);
    c.set_r(f_rd(i), v);
    // CA = carry out of (~a + imm + 1)
    let (s1, c1) = (!a).overflowing_add(imm); let (_, c2) = s1.overflowing_add(1);
    c.set_ca(c1 || c2);
}
#[inline(always)] pub fn mulli(c: &mut Cpu, i: u32) { let v = (c.r(f_ra(i)) as i32).wrapping_mul(f_simm(i) as i32); c.set_r(f_rd(i), v as u32); }

macro_rules! xo_op {
    ($name:ident, |$c:ident, $a:ident, $b:ident| $body:expr) => {
        #[inline(always)]
        pub fn $name($c: &mut Cpu, i: u32) {
            let $a = $c.r(f_ra(i));
            let $b = $c.r(f_rb(i));
            let (v, ov): (u32, bool) = $body;
            if f_oe(i) { set_ov($c, ov); }
            $c.set_r(f_rd(i), v);
            rc($c, i, v);
        }
    };
}
xo_op!(add, |c, a, b| { let v = a.wrapping_add(b); (v, (a ^ v) & (b ^ v) & 0x8000_0000 != 0) });
xo_op!(subf, |c, a, b| { let v = b.wrapping_sub(a); (v, (!a ^ v) & (b ^ v) & 0x8000_0000 != 0) });
xo_op!(addc, |c, a, b| { let (v, ca) = a.overflowing_add(b); c.set_ca(ca); (v, (a ^ v) & (b ^ v) & 0x8000_0000 != 0) });
xo_op!(subfc, |c, a, b| {
    let (s1, c1) = (!a).overflowing_add(b); let (v, c2) = s1.overflowing_add(1); c.set_ca(c1 || c2);
    (v, (!a ^ v) & (b ^ v) & 0x8000_0000 != 0)
});
xo_op!(adde, |c, a, b| {
    let ci = c.ca(); let (s1, c1) = a.overflowing_add(b); let (v, c2) = s1.overflowing_add(ci); c.set_ca(c1 || c2);
    (v, (a ^ v) & (b ^ v) & 0x8000_0000 != 0)
});
xo_op!(subfe, |c, a, b| {
    let ci = c.ca(); let (s1, c1) = (!a).overflowing_add(b); let (v, c2) = s1.overflowing_add(ci); c.set_ca(c1 || c2);
    (v, (!a ^ v) & (b ^ v) & 0x8000_0000 != 0)
});
xo_op!(addze, |c, a, _b| {
    let ci = c.ca(); let (v, ca) = a.overflowing_add(ci); c.set_ca(ca); (v, (a ^ v) & v & 0x8000_0000 != 0)
});
xo_op!(subfze, |c, a, _b| {
    let ci = c.ca(); let (v, ca) = (!a).overflowing_add(ci); c.set_ca(ca); (v, a & v & 0x8000_0000 != 0)
});
xo_op!(addme, |c, a, _b| {
    let ci = c.ca(); let (s1, c1) = a.overflowing_add(ci); let (v, c2) = s1.overflowing_add(0xFFFF_FFFF); c.set_ca(c1 || c2);
    (v, (a & 0x8000_0000 != 0) && (v & 0x8000_0000 == 0))
});
xo_op!(subfme, |c, a, _b| {
    let ci = c.ca(); let na = !a; let (s1, c1) = na.overflowing_add(ci); let (v, c2) = s1.overflowing_add(0xFFFF_FFFF); c.set_ca(c1 || c2);
    (v, (na & 0x8000_0000 != 0) && (v & 0x8000_0000 == 0))
});
xo_op!(neg, |c, a, _b| { (a.wrapping_neg(), a == 0x8000_0000) });
xo_op!(mullw, |c, a, b| { let r = (a as i32 as i64) * (b as i32 as i64); (r as u32, r < i32::MIN as i64 || r > i32::MAX as i64) });
xo_op!(mulhw, |c, a, b| { ((((a as i32 as i64) * (b as i32 as i64)) >> 32) as u32, false) });
xo_op!(mulhwu, |c, a, b| { ((((a as u64) * (b as u64)) >> 32) as u32, false) });
xo_op!(divw, |c, a, b| {
    if b == 0 || (a == 0x8000_0000 && b == 0xFFFF_FFFF) {
        (if a & 0x8000_0000 != 0 { 0xFFFF_FFFF } else { 0 }, true)
    } else { (((a as i32) / (b as i32)) as u32, false) }
});
xo_op!(divwu, |c, a, b| { if b == 0 { (0, true) } else { (a / b, false) } });

// ---------------------------------------------------------------- compare
#[inline(always)]
fn cmp_flags(c: &Cpu, lt: bool, gt: bool) -> u32 {
    (if lt { 8 } else if gt { 4 } else { 2 }) | (c.xer >> 31)
}
#[inline(always)] pub fn cmpi(c: &mut Cpu, i: u32) { let a = c.r(f_ra(i)) as i32; let b = f_simm(i) as i32; let f = cmp_flags(c, a < b, a > b); c.set_crf(f_crfd(i), f); }
#[inline(always)] pub fn cmpli(c: &mut Cpu, i: u32) { let a = c.r(f_ra(i)); let b = f_uimm(i); let f = cmp_flags(c, a < b, a > b); c.set_crf(f_crfd(i), f); }
#[inline(always)] pub fn cmp(c: &mut Cpu, i: u32) { let a = c.r(f_ra(i)) as i32; let b = c.r(f_rb(i)) as i32; let f = cmp_flags(c, a < b, a > b); c.set_crf(f_crfd(i), f); }
#[inline(always)] pub fn cmpl(c: &mut Cpu, i: u32) { let a = c.r(f_ra(i)); let b = c.r(f_rb(i)); let f = cmp_flags(c, a < b, a > b); c.set_crf(f_crfd(i), f); }

// ---------------------------------------------------------------- logical
#[inline(always)] pub fn ori(c: &mut Cpu, i: u32) { let v = c.r(f_rd(i)) | f_uimm(i); c.set_r(f_ra(i), v); }
#[inline(always)] pub fn oris(c: &mut Cpu, i: u32) { let v = c.r(f_rd(i)) | (i << 16); c.set_r(f_ra(i), v); }
#[inline(always)] pub fn xori(c: &mut Cpu, i: u32) { let v = c.r(f_rd(i)) ^ f_uimm(i); c.set_r(f_ra(i), v); }
#[inline(always)] pub fn xoris(c: &mut Cpu, i: u32) { let v = c.r(f_rd(i)) ^ (i << 16); c.set_r(f_ra(i), v); }
#[inline(always)] pub fn andi_rc(c: &mut Cpu, i: u32) { let v = c.r(f_rd(i)) & f_uimm(i); c.set_r(f_ra(i), v); c.set_cr0(v); }
#[inline(always)] pub fn andis_rc(c: &mut Cpu, i: u32) { let v = c.r(f_rd(i)) & (i << 16); c.set_r(f_ra(i), v); c.set_cr0(v); }

macro_rules! x_logic {
    ($name:ident, |$c:ident, $s:ident, $b:ident| $body:expr) => {
        #[inline(always)]
        pub fn $name($c: &mut Cpu, i: u32) {
            let $s = $c.r(f_rd(i));
            let $b = $c.r(f_rb(i));
            let v: u32 = $body;
            $c.set_r(f_ra(i), v);
            rc($c, i, v);
        }
    };
}
x_logic!(and, |c, s, b| s & b);
x_logic!(andc, |c, s, b| s & !b);
x_logic!(or, |c, s, b| s | b);
x_logic!(orc, |c, s, b| s | !b);
x_logic!(xor, |c, s, b| s ^ b);
x_logic!(nand, |c, s, b| !(s & b));
x_logic!(nor, |c, s, b| !(s | b));
x_logic!(eqv, |c, s, b| !(s ^ b));
x_logic!(slw, |c, s, b| if b & 0x20 != 0 { 0 } else { s << (b & 31) });
x_logic!(srw, |c, s, b| if b & 0x20 != 0 { 0 } else { s >> (b & 31) });
x_logic!(extsb, |c, s, _b| s as u8 as i8 as i32 as u32);
x_logic!(extsh, |c, s, _b| s as u16 as i16 as i32 as u32);
x_logic!(cntlzw, |c, s, _b| s.leading_zeros());
x_logic!(sraw, |c, s, b| {
    if b & 0x20 != 0 {
        c.set_ca(s & 0x8000_0000 != 0);
        ((s as i32) >> 31) as u32
    } else {
        let n = b & 31;
        let v = ((s as i32) >> n) as u32;
        c.set_ca(s & 0x8000_0000 != 0 && n != 0 && (s << (32 - n)) != 0);
        v
    }
});
#[inline(always)] pub fn srawi(c: &mut Cpu, i: u32) {
    let s = c.r(f_rd(i)); let n = f_rb(i);
    let v = ((s as i32) >> n) as u32;
    c.set_ca(s & 0x8000_0000 != 0 && n != 0 && (s << (32 - n)) != 0);
    c.set_r(f_ra(i), v); rc(c, i, v);
}

// ---------------------------------------------------------------- rotate
#[inline(always)] pub fn rlwinm(c: &mut Cpu, i: u32) {
    let m = rot_mask((i >> 6) & 31, (i >> 1) & 31);
    let v = c.r(f_rd(i)).rotate_left(f_rb(i)) & m; c.set_r(f_ra(i), v); rc(c, i, v);
}
#[inline(always)] pub fn rlwnm(c: &mut Cpu, i: u32) {
    let m = rot_mask((i >> 6) & 31, (i >> 1) & 31);
    let v = c.r(f_rd(i)).rotate_left(c.r(f_rb(i)) & 31) & m; c.set_r(f_ra(i), v); rc(c, i, v);
}
#[inline(always)] pub fn rlwimi(c: &mut Cpu, i: u32) {
    let m = rot_mask((i >> 6) & 31, (i >> 1) & 31);
    let v = (c.r(f_rd(i)).rotate_left(f_rb(i)) & m) | (c.r(f_ra(i)) & !m); c.set_r(f_ra(i), v); rc(c, i, v);
}

// ---------------------------------------------------------------- integer load/store
#[inline(always)] fn ea_d(c: &Cpu, i: u32) -> u32 { c.r0(f_ra(i)).wrapping_add(f_simm(i)) }
#[inline(always)] fn ea_du(c: &Cpu, i: u32) -> u32 { c.r(f_ra(i)).wrapping_add(f_simm(i)) }
#[inline(always)] fn ea_x(c: &Cpu, i: u32) -> u32 { c.r0(f_ra(i)).wrapping_add(c.r(f_rb(i))) }
#[inline(always)] fn ea_xu(c: &Cpu, i: u32) -> u32 { c.r(f_ra(i)).wrapping_add(c.r(f_rb(i))) }

macro_rules! load {
    ($name:ident, $ea:ident, $upd:expr, |$c:ident, $a:ident| $rd:expr) => {
        #[inline(always)]
        pub fn $name($c: &mut Cpu, i: u32) {
            let $a = $ea($c, i);
            let v: u32 = $rd;
            if $upd { $c.set_r(f_ra(i), $a); }
            $c.set_r(f_rd(i), v);
        }
    };
}
load!(lwz, ea_d, false, |c, a| c.read32(a));
load!(lwzu, ea_du, true, |c, a| c.read32(a));
load!(lwzx, ea_x, false, |c, a| c.read32(a));
load!(lwzux, ea_xu, true, |c, a| c.read32(a));
load!(lbz, ea_d, false, |c, a| c.read8(a) as u32);
load!(lbzu, ea_du, true, |c, a| c.read8(a) as u32);
load!(lbzx, ea_x, false, |c, a| c.read8(a) as u32);
load!(lbzux, ea_xu, true, |c, a| c.read8(a) as u32);
load!(lhz, ea_d, false, |c, a| c.read16(a) as u32);
load!(lhzu, ea_du, true, |c, a| c.read16(a) as u32);
load!(lhzx, ea_x, false, |c, a| c.read16(a) as u32);
load!(lhzux, ea_xu, true, |c, a| c.read16(a) as u32);
load!(lha, ea_d, false, |c, a| c.read16(a) as i16 as i32 as u32);
load!(lhau, ea_du, true, |c, a| c.read16(a) as i16 as i32 as u32);
load!(lhax, ea_x, false, |c, a| c.read16(a) as i16 as i32 as u32);
load!(lhaux, ea_xu, true, |c, a| c.read16(a) as i16 as i32 as u32);
load!(lwbrx, ea_x, false, |c, a| c.read32(a).swap_bytes());
load!(lhbrx, ea_x, false, |c, a| c.read16(a).swap_bytes() as u32);
#[inline(always)] pub fn lwarx(c: &mut Cpu, i: u32) { let a = ea_x(c, i); c.reserve = true; c.reserve_addr = a; let v = c.read32(a); c.set_r(f_rd(i), v); }

macro_rules! store {
    ($name:ident, $ea:ident, $upd:expr, |$c:ident, $a:ident, $s:ident| $wr:expr) => {
        #[inline(always)]
        pub fn $name($c: &mut Cpu, i: u32) {
            let $a = $ea($c, i);
            let $s = $c.r(f_rd(i));
            $wr;
            if $upd { $c.set_r(f_ra(i), $a); }
        }
    };
}
store!(stw, ea_d, false, |c, a, s| c.write32(a, s));
store!(stwu, ea_du, true, |c, a, s| c.write32(a, s));
store!(stwx, ea_x, false, |c, a, s| c.write32(a, s));
store!(stwux, ea_xu, true, |c, a, s| c.write32(a, s));
store!(stb, ea_d, false, |c, a, s| c.write8(a, s as u8));
store!(stbu, ea_du, true, |c, a, s| c.write8(a, s as u8));
store!(stbx, ea_x, false, |c, a, s| c.write8(a, s as u8));
store!(stbux, ea_xu, true, |c, a, s| c.write8(a, s as u8));
store!(sth, ea_d, false, |c, a, s| c.write16(a, s as u16));
store!(sthu, ea_du, true, |c, a, s| c.write16(a, s as u16));
store!(sthx, ea_x, false, |c, a, s| c.write16(a, s as u16));
store!(sthux, ea_xu, true, |c, a, s| c.write16(a, s as u16));
store!(stwbrx, ea_x, false, |c, a, s| c.write32(a, s.swap_bytes()));
store!(sthbrx, ea_x, false, |c, a, s| c.write16(a, (s as u16).swap_bytes()));
#[inline(always)] pub fn stwcx_rc(c: &mut Cpu, i: u32) {
    let a = ea_x(c, i);
    let so = c.xer >> 31;
    if c.reserve {
        let s = c.r(f_rd(i)); c.write32(a, s); c.reserve = false; c.set_crf(0, 2 | so);
    } else {
        c.set_crf(0, so);
    }
}
pub fn lmw(c: &mut Cpu, i: u32) {
    let mut a = ea_d(c, i);
    for r in f_rd(i)..32 { let v = c.read32(a); c.set_r(r, v); a = a.wrapping_add(4); }
}
pub fn stmw(c: &mut Cpu, i: u32) {
    let mut a = ea_d(c, i);
    for r in f_rd(i)..32 { let v = c.r(r); c.write32(a, v); a = a.wrapping_add(4); }
}
fn load_string(c: &mut Cpu, i: u32, mut a: u32, n: u32) {
    let mut r = f_rd(i);
    let mut k = 0;
    while k < n {
        if k % 4 == 0 { c.set_r(r, 0); }
        let b = c.read8(a) as u32;
        let sh = 24 - 8 * (k % 4);
        let v = c.r(r) | (b << sh);
        c.set_r(r, v);
        a = a.wrapping_add(1); k += 1;
        if k % 4 == 0 { r = (r + 1) & 31; }
    }
}
fn store_string(c: &mut Cpu, i: u32, mut a: u32, n: u32) {
    let mut r = f_rd(i);
    let mut k = 0;
    while k < n {
        let b = (c.r(r) >> (24 - 8 * (k % 4))) as u8;
        c.write8(a, b);
        a = a.wrapping_add(1); k += 1;
        if k % 4 == 0 { r = (r + 1) & 31; }
    }
}
pub fn lswi(c: &mut Cpu, i: u32) { let a = c.r0(f_ra(i)); let n = if f_rb(i) == 0 { 32 } else { f_rb(i) }; load_string(c, i, a, n); }
pub fn lswx(c: &mut Cpu, i: u32) { let a = ea_x(c, i); let n = c.xer & 0x7F; load_string(c, i, a, n); }
pub fn stswi(c: &mut Cpu, i: u32) { let a = c.r0(f_ra(i)); let n = if f_rb(i) == 0 { 32 } else { f_rb(i) }; store_string(c, i, a, n); }
pub fn stswx(c: &mut Cpu, i: u32) { let a = ea_x(c, i); let n = c.xer & 0x7F; store_string(c, i, a, n); }

// ---------------------------------------------------------------- cache / sync (mostly no-ops)
#[inline(always)] pub fn nop(_c: &mut Cpu, _i: u32) {}
pub fn dcbz(c: &mut Cpu, i: u32) { let a = ea_x(c, i) & !31; for k in 0..8 { c.write32(a + 4 * k, 0); } }
pub fn dcbz_l(c: &mut Cpu, i: u32) { dcbz(c, i) }

// ---------------------------------------------------------------- CR / SPR / MSR
#[inline(always)] pub fn mfcr(c: &mut Cpu, i: u32) { let v = c.cr; c.set_r(f_rd(i), v); }
#[inline(always)] pub fn mtcrf(c: &mut Cpu, i: u32) {
    let crm = (i >> 12) & 0xFF;
    let mut m = 0u32;
    for k in 0..8 { if crm & (0x80 >> k) != 0 { m |= 0xF000_0000 >> (4 * k); } }
    c.cr = (c.cr & !m) | (c.r(f_rd(i)) & m);
}
#[inline(always)] pub fn mcrf(c: &mut Cpu, i: u32) { let v = c.crf(f_crfs(i)); c.set_crf(f_crfd(i), v); }
#[inline(always)] pub fn mcrxr(c: &mut Cpu, i: u32) { c.set_crf(f_crfd(i), c.xer >> 28); c.xer &= 0x0FFF_FFFF; }
macro_rules! cr_logic {
    ($name:ident, |$a:ident, $b:ident| $body:expr) => {
        #[inline(always)]
        pub fn $name(c: &mut Cpu, i: u32) {
            let $a = (c.cr >> (31 - f_ra(i))) & 1;
            let $b = (c.cr >> (31 - f_rb(i))) & 1;
            let v: u32 = ($body) & 1;
            let d = 31 - f_rd(i);
            c.cr = (c.cr & !(1 << d)) | (v << d);
        }
    };
}
cr_logic!(crand, |a, b| a & b);
cr_logic!(crandc, |a, b| a & !b);
cr_logic!(cror, |a, b| a | b);
cr_logic!(crorc, |a, b| a | !b);
cr_logic!(crxor, |a, b| a ^ b);
cr_logic!(crnand, |a, b| !(a & b));
cr_logic!(crnor, |a, b| !(a | b));
cr_logic!(creqv, |a, b| !(a ^ b));

#[inline(always)] pub fn mfspr(c: &mut Cpu, i: u32) { let v = c.read_spr(f_spr(i)); c.set_r(f_rd(i), v); }
#[inline(always)] pub fn mtspr(c: &mut Cpu, i: u32) { let v = c.r(f_rd(i)); c.write_spr(f_spr(i), v); }
#[inline(always)] pub fn mftb(c: &mut Cpu, i: u32) { mfspr(c, i) }
#[inline(always)] pub fn mfmsr(c: &mut Cpu, i: u32) { let v = c.msr; c.set_r(f_rd(i), v); }
pub fn mtmsr(c: &mut Cpu, i: u32) { c.msr = c.r(f_rd(i)); c.force_slice_end(); }
pub fn mfsr(c: &mut Cpu, i: u32) { let v = c.sr[(f_ra(i) & 15) as usize]; c.set_r(f_rd(i), v); }
pub fn mfsrin(c: &mut Cpu, i: u32) { let v = c.sr[(c.r(f_rb(i)) >> 28) as usize]; c.set_r(f_rd(i), v); }
pub fn mtsr(c: &mut Cpu, i: u32) { c.sr[(f_ra(i) & 15) as usize] = c.r(f_rd(i)); }
pub fn mtsrin(c: &mut Cpu, i: u32) { let n = (c.r(f_rb(i)) >> 28) as usize; c.sr[n] = c.r(f_rd(i)); }

// ---------------------------------------------------------------- floating point helpers
pub const DEFAULT_NAN: u64 = 0x7FF8_0000_0000_0000;

/// Exact Gekko single->double load conversion (keeps NaN payloads; no x87/SSE quieting).
#[inline(always)]
pub fn to_double(v: u32) -> f64 {
    let x = v as u64;
    let exp = (x >> 23) & 0xFF;
    let frac = x & 0x007F_FFFF;
    let bits = if exp > 0 && exp < 255 {
        let y = ((exp >> 7) ^ 1) & 1;
        let z = (y << 61) | (y << 60) | (y << 59);
        ((x & 0xC000_0000) << 32) | z | ((x & 0x3FFF_FFFF) << 29)
    } else if exp == 0 && frac != 0 {
        let mut e: u64 = 1023 - 126;
        let mut f = frac;
        loop {
            f <<= 1;
            e -= 1;
            if f & 0x0080_0000 != 0 { break; }
        }
        ((x & 0x8000_0000) << 32) | (e << 52) | ((f & 0x007F_FFFF) << 29)
    } else {
        let y = exp >> 7;
        let z = (y << 61) | (y << 60) | (y << 59);
        ((x & 0xC000_0000) << 32) | z | ((x & 0x3FFF_FFFF) << 29)
    };
    f64::from_bits(bits)
}

/// Exact Gekko double->single store conversion (`stfs`): truncating bit conversion.
#[inline(always)]
pub fn to_single(d: f64) -> u32 {
    let x = d.to_bits();
    let exp = ((x >> 52) & 0x7FF) as u32;
    if exp > 896 || (x & !(1u64 << 63)) == 0 {
        (((x >> 32) & 0xC000_0000) | ((x >> 29) & 0x3FFF_FFFF)) as u32
    } else if exp >= 874 {
        let mut t = 0x8000_0000u32 | ((x & 0x000F_FFFF_FFFF_FFFF) >> 21) as u32;
        t >>= 905 - exp;
        t | ((x >> 32) & 0x8000_0000) as u32
    } else {
        (((x >> 32) & 0xC000_0000) | ((x >> 29) & 0x3FFF_FFFF)) as u32
    }
}

/// Round a double result to single precision (result of single-precision arithmetic).
#[inline(always)]
pub fn round_single(d: f64) -> f64 {
    if d.is_nan() {
        // Keep the payload, as hardware does, instead of the host quieting/sign rules.
        return f64::from_bits(d.to_bits() & 0xFFFF_FFFF_E000_0000);
    }
    (d as f32) as f64
}

/// Gekko multiplies with frC rounded to a 25-bit mantissa in single-precision ops.
#[inline(always)]
pub fn force25(d: f64) -> f64 {
    let x = d.to_bits();
    f64::from_bits((x & 0xFFFF_FFFF_F800_0000).wrapping_add(x & 0x800_0000))
}

/// PowerPC NaN rules: an input NaN propagates (quieted, operand order a, b, c);
/// an invalid operation yields the positive default NaN.
#[inline(always)]
fn nan2(r: f64, a: f64, b: f64) -> f64 {
    if !r.is_nan() { return r; }
    if a.is_nan() { return f64::from_bits(a.to_bits() | 0x0008_0000_0000_0000); }
    if b.is_nan() { return f64::from_bits(b.to_bits() | 0x0008_0000_0000_0000); }
    f64::from_bits(DEFAULT_NAN)
}
#[inline(always)]
fn nan3(r: f64, a: f64, b: f64, c: f64) -> f64 {
    if !r.is_nan() { return r; }
    if a.is_nan() { return f64::from_bits(a.to_bits() | 0x0008_0000_0000_0000); }
    if b.is_nan() { return f64::from_bits(b.to_bits() | 0x0008_0000_0000_0000); }
    if c.is_nan() { return f64::from_bits(c.to_bits() | 0x0008_0000_0000_0000); }
    f64::from_bits(DEFAULT_NAN)
}
#[inline(always)] fn neg_nonnan(r: f64) -> f64 { if r.is_nan() { r } else { -r } }

#[inline(always)] fn fa(c: &Cpu, i: u32) -> f64 { c.fpr[f_ra(i) as usize][0] }
#[inline(always)] fn fb(c: &Cpu, i: u32) -> f64 { c.fpr[f_rb(i) as usize][0] }
#[inline(always)] fn fc(c: &Cpu, i: u32) -> f64 { c.fpr[f_rc(i) as usize][0] }
#[inline(always)] fn set_ps0(c: &mut Cpu, i: u32, v: f64) { c.fpr[f_rd(i) as usize][0] = v; }
#[inline(always)] fn set_both(c: &mut Cpu, i: u32, v: f64) { c.fpr[f_rd(i) as usize] = [v, v]; }
#[inline(always)] fn frc(c: &mut Cpu, i: u32) { if f_rcb(i) { let v = c.fpscr >> 28; c.set_crf(1, v); } }

// ---------------------------------------------------------------- FP load/store
macro_rules! lfs_op {
    ($name:ident, $ea:ident, $upd:expr) => {
        #[inline(always)]
        pub fn $name(c: &mut Cpu, i: u32) {
            let a = $ea(c, i);
            let v = to_double(c.read32(a));
            set_both(c, i, v);
            if $upd { c.set_r(f_ra(i), a); }
        }
    };
}
lfs_op!(lfs, ea_d, false);
lfs_op!(lfsu, ea_du, true);
lfs_op!(lfsx, ea_x, false);
lfs_op!(lfsux, ea_xu, true);
macro_rules! lfd_op {
    ($name:ident, $ea:ident, $upd:expr) => {
        #[inline(always)]
        pub fn $name(c: &mut Cpu, i: u32) {
            let a = $ea(c, i);
            let v = f64::from_bits(c.read64(a));
            set_ps0(c, i, v);
            if $upd { c.set_r(f_ra(i), a); }
        }
    };
}
lfd_op!(lfd, ea_d, false);
lfd_op!(lfdu, ea_du, true);
lfd_op!(lfdx, ea_x, false);
lfd_op!(lfdux, ea_xu, true);
macro_rules! stfs_op {
    ($name:ident, $ea:ident, $upd:expr) => {
        #[inline(always)]
        pub fn $name(c: &mut Cpu, i: u32) {
            let a = $ea(c, i);
            let v = to_single(c.fpr[f_rd(i) as usize][0]);
            c.write32(a, v);
            if $upd { c.set_r(f_ra(i), a); }
        }
    };
}
stfs_op!(stfs, ea_d, false);
stfs_op!(stfsu, ea_du, true);
stfs_op!(stfsx, ea_x, false);
stfs_op!(stfsux, ea_xu, true);
macro_rules! stfd_op {
    ($name:ident, $ea:ident, $upd:expr) => {
        #[inline(always)]
        pub fn $name(c: &mut Cpu, i: u32) {
            let a = $ea(c, i);
            let v = c.fpr[f_rd(i) as usize][0].to_bits();
            c.write64(a, v);
            if $upd { c.set_r(f_ra(i), a); }
        }
    };
}
stfd_op!(stfd, ea_d, false);
stfd_op!(stfdu, ea_du, true);
stfd_op!(stfdx, ea_x, false);
stfd_op!(stfdux, ea_xu, true);
#[inline(always)] pub fn stfiwx(c: &mut Cpu, i: u32) { let a = ea_x(c, i); let v = c.fpr[f_rd(i) as usize][0].to_bits() as u32; c.write32(a, v); }

// ---------------------------------------------------------------- FP arithmetic
#[inline(always)] pub fn fadd(c: &mut Cpu, i: u32) { let (a, b) = (fa(c, i), fb(c, i)); set_ps0(c, i, nan2(a + b, a, b)); frc(c, i); }
#[inline(always)] pub fn fsub(c: &mut Cpu, i: u32) { let (a, b) = (fa(c, i), fb(c, i)); set_ps0(c, i, nan2(a - b, a, b)); frc(c, i); }
#[inline(always)] pub fn fmul(c: &mut Cpu, i: u32) { let (a, b) = (fa(c, i), fc(c, i)); set_ps0(c, i, nan2(a * b, a, b)); frc(c, i); }
#[inline(always)] pub fn fdiv(c: &mut Cpu, i: u32) { let (a, b) = (fa(c, i), fb(c, i)); set_ps0(c, i, nan2(a / b, a, b)); frc(c, i); }
#[inline(always)] pub fn fadds(c: &mut Cpu, i: u32) { let (a, b) = (fa(c, i), fb(c, i)); set_both(c, i, round_single(nan2(a + b, a, b))); frc(c, i); }
#[inline(always)] pub fn fsubs(c: &mut Cpu, i: u32) { let (a, b) = (fa(c, i), fb(c, i)); set_both(c, i, round_single(nan2(a - b, a, b))); frc(c, i); }
#[inline(always)] pub fn fmuls(c: &mut Cpu, i: u32) { let (a, b) = (fa(c, i), force25(fc(c, i))); set_both(c, i, round_single(nan2(a * b, a, b))); frc(c, i); }
#[inline(always)] pub fn fdivs(c: &mut Cpu, i: u32) { let (a, b) = (fa(c, i), fb(c, i)); set_both(c, i, round_single(nan2(a / b, a, b))); frc(c, i); }

#[inline(always)] pub fn fmadd(c: &mut Cpu, i: u32) { let (a, b, cc) = (fa(c, i), fb(c, i), fc(c, i)); set_ps0(c, i, nan3(a.mul_add(cc, b), a, b, cc)); frc(c, i); }
#[inline(always)] pub fn fmsub(c: &mut Cpu, i: u32) { let (a, b, cc) = (fa(c, i), fb(c, i), fc(c, i)); set_ps0(c, i, nan3(a.mul_add(cc, -b), a, b, cc)); frc(c, i); }
#[inline(always)] pub fn fnmadd(c: &mut Cpu, i: u32) { let (a, b, cc) = (fa(c, i), fb(c, i), fc(c, i)); set_ps0(c, i, neg_nonnan(nan3(a.mul_add(cc, b), a, b, cc))); frc(c, i); }
#[inline(always)] pub fn fnmsub(c: &mut Cpu, i: u32) { let (a, b, cc) = (fa(c, i), fb(c, i), fc(c, i)); set_ps0(c, i, neg_nonnan(nan3(a.mul_add(cc, -b), a, b, cc))); frc(c, i); }
#[inline(always)] pub fn fmadds(c: &mut Cpu, i: u32) { let (a, b, cc) = (fa(c, i), fb(c, i), force25(fc(c, i))); set_both(c, i, round_single(nan3(a.mul_add(cc, b), a, b, cc))); frc(c, i); }
#[inline(always)] pub fn fmsubs(c: &mut Cpu, i: u32) { let (a, b, cc) = (fa(c, i), fb(c, i), force25(fc(c, i))); set_both(c, i, round_single(nan3(a.mul_add(cc, -b), a, b, cc))); frc(c, i); }
#[inline(always)] pub fn fnmadds(c: &mut Cpu, i: u32) { let (a, b, cc) = (fa(c, i), fb(c, i), force25(fc(c, i))); set_both(c, i, round_single(neg_nonnan(nan3(a.mul_add(cc, b), a, b, cc)))); frc(c, i); }
#[inline(always)] pub fn fnmsubs(c: &mut Cpu, i: u32) { let (a, b, cc) = (fa(c, i), fb(c, i), force25(fc(c, i))); set_both(c, i, round_single(neg_nonnan(nan3(a.mul_add(cc, -b), a, b, cc)))); frc(c, i); }

#[inline(always)] pub fn fmr(c: &mut Cpu, i: u32) { let v = fb(c, i); set_ps0(c, i, v); frc(c, i); }
#[inline(always)] pub fn fneg(c: &mut Cpu, i: u32) { let v = f64::from_bits(fb(c, i).to_bits() ^ (1 << 63)); set_ps0(c, i, v); frc(c, i); }
#[inline(always)] pub fn fabs_(c: &mut Cpu, i: u32) { let v = f64::from_bits(fb(c, i).to_bits() & !(1 << 63)); set_ps0(c, i, v); frc(c, i); }
#[inline(always)] pub fn fnabs(c: &mut Cpu, i: u32) { let v = f64::from_bits(fb(c, i).to_bits() | (1 << 63)); set_ps0(c, i, v); frc(c, i); }
#[inline(always)] pub fn fsel(c: &mut Cpu, i: u32) { let a = fa(c, i); let v = if a >= 0.0 { fc(c, i) } else { fb(c, i) }; set_ps0(c, i, v); frc(c, i); }
#[inline(always)] pub fn frsp(c: &mut Cpu, i: u32) { let v = round_single(fb(c, i)); set_both(c, i, v); frc(c, i); }
#[inline(always)] pub fn fres(c: &mut Cpu, i: u32) { let v = round_single(approx_recip(fb(c, i))); set_both(c, i, v); frc(c, i); }
#[inline(always)] pub fn frsqrte(c: &mut Cpu, i: u32) { let v = approx_rsqrt(fb(c, i)); set_ps0(c, i, v); frc(c, i); }

fn fcti(c: &mut Cpu, i: u32, mode: u32) {
    let b = fb(c, i);
    let v: u32 = if b.is_nan() {
        0x8000_0000
    } else {
        let r = match mode {
            0 => b.round_ties_even(),
            1 => b.trunc(),
            2 => b.ceil(),
            _ => b.floor(),
        };
        if r >= 2147483647.0 { 0x7FFF_FFFF } else if r <= -2147483648.0 { 0x8000_0000 } else { r as i32 as u32 }
    };
    let mut bits = 0xFFF8_0000_0000_0000u64 | v as u64;
    if v == 0 && b.is_sign_negative() { bits |= 0x1_0000_0000; }
    set_ps0(c, i, f64::from_bits(bits));
    frc(c, i);
}
pub fn fctiw(c: &mut Cpu, i: u32) { let m = c.fpscr & 3; fcti(c, i, m) }
pub fn fctiwz(c: &mut Cpu, i: u32) { fcti(c, i, 1) }

#[inline(always)]
fn fcmp_flags(c: &mut Cpu, a: f64, b: f64) -> u32 {
    let f = if a.is_nan() || b.is_nan() { 1 } else if a < b { 8 } else if a > b { 4 } else { 2 };
    c.fpscr = (c.fpscr & !0xF000) | (f << 12);
    f
}
#[inline(always)] pub fn fcmpu(c: &mut Cpu, i: u32) { let (a, b) = (fa(c, i), fb(c, i)); let f = fcmp_flags(c, a, b); c.set_crf(f_crfd(i), f); }
#[inline(always)] pub fn fcmpo(c: &mut Cpu, i: u32) { fcmpu(c, i) }

pub fn mffs(c: &mut Cpu, i: u32) { let v = f64::from_bits(0xFFF8_0000_0000_0000 | c.fpscr as u64); set_ps0(c, i, v); frc(c, i); }
pub fn mtfsf(c: &mut Cpu, i: u32) {
    let fm = (i >> 17) & 0xFF;
    let mut m = 0u32;
    for k in 0..8 { if fm & (1 << k) != 0 { m |= 0xF << (4 * k); } }
    c.fpscr = (c.fpscr & !m) | (fb(c, i).to_bits() as u32 & m);
    frc(c, i);
}
pub fn mtfsfi(c: &mut Cpu, i: u32) {
    let fld = f_crfd(i); let imm = (i >> 12) & 0xF; let sh = 28 - 4 * fld;
    c.fpscr = (c.fpscr & !(0xF << sh)) | (imm << sh); frc(c, i);
}
pub fn mtfsb0(c: &mut Cpu, i: u32) { c.fpscr &= !(0x8000_0000 >> f_rd(i)); frc(c, i); }
pub fn mtfsb1(c: &mut Cpu, i: u32) { c.fpscr |= 0x8000_0000 >> f_rd(i); frc(c, i); }
pub fn mcrfs(c: &mut Cpu, i: u32) {
    let sh = 28 - 4 * f_crfs(i);
    let v = (c.fpscr >> sh) & 0xF;
    c.set_crf(f_crfd(i), v);
    c.fpscr &= !((0x9FF8_0700 & (0xF << sh)) ); // clear exception bits copied
}

// ---------------------------------------------------------------- reciprocal estimate tables (match hardware)
const RSQRTE: [(u32, u32); 32] = [
    (0x3ffa000, 0x7a4), (0x3c29000, 0x700), (0x38aa000, 0x670), (0x3572000, 0x5f2),
    (0x3279000, 0x584), (0x2fb7000, 0x524), (0x2d26000, 0x4cc), (0x2ac0000, 0x47e),
    (0x2881000, 0x43a), (0x2665000, 0x3fa), (0x2468000, 0x3c2), (0x2287000, 0x38e),
    (0x20c1000, 0x35e), (0x1f12000, 0x332), (0x1d79000, 0x30a), (0x1bf4000, 0x2e6),
    (0x1a7e800, 0x568), (0x17cb800, 0x4f3), (0x1552800, 0x48d), (0x130c000, 0x435),
    (0x10f2000, 0x3e7), (0x0eff000, 0x3a2), (0x0d2e000, 0x365), (0x0b7c000, 0x32e),
    (0x09e5000, 0x2fc), (0x0867000, 0x2d0), (0x06ff000, 0x2a8), (0x05ab800, 0x283),
    (0x046a000, 0x261), (0x0339800, 0x243), (0x0218800, 0x226), (0x0105800, 0x20b),
];
const RES: [(u32, u32); 32] = [
    (0x7ff800, 0x3e1), (0x783800, 0x3a7), (0x70ea00, 0x371), (0x6a0800, 0x340),
    (0x638800, 0x313), (0x5d6200, 0x2ea), (0x579000, 0x2c4), (0x520800, 0x2a0),
    (0x4cc800, 0x27f), (0x47ca00, 0x261), (0x430800, 0x245), (0x3e8000, 0x22a),
    (0x3a2c00, 0x212), (0x360800, 0x1fb), (0x321400, 0x1e5), (0x2e4a00, 0x1d1),
    (0x2aa800, 0x1be), (0x272c00, 0x1ac), (0x23d600, 0x19b), (0x209e00, 0x18b),
    (0x1d8800, 0x17c), (0x1a9000, 0x16e), (0x17ae00, 0x15b), (0x14f800, 0x15b),
    (0x124400, 0x143), (0x0fbe00, 0x143), (0x0d3800, 0x12d), (0x0ade00, 0x12d),
    (0x088400, 0x11a), (0x065000, 0x11a), (0x041c00, 0x108), (0x020c00, 0x106),
];

pub fn approx_rsqrt(val: f64) -> f64 {
    let bits = val.to_bits() as i64;
    let mut mantissa = bits & ((1i64 << 52) - 1);
    let sign = bits & (1i64 << 63);
    let mut exponent = bits & (0x7FFi64 << 52);
    if mantissa == 0 && exponent == 0 {
        return if sign != 0 { f64::NEG_INFINITY } else { f64::INFINITY };
    }
    if exponent == 0x7FFi64 << 52 {
        if mantissa == 0 { return if sign != 0 { f64::from_bits(DEFAULT_NAN) } else { 0.0 }; }
        return f64::from_bits(val.to_bits() | 0x0008_0000_0000_0000);
    }
    if sign != 0 { return f64::from_bits(DEFAULT_NAN); }
    if exponent == 0 {
        loop {
            exponent -= 1i64 << 52;
            mantissa <<= 1;
            if mantissa & (1i64 << 52) != 0 { break; }
        }
        mantissa &= (1i64 << 52) - 1;
        exponent += 1i64 << 52;
    }
    let odd = exponent & (1i64 << 52) == 0;
    let exponent = ((0x3FFi64 << 52) - ((exponent - (0x3FEi64 << 52)) / 2)) & (0x7FFi64 << 52);
    let i = (mantissa >> 37) as i32;
    let (base, dec) = RSQRTE[(i / 2048 + if odd { 16 } else { 0 }) as usize];
    let out = sign | exponent | (((base as i64) - (dec as i64) * ((i % 2048) as i64)) << 26);
    f64::from_bits(out as u64)
}

pub fn approx_recip(val: f64) -> f64 {
    let bits = val.to_bits() as i64;
    let mantissa = bits & ((1i64 << 52) - 1);
    let sign = bits & (1i64 << 63);
    let exponent = bits & (0x7FFi64 << 52);
    if mantissa == 0 && exponent == 0 { return f64::INFINITY.copysign(val); }
    if exponent == 0x7FFi64 << 52 {
        if mantissa == 0 { return 0.0f64.copysign(val); }
        return f64::from_bits(val.to_bits() | 0x0008_0000_0000_0000);
    }
    if exponent < (895i64 << 52) { return (f32::MAX as f64).copysign(val); }
    if exponent >= (1149i64 << 52) { return 0.0f64.copysign(val); }
    let exponent = (0x7FDi64 << 52) - exponent;
    let i = (mantissa >> 37) as i32;
    let (base, dec) = RES[(i / 1024) as usize];
    let out = sign | exponent | (((base as i64) - ((dec as i64) * ((i % 1024) as i64) + 1) / 2) << 29);
    f64::from_bits(out as u64)
}

// ---------------------------------------------------------------- paired singles
#[inline(always)] fn pa(c: &Cpu, i: u32) -> [f64; 2] { c.fpr[f_ra(i) as usize] }
#[inline(always)] fn pb(c: &Cpu, i: u32) -> [f64; 2] { c.fpr[f_rb(i) as usize] }
#[inline(always)] fn pc_(c: &Cpu, i: u32) -> [f64; 2] { c.fpr[f_rc(i) as usize] }
#[inline(always)] fn set_ps(c: &mut Cpu, i: u32, v0: f64, v1: f64) { c.fpr[f_rd(i) as usize] = [v0, v1]; frc(c, i); }

macro_rules! ps2 {
    ($name:ident, |$a:ident, $b:ident| $e:expr) => {
        #[inline(always)]
        pub fn $name(c: &mut Cpu, i: u32) {
            let (a, b) = (pa(c, i), pb(c, i));
            let r0 = { let ($a, $b) = (a[0], b[0]); round_single(nan2($e, $a, $b)) };
            let r1 = { let ($a, $b) = (a[1], b[1]); round_single(nan2($e, $a, $b)) };
            set_ps(c, i, r0, r1);
        }
    };
}
ps2!(ps_add, |x, y| x + y);
ps2!(ps_sub, |x, y| x - y);
ps2!(ps_div, |x, y| x / y);
#[inline(always)] pub fn ps_mul(c: &mut Cpu, i: u32) {
    let (a, cc) = (pa(c, i), pc_(c, i));
    let r0 = round_single(nan2(a[0] * force25(cc[0]), a[0], cc[0]));
    let r1 = round_single(nan2(a[1] * force25(cc[1]), a[1], cc[1]));
    set_ps(c, i, r0, r1);
}
#[inline(always)] pub fn ps_muls0(c: &mut Cpu, i: u32) {
    let (a, cc) = (pa(c, i), force25(pc_(c, i)[0]));
    let r0 = round_single(nan2(a[0] * cc, a[0], cc));
    let r1 = round_single(nan2(a[1] * cc, a[1], cc));
    set_ps(c, i, r0, r1);
}
#[inline(always)] pub fn ps_muls1(c: &mut Cpu, i: u32) {
    let (a, cc) = (pa(c, i), force25(pc_(c, i)[1]));
    let r0 = round_single(nan2(a[0] * cc, a[0], cc));
    let r1 = round_single(nan2(a[1] * cc, a[1], cc));
    set_ps(c, i, r0, r1);
}
macro_rules! ps_fma {
    ($name:ident, $c0:expr, $c1:expr, $negb:expr, $negr:expr) => {
        #[inline(always)]
        pub fn $name(c: &mut Cpu, i: u32) {
            let (a, b, cr) = (pa(c, i), pb(c, i), pc_(c, i));
            let cs: [f64; 2] = [force25(cr[$c0]), force25(cr[$c1])];
            let mut r = [0.0; 2];
            for k in 0..2 {
                let bb = if $negb { -b[k] } else { b[k] };
                let mut v = nan3(a[k].mul_add(cs[k], bb), a[k], b[k], cs[k]);
                if $negr { v = neg_nonnan(v); }
                r[k] = round_single(v);
            }
            set_ps(c, i, r[0], r[1]);
        }
    };
}
ps_fma!(ps_madd, 0, 1, false, false);
ps_fma!(ps_msub, 0, 1, true, false);
ps_fma!(ps_nmadd, 0, 1, false, true);
ps_fma!(ps_nmsub, 0, 1, true, true);
ps_fma!(ps_madds0, 0, 0, false, false);
ps_fma!(ps_madds1, 1, 1, false, false);
#[inline(always)] pub fn ps_sum0(c: &mut Cpu, i: u32) {
    let (a, b, cc) = (pa(c, i), pb(c, i), pc_(c, i));
    let r0 = round_single(nan2(a[0] + b[1], a[0], b[1]));
    let r1 = round_single(cc[1]);
    set_ps(c, i, r0, r1);
}
#[inline(always)] pub fn ps_sum1(c: &mut Cpu, i: u32) {
    let (a, b, cc) = (pa(c, i), pb(c, i), pc_(c, i));
    let r0 = round_single(cc[0]);
    let r1 = round_single(nan2(a[0] + b[1], a[0], b[1]));
    set_ps(c, i, r0, r1);
}
#[inline(always)] pub fn ps_sel(c: &mut Cpu, i: u32) {
    let (a, b, cc) = (pa(c, i), pb(c, i), pc_(c, i));
    let r0 = if a[0] >= 0.0 { cc[0] } else { b[0] };
    let r1 = if a[1] >= 0.0 { cc[1] } else { b[1] };
    set_ps(c, i, r0, r1);
}
#[inline(always)] pub fn ps_res(c: &mut Cpu, i: u32) { let b = pb(c, i); set_ps(c, i, round_single(approx_recip(b[0])), round_single(approx_recip(b[1]))); }
#[inline(always)] pub fn ps_rsqrte(c: &mut Cpu, i: u32) { let b = pb(c, i); set_ps(c, i, round_single(approx_rsqrt(b[0])), round_single(approx_rsqrt(b[1]))); }
#[inline(always)] pub fn ps_neg(c: &mut Cpu, i: u32) { let b = pb(c, i); set_ps(c, i, f64::from_bits(b[0].to_bits() ^ (1 << 63)), f64::from_bits(b[1].to_bits() ^ (1 << 63))); }
#[inline(always)] pub fn ps_abs(c: &mut Cpu, i: u32) { let b = pb(c, i); set_ps(c, i, f64::from_bits(b[0].to_bits() & !(1 << 63)), f64::from_bits(b[1].to_bits() & !(1 << 63))); }
#[inline(always)] pub fn ps_nabs(c: &mut Cpu, i: u32) { let b = pb(c, i); set_ps(c, i, f64::from_bits(b[0].to_bits() | (1 << 63)), f64::from_bits(b[1].to_bits() | (1 << 63))); }
#[inline(always)] pub fn ps_mr(c: &mut Cpu, i: u32) { let b = pb(c, i); set_ps(c, i, b[0], b[1]); }
#[inline(always)] pub fn ps_merge00(c: &mut Cpu, i: u32) { let (a, b) = (pa(c, i), pb(c, i)); set_ps(c, i, a[0], b[0]); }
#[inline(always)] pub fn ps_merge01(c: &mut Cpu, i: u32) { let (a, b) = (pa(c, i), pb(c, i)); set_ps(c, i, a[0], b[1]); }
#[inline(always)] pub fn ps_merge10(c: &mut Cpu, i: u32) { let (a, b) = (pa(c, i), pb(c, i)); set_ps(c, i, a[1], b[0]); }
#[inline(always)] pub fn ps_merge11(c: &mut Cpu, i: u32) { let (a, b) = (pa(c, i), pb(c, i)); set_ps(c, i, a[1], b[1]); }
#[inline(always)] pub fn ps_cmpu0(c: &mut Cpu, i: u32) { let (a, b) = (pa(c, i)[0], pb(c, i)[0]); let f = fcmp_flags(c, a, b); c.set_crf(f_crfd(i), f); }
#[inline(always)] pub fn ps_cmpo0(c: &mut Cpu, i: u32) { ps_cmpu0(c, i) }
#[inline(always)] pub fn ps_cmpu1(c: &mut Cpu, i: u32) { let (a, b) = (pa(c, i)[1], pb(c, i)[1]); let f = fcmp_flags(c, a, b); c.set_crf(f_crfd(i), f); }
#[inline(always)] pub fn ps_cmpo1(c: &mut Cpu, i: u32) { ps_cmpu1(c, i) }

// Quantized load/store.
#[inline(always)]
fn scale_pow(s: u32) -> f32 {
    // 6-bit signed exponent.
    let e = ((s as i32) << 26) >> 26;
    f32::from_bits(((127 + e) as u32) << 23)
}
#[inline(always)]
fn psq_load(c: &mut Cpu, rd: u32, ea: u32, w: bool, gqr_i: u32) {
    let gqr = c.spr[(SPR_GQR0 + gqr_i) as usize];
    let ty = (gqr >> 16) & 7;
    let scale = scale_pow(((gqr >> 24) & 0x3F).wrapping_neg() & 0x3F);
    let n = if w { 1 } else { 2 };
    let mut v = [1.0f64; 2];
    for k in 0..n {
        v[k] = match ty {
            4 => (c.read8(ea + k as u32) as f32 * scale) as f64,
            5 => (c.read16(ea + 2 * k as u32) as f32 * scale) as f64,
            6 => (c.read8(ea + k as u32) as i8 as f32 * scale) as f64,
            7 => (c.read16(ea + 2 * k as u32) as i16 as f32 * scale) as f64,
            _ => to_double(c.read32(ea + 4 * k as u32)),
        };
    }
    c.fpr[rd as usize] = v;
}
#[inline(always)]
fn psq_store(c: &mut Cpu, rs: u32, ea: u32, w: bool, gqr_i: u32) {
    let gqr = c.spr[(SPR_GQR0 + gqr_i) as usize];
    let ty = gqr & 7;
    let scale = scale_pow((gqr >> 8) & 0x3F);
    let n = if w { 1 } else { 2 };
    let v = c.fpr[rs as usize];
    for k in 0..n {
        let f = v[k] as f32 * scale; // `as` from float to int saturates and truncates toward zero.
        match ty {
            4 => c.write8(ea + k as u32, f as u8),
            5 => c.write16(ea + 2 * k as u32, f as u16),
            6 => c.write8(ea + k as u32, f as i8 as u8),
            7 => c.write16(ea + 2 * k as u32, f as i16 as u16),
            _ => { let s = to_single(v[k]); c.write32(ea + 4 * k as u32, s) }
        }
    }
}
#[inline(always)] fn psq_d(i: u32) -> u32 { (((i & 0xFFF) as i32) << 20 >> 20) as u32 }
#[inline(always)] pub fn psq_l(c: &mut Cpu, i: u32) { let ea = c.r0(f_ra(i)).wrapping_add(psq_d(i)); psq_load(c, f_rd(i), ea, i & 0x8000 != 0, (i >> 12) & 7); }
#[inline(always)] pub fn psq_lu(c: &mut Cpu, i: u32) { let ea = c.r(f_ra(i)).wrapping_add(psq_d(i)); psq_load(c, f_rd(i), ea, i & 0x8000 != 0, (i >> 12) & 7); c.set_r(f_ra(i), ea); }
#[inline(always)] pub fn psq_st(c: &mut Cpu, i: u32) { let ea = c.r0(f_ra(i)).wrapping_add(psq_d(i)); psq_store(c, f_rd(i), ea, i & 0x8000 != 0, (i >> 12) & 7); }
#[inline(always)] pub fn psq_stu(c: &mut Cpu, i: u32) { let ea = c.r(f_ra(i)).wrapping_add(psq_d(i)); psq_store(c, f_rd(i), ea, i & 0x8000 != 0, (i >> 12) & 7); c.set_r(f_ra(i), ea); }
#[inline(always)] pub fn psq_lx(c: &mut Cpu, i: u32) { let ea = ea_x(c, i); psq_load(c, f_rd(i), ea, i & 0x400 != 0, (i >> 7) & 7); }
#[inline(always)] pub fn psq_lux(c: &mut Cpu, i: u32) { let ea = ea_xu(c, i); psq_load(c, f_rd(i), ea, i & 0x400 != 0, (i >> 7) & 7); c.set_r(f_ra(i), ea); }
#[inline(always)] pub fn psq_stx(c: &mut Cpu, i: u32) { let ea = ea_x(c, i); psq_store(c, f_rd(i), ea, i & 0x400 != 0, (i >> 7) & 7); }
#[inline(always)] pub fn psq_stux(c: &mut Cpu, i: u32) { let ea = ea_xu(c, i); psq_store(c, f_rd(i), ea, i & 0x400 != 0, (i >> 7) & 7); c.set_r(f_ra(i), ea); }

// ---------------------------------------------------------------- branch condition helper
/// Evaluate a `bc`-family condition (decrementing CTR when BO says so).
#[inline(always)]
pub fn bc_cond(c: &mut Cpu, bo: u32, bi: u32) -> bool {
    let ctr_ok = if bo & 4 == 0 {
        c.ctr = c.ctr.wrapping_sub(1);
        (c.ctr != 0) ^ (bo & 2 != 0)
    } else {
        true
    };
    let cond_ok = bo & 16 != 0 || (((c.cr >> (31 - bi)) & 1) != 0) == (bo & 8 != 0);
    ctr_ok && cond_ok
}
