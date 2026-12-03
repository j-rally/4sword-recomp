//! ARM7TDMI interpreter (ARMv4T: ARM and Thumb states).
//!
//! `pc` is the address of the next instruction to execute. While an instruction runs, `r[15]`
//! reads as its address + 8 (ARM) or + 4 (Thumb), as on the real pipeline.

use crate::bus::Bus;

pub const MODE_USR: u32 = 0x10;
pub const MODE_FIQ: u32 = 0x11;
pub const MODE_IRQ: u32 = 0x12;
pub const MODE_SVC: u32 = 0x13;
pub const MODE_ABT: u32 = 0x17;
pub const MODE_UND: u32 = 0x1B;
pub const MODE_SYS: u32 = 0x1F;

const F_N: u32 = 1 << 31;
const F_Z: u32 = 1 << 30;
const F_C: u32 = 1 << 29;
const F_V: u32 = 1 << 28;
const F_I: u32 = 1 << 7;
const F_T: u32 = 1 << 5;

fn bank(mode: u32) -> usize {
    match mode {
        MODE_FIQ => 1,
        MODE_IRQ => 2,
        MODE_SVC => 3,
        MODE_ABT => 4,
        MODE_UND => 5,
        _ => 0,
    }
}

#[derive(Clone)]
pub struct Arm {
    pub r: [u32; 16],
    pub cpsr: u32,
    pub spsr: u32,
    pub pc: u32,
    bank_r13: [u32; 6],
    bank_r14: [u32; 6],
    bank_spsr: [u32; 6],
    fiq_r8: [u32; 5],
    usr_r8: [u32; 5],
    /// Set when an instruction wrote r15 (the next `pc` is already set).
    branched: bool,
    /// Unknown instructions seen (for diagnostics).
    pub undefined: u32,
}

impl Default for Arm {
    fn default() -> Self {
        Arm {
            r: [0; 16],
            cpsr: MODE_SYS,
            spsr: 0,
            pc: 0,
            bank_r13: [0; 6],
            bank_r14: [0; 6],
            bank_spsr: [0; 6],
            fiq_r8: [0; 5],
            usr_r8: [0; 5],
            branched: false,
            undefined: 0,
        }
    }
}

#[inline]
fn add_flags(a: u32, b: u32, c: u32) -> (u32, bool, bool) {
    let r = (a as u64) + (b as u64) + (c as u64);
    let res = r as u32;
    let carry = r > 0xFFFF_FFFF;
    let v = (!(a ^ b) & (a ^ res)) >> 31 != 0;
    (res, carry, v)
}

impl Arm {
    pub fn thumb(&self) -> bool {
        self.cpsr & F_T != 0
    }
    fn flag(&self, f: u32) -> bool {
        self.cpsr & f != 0
    }
    fn set_flag(&mut self, f: u32, on: bool) {
        if on {
            self.cpsr |= f
        } else {
            self.cpsr &= !f
        }
    }
    fn set_nz(&mut self, v: u32) {
        self.set_flag(F_N, v >> 31 != 0);
        self.set_flag(F_Z, v == 0);
    }

    /// Switch register banks for a mode change (cpsr's mode bits are updated by the caller).
    fn switch_bank(&mut self, old: u32, new: u32) {
        let (ob, nb) = (bank(old & 0x1F), bank(new & 0x1F));
        if ob == nb {
            return;
        }
        self.bank_r13[ob] = self.r[13];
        self.bank_r14[ob] = self.r[14];
        self.bank_spsr[ob] = self.spsr;
        if ob == 1 {
            self.fiq_r8.copy_from_slice(&self.r[8..13]);
            self.r[8..13].copy_from_slice(&self.usr_r8);
        }
        if nb == 1 {
            self.usr_r8.copy_from_slice(&self.r[8..13]);
            self.r[8..13].copy_from_slice(&self.fiq_r8);
        }
        self.r[13] = self.bank_r13[nb];
        self.r[14] = self.bank_r14[nb];
        self.spsr = self.bank_spsr[nb];
    }

    pub fn set_cpsr(&mut self, v: u32) {
        self.switch_bank(self.cpsr, v);
        self.cpsr = v;
    }

    /// Set the stack pointer of another mode (boot setup).
    pub fn set_banked_sp(&mut self, mode: u32, sp: u32) {
        if bank(mode) == bank(self.cpsr & 0x1F) {
            self.r[13] = sp;
        } else {
            self.bank_r13[bank(mode)] = sp;
        }
    }

    fn write_pc(&mut self, v: u32) {
        self.pc = if self.thumb() { v & !1 } else { v & !3 };
        self.branched = true;
    }
    fn set_reg(&mut self, n: usize, v: u32) {
        if n == 15 {
            self.write_pc(v);
        } else {
            self.r[n] = v;
        }
    }

    /// Take the IRQ exception (the caller checked that it is pending and unmasked).
    pub fn irq(&mut self) {
        let ret = self.pc.wrapping_add(4);
        let old = self.cpsr;
        self.set_cpsr((old & !0x3F) | MODE_IRQ | F_I);
        self.spsr = old;
        self.r[14] = ret;
        self.pc = 0x18;
    }

    pub fn irq_enabled(&self) -> bool {
        self.cpsr & F_I == 0
    }

    fn cond(&self, c: u32) -> bool {
        let (n, z, cf, v) = (self.flag(F_N), self.flag(F_Z), self.flag(F_C), self.flag(F_V));
        match c {
            0 => z,
            1 => !z,
            2 => cf,
            3 => !cf,
            4 => n,
            5 => !n,
            6 => v,
            7 => !v,
            8 => cf && !z,
            9 => !cf || z,
            10 => n == v,
            11 => n != v,
            12 => !z && n == v,
            13 => z || n != v,
            14 => true,
            _ => false,
        }
    }

    /// Run one instruction. Returns the cycles it took (memory waits included).
    pub fn step(&mut self, bus: &mut Bus) -> u32 {
        bus.wait = 0;
        self.branched = false;
        let a = self.pc;
        if self.thumb() {
            let i = bus.read16(a) as u32;
            self.r[15] = a.wrapping_add(4);
            self.pc = a.wrapping_add(2);
            self.thumb_exec(bus, i);
        } else {
            let i = bus.read32(a);
            self.r[15] = a.wrapping_add(8);
            self.pc = a.wrapping_add(4);
            if self.cond(i >> 28) {
                self.arm_exec(bus, i);
            }
        }
        let extra = if self.branched { 2 } else { 0 };
        1 + bus.wait + extra
    }

    // ---------------- barrel shifter ----------------

    /// Shift by an immediate amount (encoding semantics: 0 means 32 for LSR/ASR, RRX for ROR).
    fn shift_imm(&self, v: u32, ty: u32, amt: u32) -> (u32, bool) {
        let c = self.flag(F_C);
        match ty {
            0 => {
                if amt == 0 {
                    (v, c)
                } else {
                    (v << amt, (v >> (32 - amt)) & 1 != 0)
                }
            }
            1 => {
                if amt == 0 {
                    (0, v >> 31 != 0)
                } else {
                    (v >> amt, (v >> (amt - 1)) & 1 != 0)
                }
            }
            2 => {
                if amt == 0 {
                    (((v as i32) >> 31) as u32, v >> 31 != 0)
                } else {
                    (((v as i32) >> amt) as u32, (v >> (amt - 1)) & 1 != 0)
                }
            }
            _ => {
                if amt == 0 {
                    (((c as u32) << 31) | (v >> 1), v & 1 != 0)
                } else {
                    (v.rotate_right(amt), (v >> (amt - 1)) & 1 != 0)
                }
            }
        }
    }

    /// Shift by a register amount (bottom byte; 0 leaves the value and carry alone).
    fn shift_reg(&self, v: u32, ty: u32, amt: u32) -> (u32, bool) {
        let c = self.flag(F_C);
        if amt == 0 {
            return (v, c);
        }
        match ty {
            0 => match amt {
                1..=31 => (v << amt, (v >> (32 - amt)) & 1 != 0),
                32 => (0, v & 1 != 0),
                _ => (0, false),
            },
            1 => match amt {
                1..=31 => (v >> amt, (v >> (amt - 1)) & 1 != 0),
                32 => (0, v >> 31 != 0),
                _ => (0, false),
            },
            2 => {
                if amt >= 32 {
                    (((v as i32) >> 31) as u32, v >> 31 != 0)
                } else {
                    (((v as i32) >> amt) as u32, (v >> (amt - 1)) & 1 != 0)
                }
            }
            _ => {
                let r = amt & 31;
                if r == 0 {
                    (v, v >> 31 != 0)
                } else {
                    (v.rotate_right(r), (v >> (r - 1)) & 1 != 0)
                }
            }
        }
    }

    // ---------------- ARM ----------------

    fn arm_exec(&mut self, bus: &mut Bus, i: u32) {
        match (i >> 25) & 7 {
            0 => {
                if i & 0x0FFF_FFF0 == 0x012F_FF10 {
                    // BX
                    let t = self.r[(i & 15) as usize];
                    self.set_flag(F_T, t & 1 != 0);
                    self.write_pc(t);
                } else if i & 0x0FC0_00F0 == 0x0000_0090 {
                    self.arm_mul(i);
                } else if i & 0x0F80_00F0 == 0x0080_0090 {
                    self.arm_mull(i);
                } else if i & 0x0FB0_0FF0 == 0x0100_0090 {
                    self.arm_swp(bus, i);
                } else if i & 0x0E00_0090 == 0x0000_0090 {
                    self.arm_halfword(bus, i);
                } else if i & 0x0FBF_0FFF == 0x010F_0000 {
                    // MRS
                    let v = if i & (1 << 22) != 0 { self.spsr } else { self.cpsr };
                    self.r[((i >> 12) & 15) as usize] = v;
                } else if i & 0x0FB0_FFF0 == 0x0120_F000 {
                    let v = self.r[(i & 15) as usize];
                    self.arm_msr(i, v);
                } else {
                    self.arm_dp(i);
                }
            }
            1 => {
                if i & 0x0FB0_F000 == 0x0320_F000 {
                    let v = (i & 0xFF).rotate_right(((i >> 8) & 15) * 2);
                    self.arm_msr(i, v);
                } else {
                    self.arm_dp(i);
                }
            }
            2 | 3 => {
                if i & (1 << 25) != 0 && i & 0x10 != 0 {
                    self.undefined += 1;
                } else {
                    self.arm_ldr_str(bus, i);
                }
            }
            4 => self.arm_ldm_stm(bus, i),
            5 => {
                let off = (((i & 0x00FF_FFFF) << 8) as i32 >> 6) as u32;
                if i & (1 << 24) != 0 {
                    self.r[14] = self.pc;
                }
                self.write_pc(self.r[15].wrapping_add(off));
            }
            7 if i & (1 << 24) != 0 => {
                crate::bios::swi(self, bus, (i >> 16) & 0xFF);
            }
            _ => self.undefined += 1,
        }
    }

    fn arm_msr(&mut self, i: u32, v: u32) {
        let mut mask = 0u32;
        if i & (1 << 19) != 0 {
            mask |= 0xFF00_0000;
        }
        if i & (1 << 16) != 0 && self.cpsr & 0x1F != MODE_USR {
            mask |= 0xFF;
        }
        if i & (1 << 22) != 0 {
            self.spsr = (self.spsr & !mask) | (v & mask);
        } else {
            let n = (self.cpsr & !mask) | (v & mask);
            self.set_cpsr(n);
        }
    }

    fn arm_dp(&mut self, i: u32) {
        let op = (i >> 21) & 15;
        let s = i & (1 << 20) != 0;
        let rn = ((i >> 16) & 15) as usize;
        let rd = ((i >> 12) & 15) as usize;
        let (op2, sc) = if i & (1 << 25) != 0 {
            let rot = ((i >> 8) & 15) * 2;
            let v = (i & 0xFF).rotate_right(rot);
            (v, if rot == 0 { self.flag(F_C) } else { v >> 31 != 0 })
        } else {
            let rm = (i & 15) as usize;
            let ty = (i >> 5) & 3;
            if i & 0x10 != 0 {
                let amt = self.r[((i >> 8) & 15) as usize] & 0xFF;
                let mut v = self.r[rm];
                if rm == 15 {
                    v = v.wrapping_add(4);
                }
                self.shift_reg(v, ty, amt)
            } else {
                self.shift_imm(self.r[rm], ty, (i >> 7) & 31)
            }
        };
        let mut a = self.r[rn];
        if rn == 15 && i & (1 << 25) == 0 && i & 0x10 != 0 {
            a = a.wrapping_add(4);
        }
        let c = self.flag(F_C) as u32;
        let (res, logical, carry, ov) = match op {
            0 => (a & op2, true, sc, false),
            1 => (a ^ op2, true, sc, false),
            2 => {
                let (r, cc, v) = add_flags(a, !op2, 1);
                (r, false, cc, v)
            }
            3 => {
                let (r, cc, v) = add_flags(op2, !a, 1);
                (r, false, cc, v)
            }
            4 => {
                let (r, cc, v) = add_flags(a, op2, 0);
                (r, false, cc, v)
            }
            5 => {
                let (r, cc, v) = add_flags(a, op2, c);
                (r, false, cc, v)
            }
            6 => {
                let (r, cc, v) = add_flags(a, !op2, c);
                (r, false, cc, v)
            }
            7 => {
                let (r, cc, v) = add_flags(op2, !a, c);
                (r, false, cc, v)
            }
            8 => (a & op2, true, sc, false),
            9 => (a ^ op2, true, sc, false),
            10 => {
                let (r, cc, v) = add_flags(a, !op2, 1);
                (r, false, cc, v)
            }
            11 => {
                let (r, cc, v) = add_flags(a, op2, 0);
                (r, false, cc, v)
            }
            12 => (a | op2, true, sc, false),
            13 => (op2, true, sc, false),
            14 => (a & !op2, true, sc, false),
            _ => (!op2, true, sc, false),
        };
        let test = (8..=11).contains(&op);
        if s {
            if rd == 15 && !test {
                // Return from exception: restore the saved status.
                let sp = self.spsr;
                self.set_cpsr(sp);
            } else {
                self.set_nz(res);
                self.set_flag(F_C, carry);
                if !logical {
                    self.set_flag(F_V, ov);
                }
            }
        }
        if !test {
            self.set_reg(rd, res);
        }
    }

    fn arm_mul(&mut self, i: u32) {
        let rd = ((i >> 16) & 15) as usize;
        let rn = ((i >> 12) & 15) as usize;
        let rs = ((i >> 8) & 15) as usize;
        let rm = (i & 15) as usize;
        let mut v = self.r[rm].wrapping_mul(self.r[rs]);
        if i & (1 << 21) != 0 {
            v = v.wrapping_add(self.r[rn]);
        }
        self.r[rd] = v;
        if i & (1 << 20) != 0 {
            self.set_nz(v);
        }
    }

    fn arm_mull(&mut self, i: u32) {
        let hi = ((i >> 16) & 15) as usize;
        let lo = ((i >> 12) & 15) as usize;
        let rs = ((i >> 8) & 15) as usize;
        let rm = (i & 15) as usize;
        let signed = i & (1 << 22) != 0;
        let mut v = if signed {
            ((self.r[rm] as i32 as i64) * (self.r[rs] as i32 as i64)) as u64
        } else {
            (self.r[rm] as u64) * (self.r[rs] as u64)
        };
        if i & (1 << 21) != 0 {
            v = v.wrapping_add(((self.r[hi] as u64) << 32) | self.r[lo] as u64);
        }
        self.r[lo] = v as u32;
        self.r[hi] = (v >> 32) as u32;
        if i & (1 << 20) != 0 {
            self.set_flag(F_N, v >> 63 != 0);
            self.set_flag(F_Z, v == 0);
        }
    }

    fn arm_swp(&mut self, bus: &mut Bus, i: u32) {
        let rn = ((i >> 16) & 15) as usize;
        let rd = ((i >> 12) & 15) as usize;
        let rm = (i & 15) as usize;
        let addr = self.r[rn];
        let src = self.r[rm];
        if i & (1 << 22) != 0 {
            let v = bus.read8(addr) as u32;
            bus.write8(addr, src as u8);
            self.set_reg(rd, v);
        } else {
            let v = bus.read32(addr & !3).rotate_right((addr & 3) * 8);
            bus.write32(addr & !3, src);
            self.set_reg(rd, v);
        }
    }

    fn arm_halfword(&mut self, bus: &mut Bus, i: u32) {
        let p = i & (1 << 24) != 0;
        let u = i & (1 << 23) != 0;
        let w = i & (1 << 21) != 0;
        let l = i & (1 << 20) != 0;
        let rn = ((i >> 16) & 15) as usize;
        let rd = ((i >> 12) & 15) as usize;
        let sh = (i >> 5) & 3;
        let off = if i & (1 << 22) != 0 { ((i >> 4) & 0xF0) | (i & 15) } else { self.r[(i & 15) as usize] };
        let base = self.r[rn];
        let moved = if u { base.wrapping_add(off) } else { base.wrapping_sub(off) };
        let addr = if p { moved } else { base };
        if !p || w {
            self.r[rn] = moved;
        }
        if l {
            let v = match sh {
                1 => load16(bus, addr),
                2 => bus.read8(addr) as i8 as i32 as u32,
                _ => {
                    if addr & 1 != 0 {
                        bus.read8(addr) as i8 as i32 as u32
                    } else {
                        bus.read16(addr) as i16 as i32 as u32
                    }
                }
            };
            self.set_reg(rd, v);
        } else if sh == 1 {
            let mut v = self.r[rd];
            if rd == 15 {
                v = v.wrapping_add(4);
            }
            bus.write16(addr & !1, v as u16);
        }
    }

    fn arm_ldr_str(&mut self, bus: &mut Bus, i: u32) {
        let p = i & (1 << 24) != 0;
        let u = i & (1 << 23) != 0;
        let b = i & (1 << 22) != 0;
        let w = i & (1 << 21) != 0;
        let l = i & (1 << 20) != 0;
        let rn = ((i >> 16) & 15) as usize;
        let rd = ((i >> 12) & 15) as usize;
        let off = if i & (1 << 25) != 0 {
            self.shift_imm(self.r[(i & 15) as usize], (i >> 5) & 3, (i >> 7) & 31).0
        } else {
            i & 0xFFF
        };
        let base = self.r[rn];
        let moved = if u { base.wrapping_add(off) } else { base.wrapping_sub(off) };
        let addr = if p { moved } else { base };
        if l {
            let v = if b { bus.read8(addr) as u32 } else { bus.read32(addr & !3).rotate_right((addr & 3) * 8) };
            if !p || w {
                self.r[rn] = moved;
            }
            self.set_reg(rd, v);
        } else {
            let mut v = self.r[rd];
            if rd == 15 {
                v = v.wrapping_add(4);
            }
            if b {
                bus.write8(addr, v as u8);
            } else {
                bus.write32(addr & !3, v);
            }
            if !p || w {
                self.r[rn] = moved;
            }
        }
    }

    fn arm_ldm_stm(&mut self, bus: &mut Bus, i: u32) {
        let p = i & (1 << 24) != 0;
        let u = i & (1 << 23) != 0;
        let s = i & (1 << 22) != 0;
        let w = i & (1 << 21) != 0;
        let l = i & (1 << 20) != 0;
        let rn = ((i >> 16) & 15) as usize;
        let list = i & 0xFFFF;
        let n = list.count_ones();
        let base = self.r[rn];
        let size = if n == 0 { 0x40 } else { n * 4 };
        let start = match (p, u) {
            (false, true) => base,
            (true, true) => base.wrapping_add(4),
            (false, false) => base.wrapping_sub(size).wrapping_add(4),
            (true, false) => base.wrapping_sub(size),
        };
        let new_base = if u { base.wrapping_add(size) } else { base.wrapping_sub(size) };
        // User-bank transfer (S without r15 in an LDM): rarely used; treated as a normal one.
        let mut a = start;
        if l {
            if w {
                self.r[rn] = new_base;
            }
            for r in 0..16 {
                if list & (1 << r) != 0 {
                    let v = bus.read32(a & !3);
                    a = a.wrapping_add(4);
                    if r == 15 {
                        if s {
                            let sp = self.spsr;
                            self.set_cpsr(sp);
                        }
                        self.write_pc(v);
                    } else {
                        self.r[r] = v;
                    }
                }
            }
        } else {
            for r in 0..16 {
                if list & (1 << r) != 0 {
                    let mut v = self.r[r];
                    if r == 15 {
                        v = v.wrapping_add(4);
                    }
                    bus.write32(a & !3, v);
                    a = a.wrapping_add(4);
                }
            }
            if w {
                self.r[rn] = new_base;
            }
        }
    }

    // ---------------- Thumb ----------------

    fn thumb_exec(&mut self, bus: &mut Bus, i: u32) {
        match i >> 11 {
            0..=2 => {
                // Shift by immediate.
                let rd = (i & 7) as usize;
                let rs = ((i >> 3) & 7) as usize;
                let (v, c) = self.shift_imm(self.r[rs], i >> 11, (i >> 6) & 31);
                self.r[rd] = v;
                self.set_nz(v);
                self.set_flag(F_C, c);
            }
            3 => {
                // ADD/SUB register or 3-bit immediate.
                let rd = (i & 7) as usize;
                let a = self.r[((i >> 3) & 7) as usize];
                let n = (i >> 6) & 7;
                let b = if i & (1 << 10) != 0 { n } else { self.r[n as usize] };
                let (r, c, v) = if i & (1 << 9) != 0 { add_flags(a, !b, 1) } else { add_flags(a, b, 0) };
                self.r[rd] = r;
                self.set_nz(r);
                self.set_flag(F_C, c);
                self.set_flag(F_V, v);
            }
            4..=7 => {
                let rd = ((i >> 8) & 7) as usize;
                let imm = i & 0xFF;
                let a = self.r[rd];
                match (i >> 11) & 3 {
                    0 => {
                        self.r[rd] = imm;
                        self.set_nz(imm);
                    }
                    1 => {
                        let (r, c, v) = add_flags(a, !imm, 1);
                        self.set_nz(r);
                        self.set_flag(F_C, c);
                        self.set_flag(F_V, v);
                    }
                    2 => {
                        let (r, c, v) = add_flags(a, imm, 0);
                        self.r[rd] = r;
                        self.set_nz(r);
                        self.set_flag(F_C, c);
                        self.set_flag(F_V, v);
                    }
                    _ => {
                        let (r, c, v) = add_flags(a, !imm, 1);
                        self.r[rd] = r;
                        self.set_nz(r);
                        self.set_flag(F_C, c);
                        self.set_flag(F_V, v);
                    }
                }
            }
            8 => {
                if i & (1 << 10) == 0 {
                    self.thumb_alu(i);
                } else {
                    self.thumb_hireg(i);
                }
            }
            9 => {
                let rd = ((i >> 8) & 7) as usize;
                let addr = (self.r[15] & !2).wrapping_add((i & 0xFF) * 4);
                self.r[rd] = bus.read32(addr);
            }
            10 | 11 => {
                let rd = (i & 7) as usize;
                let addr = self.r[((i >> 3) & 7) as usize].wrapping_add(self.r[((i >> 6) & 7) as usize]);
                if i & (1 << 9) == 0 {
                    match (i >> 10) & 3 {
                        0 => bus.write32(addr & !3, self.r[rd]),
                        1 => bus.write8(addr, self.r[rd] as u8),
                        2 => self.r[rd] = bus.read32(addr & !3).rotate_right((addr & 3) * 8),
                        _ => self.r[rd] = bus.read8(addr) as u32,
                    }
                } else {
                    match (i >> 10) & 3 {
                        0 => bus.write16(addr & !1, self.r[rd] as u16),
                        1 => self.r[rd] = bus.read8(addr) as i8 as i32 as u32,
                        2 => self.r[rd] = load16(bus, addr),
                        _ => {
                            self.r[rd] = if addr & 1 != 0 { bus.read8(addr) as i8 as i32 as u32 } else { bus.read16(addr) as i16 as i32 as u32 }
                        }
                    }
                }
            }
            12..=15 => {
                let rd = (i & 7) as usize;
                let base = self.r[((i >> 3) & 7) as usize];
                let off = (i >> 6) & 31;
                let byte = i & (1 << 12) != 0;
                let addr = base.wrapping_add(if byte { off } else { off * 4 });
                match (byte, i & (1 << 11) != 0) {
                    (false, false) => bus.write32(addr & !3, self.r[rd]),
                    (false, true) => self.r[rd] = bus.read32(addr & !3).rotate_right((addr & 3) * 8),
                    (true, false) => bus.write8(addr, self.r[rd] as u8),
                    (true, true) => self.r[rd] = bus.read8(addr) as u32,
                }
            }
            16 | 17 => {
                let rd = (i & 7) as usize;
                let addr = self.r[((i >> 3) & 7) as usize].wrapping_add(((i >> 6) & 31) * 2);
                if i & (1 << 11) != 0 {
                    self.r[rd] = load16(bus, addr);
                } else {
                    bus.write16(addr & !1, self.r[rd] as u16);
                }
            }
            18 | 19 => {
                let rd = ((i >> 8) & 7) as usize;
                let addr = self.r[13].wrapping_add((i & 0xFF) * 4);
                if i & (1 << 11) != 0 {
                    self.r[rd] = bus.read32(addr & !3).rotate_right((addr & 3) * 8);
                } else {
                    bus.write32(addr & !3, self.r[rd]);
                }
            }
            20 | 21 => {
                let rd = ((i >> 8) & 7) as usize;
                let base = if i & (1 << 11) != 0 { self.r[13] } else { self.r[15] & !2 };
                self.r[rd] = base.wrapping_add((i & 0xFF) * 4);
            }
            22 | 23 => {
                if (i >> 8) & 0xF == 0 {
                    let off = (i & 0x7F) * 4;
                    self.r[13] = if i & 0x80 != 0 { self.r[13].wrapping_sub(off) } else { self.r[13].wrapping_add(off) };
                } else if (i >> 9) & 3 == 2 {
                    let list = i & 0xFF;
                    let extra = i & 0x100 != 0;
                    if i & (1 << 11) == 0 {
                        // PUSH
                        let n = list.count_ones() + extra as u32;
                        let mut a = self.r[13].wrapping_sub(n * 4);
                        self.r[13] = a;
                        for r in 0..8 {
                            if list & (1 << r) != 0 {
                                bus.write32(a & !3, self.r[r]);
                                a = a.wrapping_add(4);
                            }
                        }
                        if extra {
                            bus.write32(a & !3, self.r[14]);
                        }
                    } else {
                        // POP
                        let mut a = self.r[13];
                        for r in 0..8 {
                            if list & (1 << r) != 0 {
                                self.r[r] = bus.read32(a & !3);
                                a = a.wrapping_add(4);
                            }
                        }
                        if extra {
                            let v = bus.read32(a & !3);
                            a = a.wrapping_add(4);
                            self.write_pc(v);
                        }
                        self.r[13] = a;
                    }
                } else {
                    self.undefined += 1;
                }
            }
            24 | 25 => {
                let rb = ((i >> 8) & 7) as usize;
                let list = i & 0xFF;
                let mut a = self.r[rb];
                if i & (1 << 11) == 0 {
                    for r in 0..8 {
                        if list & (1 << r) != 0 {
                            bus.write32(a & !3, self.r[r]);
                            a = a.wrapping_add(4);
                        }
                    }
                    self.r[rb] = a;
                } else {
                    for r in 0..8 {
                        if list & (1 << r) != 0 {
                            self.r[r] = bus.read32(a & !3);
                            a = a.wrapping_add(4);
                        }
                    }
                    if list & (1 << rb) == 0 {
                        self.r[rb] = a;
                    }
                }
            }
            26 | 27 => {
                let c = (i >> 8) & 15;
                if c == 15 {
                    crate::bios::swi(self, bus, i & 0xFF);
                } else if c == 14 {
                    self.undefined += 1;
                } else if self.cond(c) {
                    let off = ((i & 0xFF) as i8 as i32 * 2) as u32;
                    self.write_pc(self.r[15].wrapping_add(off));
                }
            }
            28 => {
                let off = ((((i & 0x7FF) << 21) as i32) >> 20) as u32;
                self.write_pc(self.r[15].wrapping_add(off));
            }
            30 => {
                let off = ((((i & 0x7FF) << 21) as i32) >> 9) as u32;
                self.r[14] = self.r[15].wrapping_add(off);
            }
            31 => {
                let t = self.r[14].wrapping_add((i & 0x7FF) * 2);
                self.r[14] = self.pc | 1;
                self.write_pc(t);
            }
            _ => self.undefined += 1,
        }
    }

    fn thumb_alu(&mut self, i: u32) {
        let rd = (i & 7) as usize;
        let rs = ((i >> 3) & 7) as usize;
        let a = self.r[rd];
        let b = self.r[rs];
        let c = self.flag(F_C) as u32;
        match (i >> 6) & 15 {
            0 => {
                let r = a & b;
                self.r[rd] = r;
                self.set_nz(r);
            }
            1 => {
                let r = a ^ b;
                self.r[rd] = r;
                self.set_nz(r);
            }
            op @ (2 | 3 | 4 | 7) => {
                let ty = match op {
                    2 => 0,
                    3 => 1,
                    4 => 2,
                    _ => 3,
                };
                let (r, cf) = self.shift_reg(a, ty, b & 0xFF);
                self.r[rd] = r;
                self.set_nz(r);
                self.set_flag(F_C, cf);
            }
            5 => {
                let (r, cf, v) = add_flags(a, b, c);
                self.r[rd] = r;
                self.set_nz(r);
                self.set_flag(F_C, cf);
                self.set_flag(F_V, v);
            }
            6 => {
                let (r, cf, v) = add_flags(a, !b, c);
                self.r[rd] = r;
                self.set_nz(r);
                self.set_flag(F_C, cf);
                self.set_flag(F_V, v);
            }
            8 => self.set_nz(a & b),
            9 => {
                let (r, cf, v) = add_flags(0, !b, 1);
                self.r[rd] = r;
                self.set_nz(r);
                self.set_flag(F_C, cf);
                self.set_flag(F_V, v);
            }
            10 => {
                let (r, cf, v) = add_flags(a, !b, 1);
                self.set_nz(r);
                self.set_flag(F_C, cf);
                self.set_flag(F_V, v);
            }
            11 => {
                let (r, cf, v) = add_flags(a, b, 0);
                self.set_nz(r);
                self.set_flag(F_C, cf);
                self.set_flag(F_V, v);
            }
            12 => {
                let r = a | b;
                self.r[rd] = r;
                self.set_nz(r);
            }
            13 => {
                let r = a.wrapping_mul(b);
                self.r[rd] = r;
                self.set_nz(r);
            }
            14 => {
                let r = a & !b;
                self.r[rd] = r;
                self.set_nz(r);
            }
            _ => {
                let r = !b;
                self.r[rd] = r;
                self.set_nz(r);
            }
        }
    }

    fn thumb_hireg(&mut self, i: u32) {
        let rd = ((i & 7) | ((i >> 4) & 8)) as usize;
        let rs = ((i >> 3) & 15) as usize;
        let b = self.r[rs];
        match (i >> 8) & 3 {
            0 => {
                let v = self.r[rd].wrapping_add(b);
                self.set_reg(rd, v);
            }
            1 => {
                let (r, c, v) = add_flags(self.r[rd], !b, 1);
                self.set_nz(r);
                self.set_flag(F_C, c);
                self.set_flag(F_V, v);
            }
            2 => self.set_reg(rd, b),
            _ => {
                self.set_flag(F_T, b & 1 != 0);
                self.write_pc(b);
            }
        }
    }

    pub fn snap(&mut self, s: &mut snap::Snap) {
        s.section("arm");
        snap::fields!(s, self; r, cpsr, spsr, pc, bank_r13, bank_r14, bank_spsr, fiq_r8, usr_r8, undefined);
    }
}

/// LDRH: a misaligned halfword load rotates on the ARM7.
fn load16(bus: &mut Bus, addr: u32) -> u32 {
    let v = bus.read16(addr & !1) as u32;
    if addr & 1 != 0 {
        v.rotate_right(8)
    } else {
        v
    }
}
