//! Reference interpreter. Used as the fallback for code that was not statically recompiled
//! (e.g. exception handlers the OS copies to low memory) and as the oracle in differential tests.

use crate::ops::bc_cond;
use crate::table::{branch_target, decode, Kind};
use crate::*;

/// Trap condition for `tw`/`twi`.
pub fn trap_cond(to: u32, a: u32, b: u32) -> bool {
    let (sa, sb) = (a as i32, b as i32);
    (to & 16 != 0 && sa < sb)
        || (to & 8 != 0 && sa > sb)
        || (to & 4 != 0 && a == b)
        || (to & 2 != 0 && a < b)
        || (to & 1 != 0 && a > b)
}

/// Execute the instruction at `c.pc`. Returns true if it was a control transfer (block end).
pub fn step(c: &mut Cpu) -> bool {
    let pc = c.pc;
    let i = c.read32(pc);
    let op = decode(i);
    c.downcount -= 1;
    if op.fp && c.msr & MSR_FP == 0 {
        c.exception(0x800, 0);
        return true;
    }
    match op.kind {
        Kind::Normal => {
            (op.f)(c, i);
            c.pc = pc.wrapping_add(4);
            op.end
        }
        Kind::B => {
            if i & 1 != 0 {
                c.lr = pc.wrapping_add(4);
            }
            c.pc = branch_target(i, pc);
            true
        }
        Kind::Bc => {
            let taken = bc_cond(c, (i >> 21) & 31, (i >> 16) & 31);
            if i & 1 != 0 {
                c.lr = pc.wrapping_add(4);
            }
            c.pc = if taken { branch_target(i, pc) } else { pc.wrapping_add(4) };
            true
        }
        Kind::Bclr => {
            let target = c.lr & !3;
            let taken = bc_cond(c, (i >> 21) & 31, (i >> 16) & 31);
            if i & 1 != 0 {
                c.lr = pc.wrapping_add(4);
            }
            c.pc = if taken { target } else { pc.wrapping_add(4) };
            true
        }
        Kind::Bcctr => {
            // BO[2] must be set for bcctr (no CTR decrement); evaluate the CR condition only.
            let taken = bc_cond(c, ((i >> 21) & 31) | 4, (i >> 16) & 31);
            if i & 1 != 0 {
                c.lr = pc.wrapping_add(4);
            }
            c.pc = if taken { c.ctr & !3 } else { pc.wrapping_add(4) };
            true
        }
        Kind::Sc => {
            c.pc = pc.wrapping_add(4);
            c.exception(0xC00, 0);
            true
        }
        Kind::Rfi => {
            c.rfi();
            true
        }
        Kind::Trap => {
            let to = (i >> 21) & 31;
            let a = c.r((i >> 16) & 31);
            let b = if i >> 26 == 3 { ops::f_simm(i) } else { c.r((i >> 11) & 31) };
            if trap_cond(to, a, b) {
                c.exception(0x700, 0x2_0000);
                true
            } else {
                c.pc = pc.wrapping_add(4);
                false
            }
        }
        Kind::Illegal => {
            eprintln!("[cpu] illegal instruction {:08X} at {:08X}", i, pc);
            c.exception(0x700, 0x8_0000);
            true
        }
    }
}

/// Interpret one basic block starting at `c.pc` (stops after a control transfer or when the
/// slice runs out).
pub fn run_block(c: &mut Cpu) {
    loop {
        if step(c) || c.downcount <= 0 {
            return;
        }
    }
}
