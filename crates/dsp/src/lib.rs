//! Low-level emulation of the GameCube audio DSP (Macronix 16-bit DSP) running the game's own
//! microcode. The boot ROM's loader is emulated directly (no ROM image needed); the coefficient
//! ROM is not used by this game's microcode.

mod ext;
pub mod ops;

use hw::ai::{DspCore, DspOut};

pub const SR_CARRY: u16 = 0x0001;
pub const SR_OVERFLOW: u16 = 0x0002;
pub const SR_ARITH_ZERO: u16 = 0x0004;
pub const SR_SIGN: u16 = 0x0008;
pub const SR_OVER_S32: u16 = 0x0010;
pub const SR_TOP2BITS: u16 = 0x0020;
pub const SR_LOGIC_ZERO: u16 = 0x0040;
pub const SR_OVERFLOW_STICKY: u16 = 0x0080;
pub const SR_INT_ENABLE: u16 = 0x0200;
pub const SR_EXT_INT_ENABLE: u16 = 0x0800;
pub const SR_MUL_MODIFY: u16 = 0x2000;
pub const SR_40_MODE_BIT: u16 = 0x4000;
pub const SR_MUL_UNSIGNED: u16 = 0x8000;
const SR_CMP_MASK: u16 = 0x003F;

// Register numbers.
pub const R_AR0: usize = 0x00;
pub const R_IX0: usize = 0x04;
pub const R_WR0: usize = 0x08;
pub const R_ST0: usize = 0x0C;
pub const R_ACH0: usize = 0x10;
pub const R_CR: usize = 0x12;
pub const R_SR: usize = 0x13;
pub const R_PRODL: usize = 0x14;
pub const R_PRODM: usize = 0x15;
pub const R_PRODH: usize = 0x16;
pub const R_PRODM2: usize = 0x17;
pub const R_AXL0: usize = 0x18;
pub const R_AXL1: usize = 0x19;
pub const R_AXH0: usize = 0x1A;
pub const R_AXH1: usize = 0x1B;
pub const R_ACL0: usize = 0x1C;
pub const R_ACL1: usize = 0x1D;
pub const R_ACM0: usize = 0x1E;
pub const R_ACM1: usize = 0x1F;

const STACK_DEPTH: usize = 32;

#[derive(Clone, Copy, Default)]
pub struct Acc {
    pub h: u16,
    pub m: u16,
    pub l: u16,
}

#[derive(Clone, Copy, Default)]
pub struct Prod {
    pub l: u16,
    pub m: u16,
    pub h: u16,
    pub m2: u16,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Boot {
    /// Running microcode.
    Running,
    /// Emulated boot ROM: waiting for the task mails.
    Loader,
}

/// A DSP hardware stack: fixed depth, the oldest entry is lost on overflow.
#[derive(Clone, Copy, Default)]
pub struct Stack {
    v: [u16; STACK_DEPTH],
    n: usize,
}

impl Stack {
    #[inline(always)]
    pub fn len(&self) -> usize {
        self.n
    }
    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.n == 0
    }
    #[inline(always)]
    pub fn last(&self) -> Option<&u16> {
        if self.n == 0 { None } else { Some(&self.v[self.n - 1]) }
    }
    #[inline(always)]
    pub fn last_mut(&mut self) -> Option<&mut u16> {
        if self.n == 0 { None } else { Some(&mut self.v[self.n - 1]) }
    }
    #[inline(always)]
    pub fn pop(&mut self) -> Option<u16> {
        if self.n == 0 {
            None
        } else {
            self.n -= 1;
            Some(self.v[self.n])
        }
    }
    #[inline(always)]
    pub fn push(&mut self, x: u16) {
        if self.n == STACK_DEPTH {
            self.v.copy_within(1.., 0);
            self.n -= 1;
        }
        self.v[self.n] = x;
        self.n += 1;
    }
    pub fn clear(&mut self) {
        self.n = 0;
    }
}

impl std::fmt::Debug for Stack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(&self.v[..self.n]).finish()
    }
}

pub struct Dsp {
    pub ar: [u16; 4],
    pub ix: [u16; 4],
    pub wr: [u16; 4],
    pub stacks: [Stack; 4],
    pub ac: [Acc; 2],
    pub ax: [(u16, u16); 2], // (h, l)
    pub prod: Prod,
    pub sr: u16,
    pub cr: u16,
    pub pc: u16,

    pub iram: Vec<u16>,
    pub dram: Vec<u16>,
    pub coef: Vec<u16>,
    pub ifx: [u16; 256],

    // Mailboxes. CPU->DSP: value + valid. DSP->CPU: value + valid.
    cmb: u32,
    cmb_valid: bool,
    dmb_hi: u16,
    dmb: u32,
    dmb_valid: bool,

    halted: bool,
    in_reset: bool,
    pub exceptions: u8,
    ext_int_pending: bool,

    // Extended-op write-back log.
    /// Tracing or profiling requested (slow path in `step`).
    debug: bool,

    boot: Boot,
    loader: LoaderState,
    /// Set when the code is spinning on an empty mailbox: stop the slice early.
    idle: bool,
    /// (pc, step) of the last mailbox poll that found nothing new.
    last_poll: (u16, u64),
    /// Count of memory writes and side-effecting reads (idle-loop detection).
    side_effects: u64,
    /// Instruction trace window (steps), from FSA_DSP_TRACE=start,end.
    trace: (u64, u64),
    /// Last backward branch: (target pc, register hash, side-effect count).
    last_back: (u16, u64, u64),
    raise_cpu_int: bool,
    pub steps: u64,
    log_mail: bool,
    compiled: Option<&'static Compiled>,
    /// IRAM equals the compiled image (blocks usable); recomputed after IRAM writes.
    iram_ok: bool,
    iram_dirty: bool,
    /// High-level emulation of the SDK's GBA JoyBoot key task (0 = not running; see `gba_task_step`).
    gba_task: u8,
    gba_mails: Vec<u32>,
}

#[derive(Default)]
struct LoaderState {
    pending_cmd: Option<u32>,
    iram_mram: u32,
    iram_addr: u16,
    iram_len: u16,
    dram_mram: u32,
    dram_addr: u16,
    dram_len: u16,
}

impl Default for Dsp {
    fn default() -> Self {
        Self::new()
    }
}

impl Dsp {
    pub fn new() -> Dsp {
        Dsp {
            ar: [0; 4],
            ix: [0; 4],
            wr: [0xFFFF; 4],
            stacks: Default::default(),
            ac: [Acc::default(); 2],
            ax: [(0, 0); 2],
            prod: Prod::default(),
            sr: 0,
            cr: 0xFF,
            pc: 0x8000,
            iram: vec![0; 0x1000],
            dram: vec![0; 0x1000],
            coef: vec![0; 0x800],
            ifx: [0; 256],
            cmb: 0,
            cmb_valid: false,
            dmb_hi: 0,
            dmb: 0,
            dmb_valid: false,
            halted: true,
            in_reset: false,
            exceptions: 0,
            ext_int_pending: false,
            debug: false,
            last_poll: (0xFFFF, 0),
            side_effects: 0,
            trace: std::env::var("FSA_DSP_TRACE")
                .ok()
                .and_then(|v| {
                    let (a, b) = v.split_once(',')?;
                    Some((a.parse().ok()?, b.parse().ok()?))
                })
                .unwrap_or((u64::MAX, 0)),
            last_back: (0xFFFF, 0, 0),
            boot: Boot::Loader,
            loader: LoaderState::default(),
            idle: false,
            raise_cpu_int: false,
            steps: 0,
            log_mail: std::env::var_os("FSA_LOG_DSP").is_some(),
            compiled: None,
            iram_ok: false,
            iram_dirty: true,
            gba_task: 0,
            gba_mails: Vec::new(),
        }
    }

    /// Use handlers specialised for a known microcode (unless FSA_DSP_INTERP is set).
    pub fn set_compiled(&mut self, c: &'static Compiled) {
        if std::env::var_os("FSA_DSP_INTERP").is_none() {
            self.compiled = Some(c);
        }
    }

    // ------------------------------------------------------------------ accumulators etc.
    #[inline(always)]
    pub fn get_acc(&self, i: usize) -> i64 {
        let a = self.ac[i];
        ((a.h as u8 as i8 as i64) << 32) | ((a.m as i64) << 16) | a.l as i64
    }
    #[inline(always)]
    pub fn set_acc(&mut self, i: usize, v: i64) {
        self.ac[i].l = v as u16;
        self.ac[i].m = (v >> 16) as u16;
        self.ac[i].h = (v >> 32) as u8 as i8 as i16 as u16;
    }
    #[inline]
    pub fn get_ax(&self, i: usize) -> i64 {
        ((self.ax[i].0 as i16 as i64) << 16) | self.ax[i].1 as i64
    }
    #[inline]
    pub fn get_prod(&self) -> i64 {
        let p = self.prod;
        let hi = (p.h as u8 as i8 as i64) << 32;
        let low = ((p.m as i64 + p.m2 as i64) << 16) + p.l as i64;
        hi + low
    }
    #[inline]
    pub fn set_prod(&mut self, v: i64) {
        self.prod.l = v as u16;
        self.prod.m = (v >> 16) as u16;
        self.prod.h = (v >> 32) as u8 as u16;
        self.prod.m2 = 0;
    }
    #[inline]
    pub fn round_prod(&self) -> i64 {
        round40(self.get_prod())
    }

    // ------------------------------------------------------------------ flags
    #[inline]
    pub fn flags64(&mut self, v: i64, carry: bool, overflow: bool) {
        self.sr &= !SR_CMP_MASK;
        if carry {
            self.sr |= SR_CARRY;
        }
        if overflow {
            self.sr |= SR_OVERFLOW | SR_OVERFLOW_STICKY;
        }
        if v == 0 {
            self.sr |= SR_ARITH_ZERO;
        }
        if v < 0 {
            self.sr |= SR_SIGN;
        }
        if v != v as i32 as i64 {
            self.sr |= SR_OVER_S32;
        }
        if (v & 0xC000_0000) == 0 || (v & 0xC000_0000) == 0xC000_0000 {
            self.sr |= SR_TOP2BITS;
        }
    }
    #[inline]
    pub fn flags16(&mut self, v: i16, over_s32: bool) {
        self.sr &= !SR_CMP_MASK;
        if v == 0 {
            self.sr |= SR_ARITH_ZERO;
        }
        if v < 0 {
            self.sr |= SR_SIGN;
        }
        if over_s32 {
            self.sr |= SR_OVER_S32;
        }
        let top = (v as u16) >> 14;
        if top == 0 || top == 3 {
            self.sr |= SR_TOP2BITS;
        }
    }
    #[inline]
    pub fn set_lz(&mut self, on: bool) {
        if on {
            self.sr |= SR_LOGIC_ZERO;
        } else {
            self.sr &= !SR_LOGIC_ZERO;
        }
    }
    #[inline]
    pub fn cond(&self, cc: u16) -> bool {
        let s = self.sr & SR_SIGN != 0;
        let o = self.sr & SR_OVERFLOW != 0;
        let z = self.sr & SR_ARITH_ZERO != 0;
        let c = self.sr & SR_CARRY != 0;
        let as32 = self.sr & SR_OVER_S32 != 0;
        let tt = self.sr & SR_TOP2BITS != 0;
        let lz = self.sr & SR_LOGIC_ZERO != 0;
        let less = s != o;
        match cc & 15 {
            0 => !less,
            1 => less,
            2 => !less && !z,
            3 => less || z,
            4 => !z,
            5 => z,
            6 => !c,
            7 => c,
            8 => !as32,
            9 => as32,
            10 => (as32 || tt) && !z,
            11 => !((as32 || tt) && !z),
            12 => !lz,
            13 => lz,
            14 => o,
            _ => true,
        }
    }

    // ------------------------------------------------------------------ multiply
    #[inline]
    pub fn mul_raw(&self, a: u16, b: u16, sign: u8) -> i64 {
        let unsigned = self.sr & SR_MUL_UNSIGNED != 0;
        let mut p: i64 = if sign == 1 && unsigned {
            (a as u32 * b as u32) as i64
        } else if sign == 2 && unsigned {
            a as i64 * (b as i16 as i64)
        } else {
            (a as i16 as i64) * (b as i16 as i64)
        };
        if self.sr & SR_MUL_MODIFY == 0 {
            p <<= 1;
        }
        p
    }
    #[inline]
    pub fn mul(&self, a: u16, b: u16) -> i64 {
        self.mul_raw(a, b, 0)
    }
    #[inline]
    pub fn mulx(&self, s: u8, t: u8, v1: u16, v2: u16) -> i64 {
        match (s, t) {
            (0, 0) => self.mul_raw(v1, v2, 1),
            (0, 1) => self.mul_raw(v1, v2, 2),
            (1, 0) => self.mul_raw(v2, v1, 2),
            _ => self.mul_raw(v1, v2, 0),
        }
    }

    // ------------------------------------------------------------------ address registers
    #[inline(always)]
    pub fn inc_ar(&self, r: usize, ix: i16) -> u16 {
        let ar = self.ar[r] as u32;
        let wr = self.wr[r] as u32;
        let ix32 = ix as i32 as u32;
        let mx = (wr | 1) << 1;
        let mut nar = ar.wrapping_add(ix32);
        let dar = (nar ^ ar ^ ix32) & mx;
        if ix >= 0 {
            if dar > wr {
                nar = nar.wrapping_sub(wr + 1);
            }
        } else if ((nar.wrapping_add(wr + 1) ^ nar) & dar) <= wr {
            nar = nar.wrapping_add(wr + 1);
        }
        nar as u16
    }
    #[inline(always)]
    pub fn ar_plus1(&self, r: usize) -> u16 {
        self.inc_ar(r, 1)
    }
    #[inline(always)]
    pub fn ar_minus1(&self, r: usize) -> u16 {
        self.inc_ar(r, -1)
    }
    #[inline(always)]
    pub fn ar_plus_ix(&self, r: usize) -> u16 {
        self.inc_ar(r, self.ix[r] as i16)
    }

    // ------------------------------------------------------------------ stacks
    #[inline(always)]
    pub fn push(&mut self, s: usize, v: u16) {
        self.stacks[s].push(v);
    }
    #[inline(always)]
    pub fn pop(&mut self, s: usize) -> u16 {
        self.stacks[s].pop().unwrap_or(0)
    }
    #[inline(always)]
    pub fn top(&self, s: usize) -> u16 {
        self.stacks[s].last().copied().unwrap_or(0)
    }

    // ------------------------------------------------------------------ register file
    #[inline(always)]
    pub fn read_reg(&mut self, r: usize) -> u16 {
        match r {
            0..=3 => self.ar[r],
            4..=7 => self.ix[r - 4],
            8..=11 => self.wr[r - 8],
            12..=15 => self.pop(r - 12),
            0x10 | 0x11 => self.ac[r - 0x10].h,
            R_CR => self.cr,
            R_SR => self.sr,
            R_PRODL => self.prod.l,
            R_PRODM => self.prod.m,
            R_PRODH => self.prod.h,
            R_PRODM2 => self.prod.m2,
            R_AXL0 => self.ax[0].1,
            R_AXL1 => self.ax[1].1,
            R_AXH0 => self.ax[0].0,
            R_AXH1 => self.ax[1].0,
            R_ACL0 => self.ac[0].l,
            R_ACL1 => self.ac[1].l,
            _ => {
                let i = r - R_ACM0;
                if self.sr & SR_40_MODE_BIT != 0 {
                    let a = self.get_acc(i);
                    if a != a as i32 as i64 {
                        return if a > 0 { 0x7FFF } else { 0x8000 };
                    }
                }
                self.ac[i].m
            }
        }
    }
    #[inline(always)]
    pub fn write_reg(&mut self, r: usize, v: u16) {
        match r {
            0..=3 => self.ar[r] = v,
            4..=7 => self.ix[r - 4] = v,
            8..=11 => self.wr[r - 8] = v,
            12..=15 => self.push(r - 12, v),
            0x10 | 0x11 => self.ac[r - 0x10].h = v as u8 as i8 as i16 as u16,
            R_CR => self.cr = v & 0xFF,
            R_SR => self.sr = v,
            R_PRODL => self.prod.l = v,
            R_PRODM => self.prod.m = v,
            R_PRODH => self.prod.h = v,
            R_PRODM2 => self.prod.m2 = v,
            R_AXL0 => self.ax[0].1 = v,
            R_AXL1 => self.ax[1].1 = v,
            R_AXH0 => self.ax[0].0 = v,
            R_AXH1 => self.ax[1].0 = v,
            R_ACL0 => self.ac[0].l = v,
            R_ACL1 => self.ac[1].l = v,
            _ => {
                let i = r - R_ACM0;
                if self.sr & SR_40_MODE_BIT != 0 {
                    self.ac[i].h = if v & 0x8000 != 0 { 0xFFFF } else { 0 };
                    self.ac[i].m = v;
                    self.ac[i].l = 0;
                } else {
                    self.ac[i].m = v;
                }
            }
        }
    }

    // ------------------------------------------------------------------ memory
    #[inline(always)]
    pub fn imem(&self, a: u16) -> u16 {
        match a >> 12 {
            0 => self.iram[(a & 0xFFF) as usize],
            _ => 0,
        }
    }
    #[inline]
    pub fn dmem_read(&mut self, a: u16, ctx: &mut Ctx) -> u16 {
        match a >> 12 {
            0 => self.dram[(a & 0xFFF) as usize],
            1 => self.coef[(a & 0x7FF) as usize],
            0xF => self.ifx_read(a, ctx),
            _ => 0,
        }
    }
    #[inline]
    pub fn dmem_write(&mut self, a: u16, v: u16, ctx: &mut Ctx) {
        self.side_effects += 1;
        match a >> 12 {
            0 => self.dram[(a & 0xFFF) as usize] = v,
            0xF => self.ifx_write(a, v, ctx),
            _ => {}
        }
    }

    fn ifx_read(&mut self, a: u16, ctx: &mut Ctx) -> u16 {
        let r = (a & 0xFF) as usize;
        match r {
            0xFC => {
                if self.dmb_valid {
                    self.note_empty_poll();
                }
                self.dmb_hi | if self.dmb_valid { 0x8000 } else { 0 }
            }
            0xFD => self.dmb as u16,
            0xFE => {
                if !self.cmb_valid {
                    self.note_empty_poll();
                }
                ((self.cmb >> 16) as u16 & 0x7FFF) | if self.cmb_valid { 0x8000 } else { 0 }
            }
            0xFF => {
                self.side_effects += 1;
                let v = self.cmb as u16;
                self.cmb_valid = false;
                v
            }
            0xD3 => {
                self.side_effects += 1;
                self.accel_raw_read(ctx)
            }
            0xC9 => self.ifx[r] & !4, // DMA never busy
            _ => self.ifx[r],
        }
    }
    /// Taken backward branch: arriving at the same place with identical registers and nothing
    /// written since means a pure polling loop; nothing changes until the CPU acts.
    #[inline]
    fn check_spin(&mut self) {
        // Cheap filter: a spin repeats the same backward branch with no memory side effects.
        if self.pc != self.last_back.0 || self.side_effects != self.last_back.2 {
            self.last_back = (self.pc, 0, self.side_effects);
            return;
        }
        self.check_spin_regs();
    }

    #[cold]
    fn check_spin_regs(&mut self) {
        let mut h: u64 = 0xCBF2_9CE4_8422_2325;
        let mut f = |v: u64| h = (h ^ v).wrapping_mul(0x0100_0000_01B3);
        for i in 0..4 {
            f(self.ar[i] as u64 | (self.ix[i] as u64) << 16 | (self.wr[i] as u64) << 32);
            f(self.stacks[i].len() as u64 | (self.stacks[i].last().copied().unwrap_or(0) as u64) << 16);
        }
        for a in &self.ac {
            f(a.h as u64 | (a.m as u64) << 16 | (a.l as u64) << 32);
        }
        for x in &self.ax {
            f(x.0 as u64 | (x.1 as u64) << 16);
        }
        f(self.prod.l as u64 | (self.prod.m as u64) << 16 | (self.prod.h as u64) << 32 | (self.prod.m2 as u64) << 48);
        f(self.sr as u64 | (self.cr as u64) << 16);
        let cur = (self.pc, h, self.side_effects);
        if self.last_back == cur {
            self.idle = true;
        }
        self.last_back = cur;
    }

    /// A mailbox poll found nothing new. Two such polls from the same instruction within a few
    /// dozen steps mean the code is spinning: nothing will change until the CPU acts.
    fn note_empty_poll(&mut self) {
        let pc = self.pc.wrapping_sub(1);
        if self.last_poll.0 == pc && self.steps - self.last_poll.1 < 64 {
            self.idle = true;
        }
        self.last_poll = (pc, self.steps);
    }

    fn ifx_write(&mut self, a: u16, v: u16, ctx: &mut Ctx) {
        let r = (a & 0xFF) as usize;
        match r {
            0xFB => {
                if v & 1 != 0 {
                    self.raise_cpu_int = true;
                }
            }
            0xFC => self.dmb_hi = v & 0x7FFF,
            0xFD => {
                self.dmb = ((self.dmb_hi as u32) << 16) | v as u32;
                self.dmb_valid = true;
                if self.log_mail {
                    eprintln!("[dsp] dsp->cpu {:08X} (pc {:04X}) step {}", self.dmb | 0x8000_0000, self.pc, self.steps);
                }
            }
            0xFE | 0xFF => {}
            0xCB => {
                self.ifx[r] = v;
                self.do_dma(ctx);
            }
            0xD3 => self.accel_raw_write(v, ctx),
            _ => self.ifx[r] = v,
        }
    }

    fn do_dma(&mut self, ctx: &mut Ctx) {
        let mram = (((self.ifx[0xCE] as u32) << 16) | self.ifx[0xCF] as u32) & 0x01FF_FFFF;
        let ctl = self.ifx[0xC9];
        let dsp_addr = self.ifx[0xCD] as usize;
        let len = self.ifx[0xCB] as usize;
        let to_mram = ctl & 1 != 0;
        let iram = ctl & 2 != 0;
        let words = len / 2;
        for k in 0..words {
            let m = (mram as usize + 2 * k) % ctx.ram.len();
            let da = (dsp_addr + k) & 0xFFF;
            if to_mram {
                let v = if iram { self.iram[da] } else { self.dram[da] };
                ctx.ram[m..m + 2].copy_from_slice(&v.to_be_bytes());
            } else {
                let v = u16::from_be_bytes([ctx.ram[m], ctx.ram[m + 1]]);
                if iram {
                    self.iram[da] = v;
                    self.iram_dirty = true;
                } else {
                    self.dram[da] = v;
                }
            }
        }
        self.ifx[0xCB] = 0;
    }

    fn acc_addr(&self, hi: usize) -> u32 {
        ((self.ifx[hi] as u32) << 16) | self.ifx[hi + 1] as u32
    }
    fn set_acc_cur(&mut self, a: u32) {
        self.ifx[0xD8] = (a >> 16) as u16;
        self.ifx[0xD9] = a as u16;
    }
    fn accel_raw_read(&mut self, ctx: &mut Ctx) -> u16 {
        let end = self.acc_addr(0xD6);
        let mut addr = self.acc_addr(0xD8);
        let n = ctx.aram.len();
        let v = match self.ifx[0xD1] {
            0x5 => {
                let v = ctx.aram[addr as usize % n] as u16;
                addr += 1;
                v
            }
            0x6 => {
                let a = (addr as usize * 2) % n;
                let v = u16::from_be_bytes([ctx.aram[a], ctx.aram[(a + 1) % n]]);
                addr += 1;
                v
            }
            f => {
                eprintln!("[dsp] accelerator raw read with format {:X}", f);
                0
            }
        };
        if addr >= end {
            addr = self.acc_addr(0xD4);
        }
        self.set_acc_cur(addr);
        v
    }
    fn accel_raw_write(&mut self, v: u16, ctx: &mut Ctx) {
        let mut addr = self.acc_addr(0xD8);
        let n = ctx.aram.len();
        if self.ifx[0xD1] == 0xA {
            let a = (addr as usize * 2) % n;
            ctx.aram[a] = (v >> 8) as u8;
            ctx.aram[(a + 1) % n] = v as u8;
            addr += 1;
        } else {
            eprintln!("[dsp] accelerator raw write with format {:X}", self.ifx[0xD1]);
        }
        self.set_acc_cur(addr);
    }

    // ------------------------------------------------------------------ execution
    #[inline(always)]
    pub fn fetch(&mut self) -> u16 {
        let v = self.imem(self.pc);
        self.pc = self.pc.wrapping_add(1);
        v
    }

    fn check_exceptions(&mut self) {
        if self.ext_int_pending && self.sr & SR_EXT_INT_ENABLE != 0 {
            self.ext_int_pending = false;
            self.exceptions |= 1 << 7;
        }
        if self.exceptions == 0 {
            return;
        }
        for i in (1..8).rev() {
            if self.exceptions & (1 << i) != 0 && (self.sr & SR_INT_ENABLE != 0 || i == 7) {
                let pc = self.pc;
                let sr = self.sr;
                self.push(0, pc);
                self.push(1, sr);
                self.pc = (i * 2) as u16;
                self.exceptions &= !(1 << i);
                if i == 7 {
                    self.sr &= !SR_EXT_INT_ENABLE;
                } else {
                    self.sr &= !SR_INT_ENABLE;
                }
                self.idle = false;
                break;
            }
        }
    }

    /// Loop hardware: the loop ends when execution falls through past the last
    /// word of the body (a 2-word instruction may end exactly on the end address).
    #[inline(always)]
    fn handle_loop(&mut self) -> bool {
        if self.stacks[2].is_empty() {
            return false;
        }
        let end = self.top(2);
        let cnt = self.top(3);
        if cnt > 0 && self.pc == end.wrapping_add(1) {
            let c = cnt - 1;
            *self.stacks[3].last_mut().unwrap() = c;
            if c > 0 {
                self.pc = self.top(0);
                return true;
            } else {
                self.pop(0);
                self.pop(2);
                self.pop(3);
            }
        }
        false
    }

    /// One instruction inside a compiled block: exactly what `step` does for it (the caller
    /// has checked there is no pending exception). Returns whether the block may go on to the
    /// instruction at `next`: execution continued in sequence and nothing needs `step`'s or
    /// the run loop's attention.
    #[inline(always)]
    pub fn blk(&mut self, ctx: &mut Ctx, at: u16, opc: u16, next: u16) -> bool {
        self.pc = at.wrapping_add(1);
        ops::execute_const(self, opc, ctx);
        let looped = self.handle_loop();
        if !looped && self.pc <= at {
            self.check_spin();
        }
        self.steps += 1;
        !looped && self.pc == next && !self.idle && !self.halted && self.exceptions == 0 && !self.ext_int_pending && self.iram_ok
    }

    /// After a compiled block's instruction left pc at `start` (the block's own entry): whether
    /// the run loop would choose that same block next, so the block may simply go on.
    #[inline(always)]
    pub fn again(&self, start: u16) -> bool {
        self.pc == start && !self.idle && !self.halted && self.exceptions == 0 && !self.ext_int_pending && self.iram_ok && !self.iram_dirty
    }

    /// The compiled block starting at the current pc, if one may run now.
    #[inline(always)]
    fn block_here(&mut self) -> Option<BlockFn> {
        let c = self.compiled?;
        if self.iram_dirty {
            self.iram_dirty = false;
            self.iram_ok = self.iram[..] == c.ops[..];
            if self.log_mail {
                let diff = self.iram.iter().zip(c.ops.iter()).filter(|(a, b)| a != b).count();
                eprintln!("[dsp] IRAM changed: {diff} words differ from the compiled image");
            }
        }
        if !self.iram_ok || self.debug || self.exceptions != 0 || self.ext_int_pending || self.pc >= 0x1000 {
            return None;
        }
        c.blocks[self.pc as usize]
    }

    /// Execute one instruction.
    pub fn step(&mut self, ctx: &mut Ctx) {
        if self.exceptions != 0 || self.ext_int_pending {
            self.check_exceptions();
        }
        let at = self.pc;
        if self.debug {
            self.step_debug(at);
        }
        let opc = self.fetch();
        match self.compiled {
            // Specialised handler for this address, valid while IRAM holds the expected word.
            Some(c) if (at as usize) < 0x1000 && c.ops[at as usize] == opc => (c.fns[at as usize])(self, ctx),
            _ => ops::execute(self, opc, ctx),
        }
        // Hardware-loop repeats are not spins; only branches back are checked.
        if !self.handle_loop() && self.pc <= at {
            self.check_spin();
        }
        self.steps += 1;
    }

    #[cold]
    fn step_debug(&mut self, at: u16) {
        if self.trace.0 <= self.steps && self.steps < self.trace.1 {
            let o = self.iram[(at & 0xFFF) as usize];
            let n = self.iram[((at + 1) & 0xFFF) as usize];
            eprintln!(
                "[dt] {:>9} {at:04X}: {o:04X} {n:04X} | ac0 {:02X}.{:04X}.{:04X} ac1 {:02X}.{:04X}.{:04X} ax0 {:04X}.{:04X} ax1 {:04X}.{:04X} ar {:04X?} sr {:04X}",
                self.steps, self.ac[0].h & 0xFF, self.ac[0].m, self.ac[0].l, self.ac[1].h & 0xFF, self.ac[1].m, self.ac[1].l,
                self.ax[0].0, self.ax[0].1, self.ax[1].0, self.ax[1].1, self.ar, self.sr
            );
        }
        if PROF_ON.load(std::sync::atomic::Ordering::Relaxed) {
            PROF[(at & 0xFFF) as usize].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    // ------------------------------------------------------------------ boot ROM (emulated)
    fn loader_mail(&mut self, ctx: &mut Ctx) {
        if !self.cmb_valid {
            self.idle = true;
            return;
        }
        let m = self.cmb | 0x8000_0000;
        self.cmb_valid = false;
        let l = &mut self.loader;
        match l.pending_cmd.take() {
            None => {
                if m >> 16 == 0x80F3 {
                    l.pending_cmd = Some(m);
                }
            }
            Some(cmd) => {
                let v = m & 0x7FFF_FFFF;
                match cmd & 0xFFFF {
                    0xA001 => l.iram_mram = v,
                    0xC002 => l.iram_addr = v as u16,
                    0xA002 => l.iram_len = v as u16,
                    0xB002 => l.dram_len = v as u16,
                    0xB001 => l.dram_mram = v,
                    0xC001 => l.dram_addr = v as u16,
                    0xD001 => {
                        let (mram, addr, len) = (l.iram_mram & 0x01FF_FFFF, l.iram_addr as usize, l.iram_len as usize);
                        for k in 0..len / 2 {
                            let a = (mram as usize + 2 * k) % ctx.ram.len();
                            self.iram[(addr + k) & 0xFFF] = u16::from_be_bytes([ctx.ram[a], ctx.ram[a + 1]]);
                            self.iram_dirty = true;
                        }
                        let (dmram, daddr, dlen) = (l.dram_mram & 0x01FF_FFFF, l.dram_addr as usize, l.dram_len as usize);
                        for k in 0..dlen / 2 {
                            let a = (dmram as usize + 2 * k) % ctx.ram.len();
                            self.dram[(daddr + k) & 0xFFF] = u16::from_be_bytes([ctx.ram[a], ctx.ram[a + 1]]);
                        }
                        if self.log_mail {
                            eprintln!("[dsp] boot ucode: {} bytes from {:08X} -> iram {:04X}, start {:04X}", len, mram, addr, v);
                        }
                        // Register state the ROM leaves behind.
                        self.wr = [0xFFFF; 4];
                        self.ar = [0; 4];
                        self.ix = [0; 4];
                        self.cr = 0xFF;
                        self.sr = 0;
                        for s in &mut self.stacks {
                            s.clear();
                        }
                        self.pc = v as u16;
                        self.boot = Boot::Running;
                    }
                    _ => {}
                }
            }
        }
    }

    /// Boot ROM routine at 0x80B5 (`boot_ucode`), called by microcode switching tasks for the
    /// SDK's DSP task manager: DMA `IX3` bytes from main memory `IX0:IX1` to IRAM at `IX2`, then
    /// start at `AR0`. (The outgoing microcode saves its own DRAM before calling it.)
    fn rom_boot_ucode(&mut self, ctx: &mut Ctx) {
        let mram = ((self.ix[0] as u32) << 16 | self.ix[1] as u32) & 0x01FF_FFFF;
        let (addr, len, start) = (self.ix[2] as usize, self.ix[3] as usize, self.ar[0]);
        let n = ctx.ram.len();
        for k in 0..len / 2 {
            let a = (mram as usize + 2 * k) % n;
            self.iram[(addr + k) & 0xFFF] = u16::from_be_bytes([ctx.ram[a], ctx.ram[(a + 1) % n]]);
        }
        self.iram_dirty = true;
        self.iram_ok = false;
        if self.log_mail {
            eprintln!("[dsp] boot_ucode: {len} bytes from {mram:08X} -> iram {addr:04X}, start {start:04X}");
        }
        for s in &mut self.stacks {
            s.clear();
        }
        self.pc = start;
        // The GBA JoyBoot key task: its crypto calls routines in the real boot ROM, so it is
        // emulated at a high level instead (as Dolphin does).
        if len == 0x380 && start == 0x10 {
            let a = mram as usize;
            let h = ctx.ram.get(a..a + len).map(|b| b.iter().fold(0xCBF2_9CE4_8422_2325u64, |h, &x| (h ^ x as u64).wrapping_mul(0x100_0000_01B3)));
            if h == Some(GBA_TASK_HASH) {
                self.gba_task = 1;
                self.gba_mails.clear();
                self.send_mail(0xDCD1_0000);
            }
        }
    }

    fn send_mail(&mut self, m: u32) {
        self.dmb = m & 0x7FFF_FFFF;
        self.dmb_hi = (self.dmb >> 16) as u16;
        self.dmb_valid = true;
        self.raise_cpu_int = true;
        if self.log_mail {
            eprintln!("[dsp] dsp->cpu {m:08X} (GBA task) step {}", self.steps);
        }
    }

    /// One step of the GBA key task. Returns false while waiting for the CPU.
    fn gba_task_step(&mut self, ctx: &mut Ctx) -> bool {
        if self.dmb_valid || !self.cmb_valid {
            return false;
        }
        let m = self.cmb | 0x8000_0000;
        self.cmb_valid = false;
        match self.gba_task {
            1 => {
                if m == 0xABBA_0000 {
                    self.gba_task = 2;
                }
            }
            2 => {
                gba_crypto(ctx.ram, m & 0x01FF_FFFF, self.log_mail);
                self.gba_task = 3;
                self.send_mail(0xDCD1_0003);
            }
            3 => match m {
                // The task manager starts the next task (back to audio) or resets the DSP.
                0xCDD1_0001 => self.gba_task = 4,
                0xCDD1_0002 => {
                    self.gba_task = 0;
                    self.enter_rom(true);
                }
                _ => {}
            },
            _ => {
                self.gba_mails.push(m & 0x7FFF_FFFF);
                if self.gba_mails.len() == 10 {
                    let mails = std::mem::take(&mut self.gba_mails);
                    self.gba_task = 0;
                    self.task_switch(ctx, &mails);
                }
            }
        }
        true
    }

    /// `__DSP_exec_task` as the boot ROM carries it out: save the old task's DRAM (mails 0-2),
    /// load the new task's IRAM (3-5), restore its DRAM if it is resuming (7-9), start at mail 6.
    fn task_switch(&mut self, ctx: &mut Ctx, m: &[u32]) {
        let n = ctx.ram.len();
        let ra = |a: u32| (a & 0x01FF_FFFF) as usize;
        if m[0] != 0 {
            for k in 0..m[1] as usize / 2 {
                let a = (ra(m[0]) + 2 * k) % n;
                let v = self.dram[(m[2] as usize + k) & 0xFFF].to_be_bytes();
                ctx.ram[a] = v[0];
                ctx.ram[(a + 1) % n] = v[1];
            }
        }
        // Switching (again) to the GBA key task: emulate it, as when the ROM boots it.
        if m[4] == 0x380 {
            let a = ra(m[3]);
            let h = ctx.ram.get(a..a + 0x380).map(|b| b.iter().fold(0xCBF2_9CE4_8422_2325u64, |h, &x| (h ^ x as u64).wrapping_mul(0x100_0000_01B3)));
            if h == Some(GBA_TASK_HASH) {
                if self.log_mail {
                    eprintln!("[dsp] task switch to the GBA key task (emulated)");
                }
                self.gba_task = 1;
                self.gba_mails.clear();
                self.send_mail(0xDCD1_0000);
                return;
            }
        }
        for k in 0..m[4] as usize / 2 {
            let a = (ra(m[3]) + 2 * k) % n;
            self.iram[(m[5] as usize + k) & 0xFFF] = u16::from_be_bytes([ctx.ram[a], ctx.ram[(a + 1) % n]]);
        }
        self.iram_dirty = true;
        self.iram_ok = false;
        if m[7] != 0 {
            for k in 0..m[8] as usize / 2 {
                let a = (ra(m[7]) + 2 * k) % n;
                self.dram[(m[9] as usize + k) & 0xFFF] = u16::from_be_bytes([ctx.ram[a], ctx.ram[(a + 1) % n]]);
            }
        }
        if self.log_mail {
            eprintln!("[dsp] task switch: IRAM {} bytes from {:08X}, DRAM {} bytes from {:08X}, start {:04X}", m[4], m[3], m[8], m[7], m[6]);
        }
        for s in &mut self.stacks {
            s.clear();
        }
        self.pc = m[6] as u16;
    }

    fn enter_rom(&mut self, send_feed: bool) {
        self.boot = Boot::Loader;
        self.loader = LoaderState::default();
        if self.log_mail {
            eprintln!("[dsp] microcode entered the boot ROM at {:04X}: ar {:04X?} ix {:04X?} wr {:04X?} ax {:04X?} ac {:04X?} st {:?}", self.pc, self.ar, self.ix, self.wr, self.ax,
                self.ac.iter().map(|a| (a.h, a.m, a.l)).collect::<Vec<_>>(), self.stacks);
        }
        if send_feed {
            self.dmb = 0x8071_FEED & 0x7FFF_FFFF;
            self.dmb_hi = (self.dmb >> 16) as u16;
            self.dmb_valid = true;
        }
    }
}

const GBA_TASK_HASH: u64 = 0x8620_9180_A163_DE70;

/// The GBA JoyBoot key task's computation (parameters at `addr`). From the challenge the GBA
/// sent, it derives the key the program is encrypted with and the word the game sends back,
/// which carries the program length.
fn gba_crypto(ram: &mut [u8], addr: u32, log: bool) {
    let a = addr as usize;
    let rd = |ram: &[u8], o: usize| u32::from_be_bytes(ram[a + o..a + o + 4].try_into().unwrap());
    let challenge = u32::from_le_bytes(ram[a..a + 4].try_into().unwrap());
    let length = rd(ram, 12);
    let dest = (rd(ram, 16) & 0x01FF_FFFF) as usize;
    let key = challenge ^ 0x6F64_6573; // "sedo"
    // Program length beyond the header, in 8-byte units, as the GBA BIOS decodes it.
    let n = ((length + 7) & !7).saturating_sub(0x200) >> 3;
    let mut session = (n & 0x7F) | ((n >> 7) & 0x7F) << 8;
    if n >= 0x4000 {
        session |= 0x1_0000;
    }
    let magic = if session & 0x200 != 0 { u32::from_le_bytes(*b"sedo") } else { u32::from_le_bytes(*b"Kawa") };
    let word = session ^ magic;
    ram[dest..dest + 4].copy_from_slice(&key.to_be_bytes());
    ram[dest + 4..dest + 8].copy_from_slice(&word.to_be_bytes());
    if log {
        eprintln!("[dsp] GBA key task: challenge {challenge:08X} length {length} -> key {key:08X} word {word:08X} at {dest:08X}");
    }
}

/// External memories the DSP can reach.
/// A per-IRAM-address instruction handler (see `ops::execute_const`).
pub type Handler = fn(&mut Dsp, &mut Ctx);

/// Handlers specialised for one microcode image: `fns[a]` executes `ops[a]` (the word the
/// ucode has at IRAM address `a`); used only while IRAM still holds that word.
pub struct Compiled {
    pub ops: &'static [u16; 4096],
    pub fns: &'static [Handler; 4096],
    /// Straight-line blocks from known entry points: run up to `limit` instructions and
    /// return how many ran. Used only while all of IRAM matches `ops`.
    pub blocks: &'static [Option<BlockFn>; 4096],
}

/// See `Compiled::blocks`.
pub type BlockFn = fn(&mut Dsp, &mut Ctx, u32) -> u32;

pub struct Ctx<'a> {
    pub ram: &'a mut [u8],
    pub aram: &'a mut [u8],
}

pub fn round40(v: i64) -> i64 {
    if v & 0x10000 != 0 {
        (v + 0x8000) & !0xFFFF
    } else {
        (v + 0x7FFF) & !0xFFFF
    }
}

impl Dsp {
    fn run_inner(&mut self, cycles: u32, ram: &mut [u8], aram: &mut [u8], out: &mut DspOut) {
        if self.halted {
            return;
        }
        self.debug = self.trace.0 != u64::MAX || PROF_ON.load(std::sync::atomic::Ordering::Relaxed);
        let mut ctx = Ctx { ram, aram };
        let mut n = 0;
        self.idle = false;
        while n < cycles {
            match self.boot {
                Boot::Loader => {
                    self.loader_mail(&mut ctx);
                    if self.idle {
                        break;
                    }
                    n += 8;
                }
                Boot::Running => {
                    if self.gba_task != 0 {
                        if !self.gba_task_step(&mut ctx) {
                            self.idle = true;
                            break;
                        }
                        n += 8;
                        continue;
                    }
                    if self.pc == 0x80B5 {
                        self.rom_boot_ucode(&mut ctx);
                        continue;
                    }
                    if self.pc == 0x80BC {
                        // The same routine with a DRAM transfer first: AX1.L bytes from main memory
                        // AX0.H:AX0.L to DRAM at AX1.H.
                        let mram = ((self.ax[0].0 as u32) << 16 | self.ax[0].1 as u32) & 0x01FF_FFFF;
                        let (addr, len) = (self.ax[1].0 as usize, self.ax[1].1 as usize);
                        let nr = ctx.ram.len();
                        for k in 0..len / 2 {
                            let a = (mram as usize + 2 * k) % nr;
                            self.dram[(addr + k) & 0xFFF] = u16::from_be_bytes([ctx.ram[a], ctx.ram[(a + 1) % nr]]);
                        }
                        if self.log_mail {
                            eprintln!("[dsp] boot ROM DRAM load: {len} bytes from {mram:08X} -> dram {addr:04X}");
                        }
                        self.rom_boot_ucode(&mut ctx);
                        continue;
                    }
                    // Boot ROM mailbox helpers (as called by SDK microcode):
                    // 0x807E waits until the DSP->CPU mailbox is empty, 0x8078 until a CPU mail arrives.
                    if self.pc == 0x807E || self.pc == 0x8078 {
                        let wait = if self.pc == 0x807E { self.dmb_valid } else { !self.cmb_valid };
                        if wait {
                            self.idle = true;
                            n += 8;
                            break;
                        }
                        // The routine leaves the mailbox's high half (with its full bit) in ac0.m.
                        let hi = if self.pc == 0x807E {
                            self.dmb_hi | if self.dmb_valid { 0x8000 } else { 0 }
                        } else {
                            ((self.cmb >> 16) as u16 & 0x7FFF) | 0x8000
                        };
                        self.write_reg(R_ACM0, hi);
                        self.pc = self.stacks[0].pop().unwrap_or(0);
                        n += 4;
                        continue;
                    }
                    if self.pc & 0xF000 == 0x8000 {
                        // Microcode jumped back into the boot ROM: reset entry greets again.
                        let feed = self.pc == 0x8000;
                        self.enter_rom(feed);
                        continue;
                    }
                    match self.block_here() {
                        Some(b) => n += b(self, &mut ctx, cycles - n),
                        None => {
                            self.step(&mut ctx);
                            n += 1;
                        }
                    }
                    if self.halted {
                        break;
                    }
                    if self.idle {
                        // Spinning on an empty mailbox: nothing changes until the CPU acts.
                        if self.exceptions == 0 && !(self.ext_int_pending && self.sr & SR_EXT_INT_ENABLE != 0) {
                            break;
                        }
                        self.idle = false;
                    }
                }
            }
        }
        if self.raise_cpu_int {
            self.raise_cpu_int = false;
            out.interrupt = true;
        }
    }
}

impl DspCore for Dsp {
    fn snap(&mut self, s: &mut snap::Snap) {
        self.snap_state(s);
    }
    fn debug_dump(&self) {
        let d = |a: usize, b: usize| {
            for r in (a..b).step_by(8) {
                let w: Vec<String> = (r..r + 8).map(|i| format!("{:04X}", self.iram[i & 0xFFF])).collect();
                eprintln!("  iram {r:04X}: {}", w.join(" "));
            }
        };
        let _ = std::fs::create_dir_all("dumps");
        let be = |v: &[u16]| v.iter().flat_map(|w| w.to_be_bytes()).collect::<Vec<u8>>();
        let _ = std::fs::write("dumps/dsp_iram.bin", be(&self.iram));
        let _ = std::fs::write("dumps/dsp_dram.bin", be(&self.dram));
        d(0x0000, 0x0048);
        d(0x06C0, 0x06F8);
        eprintln!("  pc {:04X} sr {:04X} steps {}", self.pc, self.sr, self.steps);
        eprintln!("  ar {:04X?} ix {:04X?} wr {:04X?} ax {:04X?} cr {:04X} stacks {:04X?}", self.ar, self.ix, self.wr, self.ax, self.cr, self.stacks);
    }
    fn cpu_mail(&mut self, mail: u32) {
        if self.log_mail {
            eprintln!("[dsp] cpu->dsp {:08X} step {}", mail | 0x8000_0000, self.steps);
        }
        self.cmb = mail;
        self.cmb_valid = true;
        self.idle = false;
    }
    fn reset(&mut self) {
        self.in_reset = true;
        self.exceptions = 0;
        self.ext_int_pending = false;
        self.cmb_valid = false;
        self.dmb_valid = false;
        self.idle = false;
        for s in &mut self.stacks {
            s.clear();
        }
        self.enter_rom(false);
    }
    fn set_halt(&mut self, halt: bool) {
        let was = self.halted;
        self.halted = halt;
        if was && !halt && self.in_reset {
            // Leaving reset: the boot ROM greets the CPU and waits for a task.
            self.in_reset = false;
            self.enter_rom(true);
        }
        self.idle = false;
    }
    fn cpu_interrupt(&mut self) {
        self.ext_int_pending = true;
        self.idle = false;
    }
    fn run(&mut self, cycles: u32, ram: &mut [u8], aram: &mut [u8], out: &mut DspOut) {
        let steps0 = self.steps;
        self.run_inner(cycles, ram, aram, out);
        DSP_STEPS.fetch_add(self.steps - steps0, std::sync::atomic::Ordering::Relaxed);
    }
    fn cpu_mail_pending(&self) -> bool {
        self.cmb_valid
    }
    fn ack_dsp_mail(&mut self) {
        self.dmb_valid = false;
        self.idle = false;
    }
    fn dsp_mail(&self) -> Option<u32> {
        if self.dmb_valid {
            Some(self.dmb | 0x8000_0000)
        } else {
            None
        }
    }
}

/// Optional per-address execution counts (profiling).
/// Total DSP instructions executed (profiling).
pub static DSP_STEPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static PROF_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[allow(clippy::declare_interior_mutable_const)]
const PZ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static PROF: [std::sync::atomic::AtomicU64; 4096] = [PZ; 4096];

snap::snap_fields!(Acc { h, m, l });
snap::snap_fields!(Prod { l, m, h, m2 });
snap::snap_fields!(Stack { v, n });
snap::snap_fields!(LoaderState { pending_cmd, iram_mram, iram_addr, iram_len, dram_mram, dram_addr, dram_len });

impl Dsp {
    pub fn snap_state(&mut self, s: &mut snap::Snap) {
        s.section("dspregs");
        snap::fields!(s, self; ar, ix, wr, stacks, ac, ax, prod, sr, cr, pc);
        s.section("dspmem");
        snap::fields!(s, self; iram, dram, coef, ifx);
        s.section("dspmisc");
        snap::fields!(s, self; gba_task, gba_mails, cmb, cmb_valid, dmb_hi, dmb, dmb_valid, halted, in_reset, exceptions,
            ext_int_pending, loader, idle, last_poll, side_effects, last_back, raise_cpu_int, steps);
        let mut loader_mode = self.boot == Boot::Loader;
        s.field(&mut loader_mode);
        if s.is_loading() {
            self.boot = if loader_mode { Boot::Loader } else { Boot::Running };
            // Recheck IRAM against the compiled microcode (this build may not have it).
            self.iram_dirty = true;
            self.iram_ok = false;
        }
    }
}
