//! Gekko (PowerPC 750CXe) guest state, memory, scheduler and interpreter.
//!
//! Instruction semantics live in `ops` as small always-inline functions. The interpreter calls
//! them through `table::exec`; the static recompiler emits direct calls to the same functions
//! with constant operands, so both execution paths share one definition of every instruction.

pub mod interp;
pub mod ops;
pub mod sched;
pub mod table;

pub use sched::Scheduler;

pub const RAM_SIZE: usize = 0x0180_0000;
const RAM_ALLOC: usize = 0x0200_0000 + 16;
pub const RAM_MASK: u32 = 0x01FF_FFFF;
pub const LC_SIZE: usize = 0x4000;

pub const MSR_EE: u32 = 0x8000;
pub const MSR_FP: u32 = 0x2000;
pub const MSR_POW: u32 = 0x4_0000;

pub const XER_CA: u32 = 0x2000_0000;
pub const XER_OV: u32 = 0x4000_0000;
pub const XER_SO: u32 = 0x8000_0000;

pub const SPR_XER: u32 = 1;
pub const SPR_LR: u32 = 8;
pub const SPR_CTR: u32 = 9;
pub const SPR_DEC: u32 = 22;
pub const SPR_SRR0: u32 = 26;
pub const SPR_SRR1: u32 = 27;
pub const SPR_TBL_R: u32 = 268;
pub const SPR_TBU_R: u32 = 269;
pub const SPR_TBL_W: u32 = 284;
pub const SPR_TBU_W: u32 = 285;
pub const SPR_GQR0: u32 = 912;
pub const SPR_HID2: u32 = 920;
pub const SPR_WPAR: u32 = 921;
pub const SPR_DMAU: u32 = 922;
pub const SPR_DMAL: u32 = 923;

/// CPU cycles per timebase tick (486 MHz core, 40.5 MHz timebase).
pub const CYCLES_PER_TB: u64 = 12;
pub const CPU_HZ: u64 = 486_000_000;

/// Scheduler event id reserved for the decrementer.
pub const EV_DEC: u32 = 0;

/// Memory-mapped hardware (everything at 0xCC00_0000) is provided by the embedder.
pub trait Bus {
    fn read(&mut self, cpu: &mut Cpu, addr: u32, size: u32) -> u32;
    fn write(&mut self, cpu: &mut Cpu, addr: u32, size: u32, val: u32);
    /// A scheduled event (other than the decrementer) became due.
    fn event(&mut self, cpu: &mut Cpu, id: u32, param: u64);
    /// Bytes written to the write-gather pipe (0xCC008000), delivered in bursts.
    fn gather(&mut self, cpu: &mut Cpu, data: &[u8]);
    fn as_any(&mut self) -> &mut dyn std::any::Any;
}

pub struct Cpu {
    pub gpr: [u32; 32],
    /// Paired-single registers: [ps0, ps1]. ps0 doubles as the 64-bit FPR.
    pub fpr: [[f64; 2]; 32],
    pub pc: u32,
    pub lr: u32,
    pub ctr: u32,
    pub cr: u32,
    pub xer: u32,
    pub msr: u32,
    pub fpscr: u32,
    pub spr: Box<[u32; 1024]>,
    pub sr: [u32; 16],
    pub reserve: bool,
    pub reserve_addr: u32,

    pub ram: Box<[u8]>,
    pub lc: Box<[u8]>,
    pub bus: Option<Box<dyn Bus>>,
    /// Write-gather pipe bytes not yet handed to the bus. Like the hardware's 32-byte bursts;
    /// flushed before any other device access and at every slice end, so no device or
    /// interrupt can observe the difference.
    pub gather: [u8; 64],
    pub gather_n: usize,

    // Timing: `downcount` is decremented by executed code; a slice ends when it reaches zero.
    pub downcount: i64,
    pub slice: i64,
    pub time_base: u64,
    pub sched: Scheduler,
    tb_offset: u64,
    dec_value: u32,
    dec_time: u64,
    dec_gen: u64,

    /// Level-triggered external interrupt line (driven by the processor interface).
    pub ext_irq: bool,
    pub dec_pending: bool,

    pub unknown_mem_log: u32,
}

impl Cpu {
    pub fn new() -> Cpu {
        Cpu {
            gpr: [0; 32],
            fpr: [[0.0; 2]; 32],
            pc: 0,
            lr: 0,
            ctr: 0,
            cr: 0,
            xer: 0,
            msr: 0,
            fpscr: 0,
            spr: Box::new([0; 1024]),
            sr: [0; 16],
            reserve: false,
            reserve_addr: 0,
            ram: vec![0u8; RAM_ALLOC].into_boxed_slice(),
            lc: vec![0u8; LC_SIZE + 16].into_boxed_slice(),
            bus: None,
            gather: [0; 64],
            gather_n: 0,
            downcount: 0,
            slice: 0,
            time_base: 0,
            sched: Scheduler::new(),
            tb_offset: 0,
            dec_value: 0xFFFF_FFFF,
            dec_time: 0,
            dec_gen: 0,
            ext_irq: false,
            dec_pending: false,
            unknown_mem_log: 0,
        }
    }

    // ---- registers ----
    #[inline(always)]
    pub fn r(&self, i: u32) -> u32 {
        self.gpr[(i & 31) as usize]
    }
    #[inline(always)]
    pub fn set_r(&mut self, i: u32, v: u32) {
        self.gpr[(i & 31) as usize] = v;
    }
    #[inline(always)]
    pub fn r0(&self, i: u32) -> u32 {
        if i == 0 {
            0
        } else {
            self.gpr[(i & 31) as usize]
        }
    }
    #[inline(always)]
    pub fn set_crf(&mut self, field: u32, v: u32) {
        let sh = 28 - 4 * (field & 7);
        self.cr = (self.cr & !(0xF << sh)) | ((v & 0xF) << sh);
    }
    #[inline(always)]
    pub fn crf(&self, field: u32) -> u32 {
        (self.cr >> (28 - 4 * (field & 7))) & 0xF
    }
    #[inline(always)]
    pub fn set_cr0(&mut self, v: u32) {
        let s = v as i32;
        let f = if s < 0 { 8 } else if s > 0 { 4 } else { 2 } | (self.xer >> 31);
        self.cr = (self.cr & 0x0FFF_FFFF) | (f << 28);
    }
    #[inline(always)]
    pub fn ca(&self) -> u32 {
        (self.xer >> 29) & 1
    }
    #[inline(always)]
    pub fn set_ca(&mut self, c: bool) {
        self.xer = (self.xer & !XER_CA) | ((c as u32) << 29);
    }

    // ---- time ----
    #[inline(always)]
    pub fn now(&self) -> u64 {
        self.time_base.wrapping_add((self.slice - self.downcount) as u64)
    }
    pub fn begin_slice(&mut self, cycles: i64) {
        self.slice = cycles;
        self.downcount = cycles;
    }
    pub fn end_slice(&mut self) {
        self.time_base = self.now();
        self.slice = 0;
        self.downcount = 0;
    }
    /// Make the current slice end at the next block boundary (new event or interrupt appeared).
    #[inline]
    pub fn force_slice_end(&mut self) {
        if self.downcount > 0 {
            self.slice -= self.downcount;
            self.downcount = 0;
        }
    }
    pub fn schedule(&mut self, delay: u64, id: u32, param: u64) {
        let t = self.now() + delay;
        self.sched.push(t, id, param);
        self.force_slice_end();
    }
    pub fn timebase(&self) -> u64 {
        (self.now() / CYCLES_PER_TB).wrapping_add(self.tb_offset)
    }
    fn set_timebase(&mut self, v: u64) {
        self.tb_offset = v.wrapping_sub(self.now() / CYCLES_PER_TB);
    }
    pub fn dec(&self) -> u32 {
        self.dec_value.wrapping_sub(((self.now() - self.dec_time) / CYCLES_PER_TB) as u32)
    }
    fn set_dec(&mut self, v: u32) {
        // A 0 -> 1 transition of the sign bit by the write itself raises the exception.
        if self.dec() & 0x8000_0000 == 0 && v & 0x8000_0000 != 0 {
            self.dec_pending = true;
            self.force_slice_end();
        }
        self.dec_value = v;
        self.dec_time = self.now();
        self.dec_gen += 1;
        if v & 0x8000_0000 == 0 {
            self.schedule((v as u64 + 1) * CYCLES_PER_TB, EV_DEC, self.dec_gen);
        }
    }
    /// Called by the run loop when an `EV_DEC` event fires.
    pub fn dec_event(&mut self, gen: u64) {
        if gen == self.dec_gen {
            self.dec_pending = true;
        }
    }

    // ---- special purpose registers ----
    pub fn read_spr(&mut self, n: u32) -> u32 {
        match n {
            SPR_XER => self.xer,
            SPR_LR => self.lr,
            SPR_CTR => self.ctr,
            SPR_DEC => self.dec(),
            SPR_TBL_R | SPR_TBL_W => self.timebase() as u32,
            SPR_TBU_R | SPR_TBU_W => (self.timebase() >> 32) as u32,
            _ => self.spr[(n & 1023) as usize],
        }
    }
    pub fn write_spr(&mut self, n: u32, v: u32) {
        match n {
            SPR_XER => self.xer = v,
            SPR_LR => self.lr = v,
            SPR_CTR => self.ctr = v,
            SPR_DEC => self.set_dec(v),
            SPR_TBL_W => {
                let t = self.timebase();
                self.set_timebase((t & !0xFFFF_FFFF) | v as u64)
            }
            SPR_TBU_W => {
                let t = self.timebase();
                self.set_timebase((t & 0xFFFF_FFFF) | ((v as u64) << 32))
            }
            SPR_DMAL => {
                self.spr[SPR_DMAL as usize] = v;
                if v & 2 != 0 {
                    self.locked_cache_dma();
                }
            }
            _ => self.spr[(n & 1023) as usize] = v,
        }
    }
    fn locked_cache_dma(&mut self) {
        let dmau = self.spr[SPR_DMAU as usize];
        let dmal = self.spr[SPR_DMAL as usize];
        let mem = dmau & !31;
        let lc = dmal & !31;
        let mut blocks = ((dmau & 0x1F) << 2) | ((dmal >> 2) & 3);
        if blocks == 0 {
            blocks = 128;
        }
        let to_lc = dmal & 0x10 != 0;
        for i in 0..blocks * 32 {
            if to_lc {
                let b = self.read8(mem + i);
                self.write8(lc + i, b);
            } else {
                let b = self.read8(lc + i);
                self.write8(mem + i, b);
            }
        }
        self.spr[SPR_DMAL as usize] &= !2;
    }

    // ---- exceptions ----
    /// Enter an exception vector. `self.pc` must already hold the value to save in SRR0.
    pub fn exception(&mut self, vector: u32, srr1_extra: u32) {
        self.spr[SPR_SRR0 as usize] = self.pc;
        self.spr[SPR_SRR1 as usize] = (self.msr & 0x87C0_FFFF) | srr1_extra;
        self.msr &= !0x04_EF36;
        self.pc = 0x8000_0000 | vector;
    }
    pub fn rfi(&mut self) {
        let srr1 = self.spr[SPR_SRR1 as usize];
        self.msr = (self.msr & !0x87C0_FFFF) | (srr1 & 0x87C0_FFFF);
        self.msr &= !MSR_POW;
        self.pc = self.spr[SPR_SRR0 as usize] & !3;
        self.force_slice_end();
    }
    /// Take a pending asynchronous interrupt if enabled. Returns true if one was taken.
    pub fn check_interrupts(&mut self) -> bool {
        if self.msr & MSR_EE == 0 {
            return false;
        }
        if self.ext_irq {
            self.exception(0x500, 0);
            return true;
        }
        if self.dec_pending {
            self.dec_pending = false;
            self.exception(0x900, 0);
            return true;
        }
        false
    }
    #[inline]
    pub fn irq_pending(&self) -> bool {
        self.ext_irq || self.dec_pending
    }

    // ---- memory ----
    #[inline(always)]
    fn is_ram(addr: u32) -> bool {
        addr & 0x3E00_0000 == 0
    }
    #[inline(always)]
    pub fn read8(&mut self, addr: u32) -> u8 {
        if Self::is_ram(addr) {
            unsafe { *self.ram.get_unchecked((addr & RAM_MASK) as usize) }
        } else {
            self.read_slow(addr, 1) as u8
        }
    }
    #[inline(always)]
    pub fn read16(&mut self, addr: u32) -> u16 {
        if Self::is_ram(addr) {
            unsafe { u16::from_be((self.ram.as_ptr().add((addr & RAM_MASK) as usize) as *const u16).read_unaligned()) }
        } else {
            self.read_slow(addr, 2) as u16
        }
    }
    #[inline(always)]
    pub fn read32(&mut self, addr: u32) -> u32 {
        if Self::is_ram(addr) {
            unsafe { u32::from_be((self.ram.as_ptr().add((addr & RAM_MASK) as usize) as *const u32).read_unaligned()) }
        } else {
            self.read_slow(addr, 4)
        }
    }
    #[inline(always)]
    pub fn read64(&mut self, addr: u32) -> u64 {
        if Self::is_ram(addr) {
            unsafe { u64::from_be((self.ram.as_ptr().add((addr & RAM_MASK) as usize) as *const u64).read_unaligned()) }
        } else {
            ((self.read_slow(addr, 4) as u64) << 32) | self.read_slow(addr.wrapping_add(4), 4) as u64
        }
    }
    #[inline(always)]
    pub fn write8(&mut self, addr: u32, v: u8) {
        if Self::is_ram(addr) {
            unsafe { *self.ram.get_unchecked_mut((addr & RAM_MASK) as usize) = v }
        } else {
            self.write_slow(addr, 1, v as u32)
        }
    }
    #[inline(always)]
    pub fn write16(&mut self, addr: u32, v: u16) {
        if Self::is_ram(addr) {
            unsafe { (self.ram.as_mut_ptr().add((addr & RAM_MASK) as usize) as *mut u16).write_unaligned(v.to_be()) }
        } else {
            self.write_slow(addr, 2, v as u32)
        }
    }
    #[inline(always)]
    pub fn write32(&mut self, addr: u32, v: u32) {
        if Self::is_ram(addr) {
            unsafe { (self.ram.as_mut_ptr().add((addr & RAM_MASK) as usize) as *mut u32).write_unaligned(v.to_be()) }
        } else {
            self.write_slow(addr, 4, v)
        }
    }
    #[inline(always)]
    pub fn write64(&mut self, addr: u32, v: u64) {
        if Self::is_ram(addr) {
            unsafe { (self.ram.as_mut_ptr().add((addr & RAM_MASK) as usize) as *mut u64).write_unaligned(v.to_be()) }
        } else {
            self.write_slow(addr, 4, (v >> 32) as u32);
            self.write_slow(addr.wrapping_add(4), 4, v as u32);
        }
    }

    #[cold]
    #[inline(never)]
    fn read_slow(&mut self, addr: u32, size: u32) -> u32 {
        if addr >> 16 == 0xE000 && (addr & 0xFFFF) < LC_SIZE as u32 {
            let o = (addr & 0x3FFF) as usize;
            let mut v = 0u32;
            for i in 0..size as usize {
                v = (v << 8) | self.lc[o + i] as u32;
            }
            return v;
        }
        if addr >> 24 == 0xCC {
            self.flush_gather();
            if let Some(mut bus) = self.bus.take() {
                let v = bus.read(self, addr, size);
                self.bus = Some(bus);
                return v;
            }
            return 0;
        }
        if self.unknown_mem_log < 32 {
            self.unknown_mem_log += 1;
            eprintln!("[mem] read{} from unmapped {:08X} (pc {:08X})", size * 8, addr, self.pc);
        }
        0
    }

    /// Hand pending write-gather bytes to the bus.
    #[inline]
    pub fn flush_gather(&mut self) {
        if self.gather_n == 0 {
            return;
        }
        if let Some(mut bus) = self.bus.take() {
            let data = self.gather;
            let n = std::mem::replace(&mut self.gather_n, 0);
            bus.gather(self, &data[..n]);
            self.bus = Some(bus);
        }
    }

    #[cold]
    #[inline(never)]
    fn write_slow(&mut self, addr: u32, size: u32, val: u32) {
        if addr >> 16 == 0xE000 && (addr & 0xFFFF) < LC_SIZE as u32 {
            let o = (addr & 0x3FFF) as usize;
            for i in 0..size as usize {
                self.lc[o + i] = (val >> (8 * (size as usize - 1 - i))) as u8;
            }
            return;
        }
        if addr >> 12 == 0xCC008 {
            let n = self.gather_n;
            match size {
                4 => self.gather[n..n + 4].copy_from_slice(&val.to_be_bytes()),
                2 => self.gather[n..n + 2].copy_from_slice(&(val as u16).to_be_bytes()),
                _ => self.gather[n] = val as u8,
            }
            self.gather_n = n + size as usize;
            if self.gather_n >= 32 {
                self.flush_gather();
            }
            return;
        }
        if addr >> 24 == 0xCC {
            self.flush_gather();
            if let Some(mut bus) = self.bus.take() {
                bus.write(self, addr, size, val);
                self.bus = Some(bus);
            }
            return;
        }
        if self.unknown_mem_log < 32 {
            self.unknown_mem_log += 1;
            eprintln!("[mem] write{} {:X} to unmapped {:08X} (pc {:08X})", size * 8, val, addr, self.pc);
        }
    }

    /// Direct RAM slice access for devices doing DMA (physical or effective address).
    pub fn ram_slice(&self, addr: u32, len: usize) -> &[u8] {
        let o = (addr & RAM_MASK) as usize;
        &self.ram[o..o + len]
    }
    pub fn ram_slice_mut(&mut self, addr: u32, len: usize) -> &mut [u8] {
        let o = (addr & RAM_MASK) as usize;
        &mut self.ram[o..o + len]
    }
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Cpu {
    /// Save or load all guest CPU state (not the bus: the embedder snaps that).
    /// Write-gather bytes must be flushed first; state is only taken between slices.
    pub fn snap(&mut self, s: &mut snap::Snap) {
        s.section("cpu");
        s.field(&mut self.gpr);
        s.field(&mut self.fpr);
        s.field(&mut self.pc);
        s.field(&mut self.lr);
        s.field(&mut self.ctr);
        s.field(&mut self.cr);
        s.field(&mut self.xer);
        s.field(&mut self.msr);
        s.field(&mut self.fpscr);
        s.field(&mut self.spr);
        s.field(&mut self.sr);
        s.field(&mut self.reserve);
        s.field(&mut self.reserve_addr);
        s.field(&mut self.gather);
        s.field(&mut self.gather_n);
        s.field(&mut self.downcount);
        s.field(&mut self.slice);
        s.field(&mut self.time_base);
        s.field(&mut self.tb_offset);
        s.field(&mut self.dec_value);
        s.field(&mut self.dec_time);
        s.field(&mut self.dec_gen);
        s.field(&mut self.ext_irq);
        s.field(&mut self.dec_pending);
        s.section("sched");
        s.field(&mut self.sched);
        s.section("ram");
        s.field(&mut self.ram);
        s.field(&mut self.lc);
    }
}
