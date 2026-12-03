//! Instruction decoder shared by the interpreter and the recompiler.

use crate::ops;
use crate::Cpu;

pub type OpFn = fn(&mut Cpu, u32);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Normal,
    B,
    Bc,
    Bclr,
    Bcctr,
    Sc,
    Rfi,
    Trap,
    Illegal,
}

#[derive(Clone, Copy)]
pub struct Op {
    /// Name of the function in `cpu::ops` (what the recompiler emits).
    pub name: &'static str,
    pub f: OpFn,
    pub kind: Kind,
    /// Floating-point instruction: raises FP-unavailable when MSR[FP] = 0.
    pub fp: bool,
    /// Must end the block after executing (changes interrupt enable / machine state).
    pub end: bool,
}

impl Op {
    pub fn is_branch(&self) -> bool {
        !matches!(self.kind, Kind::Normal)
    }
}

macro_rules! n {
    ($f:ident) => {
        Op { name: stringify!($f), f: ops::$f, kind: Kind::Normal, fp: false, end: false }
    };
}
macro_rules! fp {
    ($f:ident) => {
        Op { name: stringify!($f), f: ops::$f, kind: Kind::Normal, fp: true, end: false }
    };
}
macro_rules! k {
    ($name:expr, $kind:ident) => {
        Op { name: $name, f: ops::nop, kind: Kind::$kind, fp: false, end: true }
    };
}
const ILLEGAL: Op = k!("illegal", Illegal);
const NOP: Op = n!(nop);

pub fn decode(i: u32) -> Op {
    let xo10 = (i >> 1) & 1023;
    let xo5 = (i >> 1) & 31;
    match i >> 26 {
        2 | 3 => k!("trap", Trap),
        4 => match xo5 {
            10 => fp!(ps_sum0),
            11 => fp!(ps_sum1),
            12 => fp!(ps_muls0),
            13 => fp!(ps_muls1),
            14 => fp!(ps_madds0),
            15 => fp!(ps_madds1),
            18 => fp!(ps_div),
            20 => fp!(ps_sub),
            21 => fp!(ps_add),
            23 => fp!(ps_sel),
            24 => fp!(ps_res),
            25 => fp!(ps_mul),
            26 => fp!(ps_rsqrte),
            28 => fp!(ps_msub),
            29 => fp!(ps_madd),
            30 => fp!(ps_nmsub),
            31 => fp!(ps_nmadd),
            _ => match (i >> 1) & 63 {
                6 => fp!(psq_lx),
                7 => fp!(psq_stx),
                38 => fp!(psq_lux),
                39 => fp!(psq_stux),
                _ => match xo10 {
                    0 => fp!(ps_cmpu0),
                    32 => fp!(ps_cmpo0),
                    40 => fp!(ps_neg),
                    64 => fp!(ps_cmpu1),
                    72 => fp!(ps_mr),
                    96 => fp!(ps_cmpo1),
                    136 => fp!(ps_nabs),
                    264 => fp!(ps_abs),
                    528 => fp!(ps_merge00),
                    560 => fp!(ps_merge01),
                    592 => fp!(ps_merge10),
                    624 => fp!(ps_merge11),
                    1014 => n!(dcbz_l),
                    _ => ILLEGAL,
                },
            },
        },
        7 => n!(mulli),
        8 => n!(subfic),
        10 => n!(cmpli),
        11 => n!(cmpi),
        12 => n!(addic),
        13 => n!(addic_rc),
        14 => n!(addi),
        15 => n!(addis),
        16 => k!("bc", Bc),
        17 => k!("sc", Sc),
        18 => k!("b", B),
        19 => match xo10 {
            0 => n!(mcrf),
            16 => k!("bclr", Bclr),
            33 => n!(crnor),
            50 => k!("rfi", Rfi),
            129 => n!(crandc),
            150 => NOP, // isync
            193 => n!(crxor),
            225 => n!(crnand),
            257 => n!(crand),
            289 => n!(creqv),
            417 => n!(crorc),
            449 => n!(cror),
            528 => k!("bcctr", Bcctr),
            _ => ILLEGAL,
        },
        20 => n!(rlwimi),
        21 => n!(rlwinm),
        23 => n!(rlwnm),
        24 => n!(ori),
        25 => n!(oris),
        26 => n!(xori),
        27 => n!(xoris),
        28 => n!(andi_rc),
        29 => n!(andis_rc),
        31 => decode31(i),
        32 => n!(lwz),
        33 => n!(lwzu),
        34 => n!(lbz),
        35 => n!(lbzu),
        36 => n!(stw),
        37 => n!(stwu),
        38 => n!(stb),
        39 => n!(stbu),
        40 => n!(lhz),
        41 => n!(lhzu),
        42 => n!(lha),
        43 => n!(lhau),
        44 => n!(sth),
        45 => n!(sthu),
        46 => n!(lmw),
        47 => n!(stmw),
        48 => fp!(lfs),
        49 => fp!(lfsu),
        50 => fp!(lfd),
        51 => fp!(lfdu),
        52 => fp!(stfs),
        53 => fp!(stfsu),
        54 => fp!(stfd),
        55 => fp!(stfdu),
        56 => fp!(psq_l),
        57 => fp!(psq_lu),
        59 => match xo5 {
            18 => fp!(fdivs),
            20 => fp!(fsubs),
            21 => fp!(fadds),
            24 => fp!(fres),
            25 => fp!(fmuls),
            28 => fp!(fmsubs),
            29 => fp!(fmadds),
            30 => fp!(fnmsubs),
            31 => fp!(fnmadds),
            _ => ILLEGAL,
        },
        60 => fp!(psq_st),
        61 => fp!(psq_stu),
        63 => match xo5 {
            18 => fp!(fdiv),
            20 => fp!(fsub),
            21 => fp!(fadd),
            23 => fp!(fsel),
            25 => fp!(fmul),
            26 => fp!(frsqrte),
            28 => fp!(fmsub),
            29 => fp!(fmadd),
            30 => fp!(fnmsub),
            31 => fp!(fnmadd),
            _ => match xo10 {
                0 => fp!(fcmpu),
                12 => fp!(frsp),
                14 => fp!(fctiw),
                15 => fp!(fctiwz),
                32 => fp!(fcmpo),
                38 => fp!(mtfsb1),
                40 => fp!(fneg),
                64 => fp!(mcrfs),
                70 => fp!(mtfsb0),
                72 => fp!(fmr),
                134 => fp!(mtfsfi),
                136 => fp!(fnabs),
                264 => fp!(fabs_),
                583 => fp!(mffs),
                711 => fp!(mtfsf),
                _ => ILLEGAL,
            },
        },
        _ => ILLEGAL,
    }
}

fn decode31(i: u32) -> Op {
    // XO-form arithmetic (OE bit is bit 10 of the extended opcode).
    let op = match (i >> 1) & 511 {
        8 => Some(n!(subfc)),
        10 => Some(n!(addc)),
        11 => Some(n!(mulhwu)),
        40 => Some(n!(subf)),
        75 => Some(n!(mulhw)),
        104 => Some(n!(neg)),
        136 => Some(n!(subfe)),
        138 => Some(n!(adde)),
        200 => Some(n!(subfze)),
        202 => Some(n!(addze)),
        232 => Some(n!(subfme)),
        234 => Some(n!(addme)),
        235 => Some(n!(mullw)),
        266 => Some(n!(add)),
        459 => Some(n!(divwu)),
        491 => Some(n!(divw)),
        _ => None,
    };
    if let Some(op) = op {
        return op;
    }
    match (i >> 1) & 1023 {
        0 => n!(cmp),
        4 => k!("trap", Trap),
        19 => n!(mfcr),
        20 => n!(lwarx),
        23 => n!(lwzx),
        24 => n!(slw),
        26 => n!(cntlzw),
        28 => n!(and),
        32 => n!(cmpl),
        54 | 86 | 246 | 278 | 470 | 982 | 598 | 854 | 306 | 566 => NOP, // dcbst dcbf dcbtst dcbt dcbi icbi sync eieio tlbie tlbsync
        55 => n!(lwzux),
        60 => n!(andc),
        83 => n!(mfmsr),
        87 => n!(lbzx),
        119 => n!(lbzux),
        124 => n!(nor),
        144 => n!(mtcrf),
        146 => Op { end: true, ..n!(mtmsr) },
        150 => n!(stwcx_rc),
        151 => n!(stwx),
        183 => n!(stwux),
        210 => n!(mtsr),
        215 => n!(stbx),
        242 => n!(mtsrin),
        247 => n!(stbux),
        279 => n!(lhzx),
        284 => n!(eqv),
        311 => n!(lhzux),
        316 => n!(xor),
        339 => n!(mfspr),
        343 => n!(lhax),
        371 => n!(mftb),
        375 => n!(lhaux),
        407 => n!(sthx),
        412 => n!(orc),
        439 => n!(sthux),
        444 => n!(or),
        467 => n!(mtspr),
        476 => n!(nand),
        512 => n!(mcrxr),
        533 => n!(lswx),
        534 => n!(lwbrx),
        535 => fp!(lfsx),
        536 => n!(srw),
        567 => fp!(lfsux),
        595 => n!(mfsr),
        597 => n!(lswi),
        599 => fp!(lfdx),
        631 => fp!(lfdux),
        659 => n!(mfsrin),
        661 => n!(stswx),
        662 => n!(stwbrx),
        663 => fp!(stfsx),
        695 => fp!(stfsux),
        725 => n!(stswi),
        727 => fp!(stfdx),
        759 => fp!(stfdux),
        790 => n!(lhbrx),
        792 => n!(sraw),
        824 => n!(srawi),
        918 => n!(sthbrx),
        922 => n!(extsh),
        954 => n!(extsb),
        983 => fp!(stfiwx),
        1014 => n!(dcbz),
        _ => ILLEGAL,
    }
}

/// Static target of `b`/`bc` at `pc`.
pub fn branch_target(i: u32, pc: u32) -> u32 {
    let aa = i & 2 != 0;
    let off = if i >> 26 == 18 {
        (((i & 0x03FF_FFFC) << 6) as i32 >> 6) as u32
    } else {
        (i & 0xFFFC) as u16 as i16 as i32 as u32
    };
    if aa { off } else { pc.wrapping_add(off) }
}
