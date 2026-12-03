use cpu::interp::step;
use cpu::*;

/// Assemble-by-hand helpers.
fn d(op: u32, rd: u32, ra: u32, imm: u16) -> u32 { (op << 26) | (rd << 21) | (ra << 16) | imm as u32 }
fn x(op: u32, rd: u32, ra: u32, rb: u32, xo: u32, rc: u32) -> u32 { (op << 26) | (rd << 21) | (ra << 16) | (rb << 11) | (xo << 1) | rc }

fn run(c: &mut Cpu, prog: &[u32]) {
    let base = 0x8000_4000;
    for (k, i) in prog.iter().enumerate() {
        c.write32(base + 4 * k as u32, *i);
    }
    c.pc = base;
    c.msr |= MSR_FP;
    c.downcount = 1_000_000;
    while c.pc < base + 4 * prog.len() as u32 {
        step(c);
    }
}

#[test]
fn integer_arith() {
    let mut c = Cpu::new();
    c.gpr[3] = 0xFFFF_FFFF;
    c.gpr[4] = 1;
    run(&mut c, &[x(31, 5, 3, 4, 10, 1)]); // addc. r5,r3,r4
    assert_eq!(c.gpr[5], 0);
    assert_eq!(c.ca(), 1);
    assert_eq!(c.crf(0), 2);
    run(&mut c, &[x(31, 6, 3, 4, 138, 0)]); // adde r6,r3,r4 (+CA)
    assert_eq!(c.gpr[6], 1);
    c.gpr[7] = 10;
    run(&mut c, &[d(8, 8, 7, 3)]); // subfic r8,r7,3 -> 3-10
    assert_eq!(c.gpr[8] as i32, -7);
    assert_eq!(c.ca(), 0);
    run(&mut c, &[d(8, 8, 7, 20)]);
    assert_eq!(c.gpr[8], 10);
    assert_eq!(c.ca(), 1);
    c.gpr[9] = 0x8000_0000;
    c.gpr[10] = 0xFFFF_FFFF;
    run(&mut c, &[x(31, 11, 9, 10, 491 | 512, 0)]); // divwo r11
    assert_eq!(c.gpr[11], 0xFFFF_FFFF);
    assert!(c.xer & XER_OV != 0);
    c.gpr[12] = 0xFFFF_FFF5; // -11
    run(&mut c, &[x(31, 12, 13, 2, 824, 0)]); // srawi r13,r12,2
    assert_eq!(c.gpr[13] as i32, -3);
    assert_eq!(c.ca(), 1);
}

#[test]
fn rotates_and_masks() {
    assert_eq!(ops::rot_mask(0, 31), 0xFFFF_FFFF);
    assert_eq!(ops::rot_mask(16, 31), 0x0000_FFFF);
    assert_eq!(ops::rot_mask(31, 0), 0x8000_0001);
    let mut c = Cpu::new();
    c.gpr[3] = 0x1234_5678;
    // rlwinm r4,r3,8,24,31  -> 0x12
    run(&mut c, &[(21 << 26) | (3 << 21) | (4 << 16) | (8 << 11) | (24 << 6) | (31 << 1)]);
    assert_eq!(c.gpr[4], 0x12);
    c.gpr[5] = 0xFFFF_FFFF;
    // rlwimi r5,r3,0,16,23 -> insert 0x56 byte
    run(&mut c, &[(20 << 26) | (3 << 21) | (5 << 16) | (0 << 11) | (16 << 6) | (23 << 1)]);
    assert_eq!(c.gpr[5], 0xFFFF_56FF);
}

#[test]
fn loads_stores_and_branches() {
    let mut c = Cpu::new();
    c.gpr[1] = 0x8010_0000;
    c.gpr[3] = 0xDEAD_BEEF;
    run(&mut c, &[d(37, 3, 1, 0xFFF0), d(40, 4, 1, 2), d(42, 5, 1, 0)]); // stwu; lhz; lha
    assert_eq!(c.gpr[1], 0x800F_FFF0);
    assert_eq!(c.gpr[4], 0xBEEF);
    assert_eq!(c.gpr[5], 0xFFFF_DEAD);
    // bdnz loop: ctr=5, r6 += 1 each
    c.ctr = 5;
    c.gpr[6] = 0;
    run(&mut c, &[d(14, 6, 6, 1), (16 << 26) | (16 << 21) | 0xFFFC]);
    assert_eq!(c.gpr[6], 5);
    assert_eq!(c.ctr, 0);
}

#[test]
fn float_conversions() {
    for &v in &[0.0f32, -0.0, 1.0, -2.5, 1e-40, f32::MAX, f32::INFINITY, f32::MIN_POSITIVE] {
        let dd = ops::to_double(v.to_bits());
        assert_eq!(dd, v as f64, "{v}");
        assert_eq!(ops::to_single(dd), v.to_bits(), "{v}");
    }
    let snan = 0x7F80_0001u32;
    assert_eq!(ops::to_single(ops::to_double(snan)), snan);
}

#[test]
fn estimates_are_close() {
    for &v in &[0.5f64, 1.0, 2.0, 3.0, 10.0, 1234.5] {
        let r = ops::approx_recip(v);
        assert!(((r - 1.0 / v) / (1.0 / v)).abs() < 1.0 / 4096.0, "fres {v} -> {r}");
        let s = ops::approx_rsqrt(v);
        let e = 1.0 / v.sqrt();
        assert!(((s - e) / e).abs() < 1.0 / 4096.0, "frsqrte {v} -> {s}");
    }
}

#[test]
fn paired_singles_quantized() {
    let mut c = Cpu::new();
    // GQR2: load type s16 scale 8, store type u8 scale 0
    c.spr[(SPR_GQR0 + 2) as usize] = (8 << 24) | (7 << 16) | 4;
    c.gpr[3] = 0x8010_0000;
    c.write16(0x8010_0000, 0x0100); // 256 / 2^8 = 1.0
    c.write16(0x8010_0002, 0xFF00); // -256/256 = -1.0
    // psq_l f1,0(r3),0,2
    run(&mut c, &[(56 << 26) | (1 << 21) | (3 << 16) | (2 << 12)]);
    assert_eq!(c.fpr[1], [1.0, -1.0]);
    // ps_add f2,f1,f1 -> [2,-2]; psq_st f2,8(r3),0,2 -> u8 saturate [2, 0]
    run(&mut c, &[(4 << 26) | (2 << 21) | (1 << 16) | (1 << 11) | (21 << 1), (60 << 26) | (2 << 21) | (3 << 16) | (2 << 12) | 8]);
    assert_eq!(c.fpr[2], [2.0, -2.0]);
    assert_eq!(c.read8(0x8010_0008), 2);
    assert_eq!(c.read8(0x8010_0009), 0);
}

#[test]
fn single_precision_rounding() {
    let mut c = Cpu::new();
    c.fpr[1] = [1.0 / 3.0; 2];
    c.fpr[2] = [3.0; 2];
    // fmuls f3,f1,f2
    run(&mut c, &[(59 << 26) | (3 << 21) | (1 << 16) | (2 << 6) | (25 << 1)]);
    assert_eq!(c.fpr[3][0], ((1.0f64 / 3.0) * 3.0) as f32 as f64);
    assert_eq!(c.fpr[3][0], c.fpr[3][1]);
    // 0/0 gives the PowerPC default NaN (positive), not the x86 one.
    c.fpr[4] = [0.0; 2];
    run(&mut c, &[(63 << 26) | (5 << 21) | (4 << 16) | (4 << 11) | (18 << 1)]);
    assert_eq!(c.fpr[5][0].to_bits(), ops::DEFAULT_NAN);
}

#[test]
fn decrementer_and_exceptions() {
    let mut c = Cpu::new();
    c.begin_slice(100_000);
    c.msr = MSR_EE;
    c.write_spr(SPR_DEC, 10);
    // the scheduler now holds the underflow event
    let t = c.sched.next_time().unwrap();
    assert_eq!(t, 11 * CYCLES_PER_TB);
    c.downcount -= 1000;
    let (_, id, p) = c.sched.pop_due(c.now()).unwrap();
    assert_eq!(id, EV_DEC);
    c.dec_event(p);
    c.pc = 0x8000_1234;
    assert!(c.check_interrupts());
    assert_eq!(c.pc, 0x8000_0900);
    assert_eq!(c.spr[SPR_SRR0 as usize], 0x8000_1234);
    assert_eq!(c.msr & MSR_EE, 0);
    c.rfi();
    assert_eq!(c.pc, 0x8000_1234);
    assert_eq!(c.msr & MSR_EE, MSR_EE);
}
