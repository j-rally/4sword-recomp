//! Audio: AI (sample rate/streaming regs), DSP interface (mailboxes, CSR, AI DMA), ARAM + ARAM DMA.
//!
//! The DSP itself is behind the `DspCore` trait so the low-level DSP interpreter can be plugged in.

use crate::{HostIo, EV_AI_DMA, EV_AI_STREAM, EV_ARAM_DMA, EV_DSP};
use cpu::{Cpu, CPU_HZ};

pub const ARAM_SIZE: usize = 16 * 1024 * 1024;

/// Interface the DSP implementation provides to the DSP interface block.
pub trait DspCore {
    /// CPU wrote the CPU->DSP mailbox (complete 32-bit mail).
    fn cpu_mail(&mut self, mail: u32);
    /// DSP reset asserted (true) / released (false); halt state.
    fn reset(&mut self);
    fn set_halt(&mut self, halt: bool);
    /// CPU raised the DSP interrupt (CSR.PIINT).
    fn cpu_interrupt(&mut self);
    /// Run the DSP for the given number of DSP cycles. Returns mails sent to the CPU
    /// and whether the DSP raised an interrupt to the CPU.
    fn run(&mut self, cycles: u32, ram: &mut [u8], aram: &mut [u8], out: &mut DspOut);
    /// Is the CPU->DSP mailbox still unread by the DSP?
    fn cpu_mail_pending(&self) -> bool;
    fn ack_dsp_mail(&mut self);
    fn dsp_mail(&self) -> Option<u32>;
    /// Debug output of internal state.
    fn debug_dump(&self) {}
    /// Save or load the DSP core.
    fn snap(&mut self, s: &mut snap::Snap);
}

#[derive(Default)]
pub struct DspOut {
    pub interrupt: bool,
}

pub struct Audio {
    // AI
    aicr: u32,
    aivr: u32,
    aiscnt: u32,
    aiit: u32,
    scnt_time: u64,
    // DSP interface
    mbox_cpu_hi: u16,
    csr: u16,
    ar_size: u16,
    ar_mode: u16,
    ar_refresh: u16,
    ar_mm: u32,
    ar_ar: u32,
    ar_cnt: u32,
    ai_dma_start: u32,
    ai_dma_ctrl: u16,
    ai_cur_addr: u32,
    ai_cur_left: u32,
    ai_running: bool,
    pub aram: Vec<u8>,
    pub core: Box<dyn DspCore>,
    dsp_running: bool,
    last_dsp_time: u64,
}

const CSR_RES: u16 = 0x0001;
const CSR_PIINT: u16 = 0x0002;
const CSR_HALT: u16 = 0x0004;
const CSR_AIDINT: u16 = 0x0008;
const CSR_AIDINTMSK: u16 = 0x0010;
const CSR_ARINT: u16 = 0x0020;
const CSR_ARINTMSK: u16 = 0x0040;
const CSR_DSPINT: u16 = 0x0080;
const CSR_DSPINTMSK: u16 = 0x0100;
const CSR_DSPDMA: u16 = 0x0200;

/// DSP time slice (CPU cycles) between DSP runs.
const DSP_SLICE: u64 = 2000;

impl Audio {
    pub fn new() -> Audio {
        Audio {
            aicr: 0,
            aivr: 0,
            aiscnt: 0,
            aiit: 0,
            scnt_time: 0,
            mbox_cpu_hi: 0,
            csr: CSR_HALT,
            ar_size: 0,
            ar_mode: 1,
            ar_refresh: 0,
            ar_mm: 0,
            ar_ar: 0,
            ar_cnt: 0,
            ai_dma_start: 0,
            ai_dma_ctrl: 0,
            ai_cur_addr: 0,
            ai_cur_left: 0,
            ai_running: false,
            aram: vec![0; ARAM_SIZE],
            core: Box::new(NullDsp::default()),
            dsp_running: false,
            last_dsp_time: 0,
        }
    }

    pub fn start(&mut self, c: &mut Cpu) {
        self.last_dsp_time = c.now();
        c.schedule(DSP_SLICE, EV_DSP, 0);
    }

    pub fn ai_irq(&self) -> bool {
        self.aicr & 8 != 0 && self.aicr & 4 != 0
    }
    pub fn dsp_irq(&self) -> bool {
        (self.csr & CSR_AIDINT != 0 && self.csr & CSR_AIDINTMSK != 0)
            || (self.csr & CSR_ARINT != 0 && self.csr & CSR_ARINTMSK != 0)
            || (self.csr & CSR_DSPINT != 0 && self.csr & CSR_DSPINTMSK != 0)
    }

    /// DMA output sample rate (Hz).
    pub fn dma_rate(&self) -> u32 {
        if self.aicr & 0x40 != 0 { 32000 } else { 48000 }
    }

    // ---------------------------------------------------------------- AI regs (0xCC006C00)
    /// Streaming sample clock (AICR.AISFR: 0 = 32 kHz, 1 = 48 kHz).
    fn stream_rate(&self) -> u64 {
        if self.aicr & 2 != 0 { 48000 } else { 32000 }
    }
    fn playing(&self) -> bool {
        self.aicr & 1 != 0
    }
    /// Bring AISCNT up to date with the current time.
    fn update_scnt(&mut self, c: &Cpu) {
        let now = c.now();
        if self.playing() {
            let rate = self.stream_rate();
            let elapsed = now.saturating_sub(self.scnt_time);
            let n = elapsed * rate / CPU_HZ;
            if n > 0 {
                self.aiscnt = self.aiscnt.wrapping_add(n as u32);
                self.scnt_time += n * CPU_HZ / rate;
            }
        } else {
            self.scnt_time = now;
        }
    }
    /// Schedule the AIIT compare interrupt.
    fn schedule_aiit(&mut self, c: &mut Cpu) {
        c.sched.cancel(EV_AI_STREAM);
        if self.playing() && self.aicr & 0x10 != 0 {
            let rate = self.stream_rate();
            let until = self.aiit.wrapping_sub(self.aiscnt) as u64;
            if until < 0x8000_0000 {
                let t = self.scnt_time + until.max(1) * CPU_HZ / rate;
                c.schedule(t.saturating_sub(c.now()).max(1), EV_AI_STREAM, 0);
            }
        }
    }

    pub fn ai_read(&mut self, c: &mut Cpu, off: u32) -> u32 {
        self.update_scnt(c);
        match off & 0x3FC {
            0x00 => self.aicr,
            0x04 => self.aivr,
            0x08 => self.aiscnt,
            0x0C => self.aiit,
            _ => 0,
        }
    }
    pub fn ai_write(&mut self, c: &mut Cpu, off: u32, v: u32) {
        self.update_scnt(c);
        match off & 0x3FC {
            0x00 => {
                let clear_int = v & 8 != 0;
                self.aicr = (v & !8 & !0x20) | (self.aicr & 8);
                if clear_int {
                    self.aicr &= !8;
                }
                if v & 0x20 != 0 {
                    self.aiscnt = 0;
                }
                self.scnt_time = c.now();
            }
            0x04 => self.aivr = v,
            0x08 => self.aiscnt = v,
            0x0C => self.aiit = v,
            _ => {}
        }
        self.schedule_aiit(c);
    }
    pub fn ai_stream_event(&mut self, c: &mut Cpu) {
        self.update_scnt(c);
        if self.playing() && self.aicr & 0x10 != 0 && self.aiscnt.wrapping_sub(self.aiit) < 0x8000_0000 {
            self.aicr |= 8;
        }
    }

    // ---------------------------------------------------------------- DSP interface (0xCC005000)
    pub fn dsp_read16(&mut self, c: &mut Cpu, off: u32) -> u16 {
        self.catch_up(c);
        match off & 0x1FE {
            0x00 => self.mbox_cpu_hi | if self.core.cpu_mail_pending() { 0x8000 } else { 0 },
            0x02 => 0,
            0x04 => match self.core.dsp_mail() {
                Some(m) => ((m >> 16) as u16) | 0x8000,
                None => 0,
            },
            0x06 => match self.core.dsp_mail() {
                Some(m) => {
                    self.core.ack_dsp_mail();
                    m as u16
                }
                None => 0,
            },
            0x0A => self.csr & !CSR_DSPDMA | if self.dma_busy(c) { CSR_DSPDMA } else { 0 },
            0x12 => self.ar_size,
            0x16 => self.ar_mode | 1,
            0x1A => self.ar_refresh,
            0x20 => (self.ar_mm >> 16) as u16,
            0x22 => self.ar_mm as u16,
            0x24 => (self.ar_ar >> 16) as u16,
            0x26 => self.ar_ar as u16,
            0x28 => (self.ar_cnt >> 16) as u16,
            0x2A => self.ar_cnt as u16,
            0x30 => (self.ai_dma_start >> 16) as u16,
            0x32 => self.ai_dma_start as u16,
            0x36 => self.ai_dma_ctrl,
            0x3A => (self.ai_cur_left / 32) as u16,
            _ => 0,
        }
    }

    fn dma_busy(&self, _c: &Cpu) -> bool {
        self.csr & CSR_DSPDMA != 0
    }

    pub fn dsp_write16(&mut self, c: &mut Cpu, off: u32, v: u16) {
        self.catch_up(c);
        match off & 0x1FE {
            0x00 => self.mbox_cpu_hi = v & 0x7FFF,
            0x02 => {
                let mail = ((self.mbox_cpu_hi as u32) << 16) | v as u32;
                self.core.cpu_mail(mail);
            }
            0x0A => {
                let old = self.csr;
                // Interrupt flags are cleared by writing 1.
                let clear = v & (CSR_AIDINT | CSR_ARINT | CSR_DSPINT);
                let keep = old & (CSR_AIDINT | CSR_ARINT | CSR_DSPINT | CSR_DSPDMA) & !clear;
                self.csr = (v & !(CSR_AIDINT | CSR_ARINT | CSR_DSPINT | CSR_DSPDMA | CSR_PIINT | CSR_RES)) | keep;
                if v & CSR_RES != 0 {
                    self.core.reset();
                    self.dsp_running = false;
                }
                let halt = self.csr & CSR_HALT != 0;
                self.core.set_halt(halt);
                self.dsp_running = !halt;
                if std::env::var_os("FSA_LOG_CSR").is_some() {
                    eprintln!("[csr] write {v:04X} (old {old:04X}) t={}", c.now());
                }
                if v & CSR_PIINT != 0 {
                    self.core.cpu_interrupt();
                }
            }
            0x12 => self.ar_size = v,
            0x16 => self.ar_mode = v,
            0x1A => self.ar_refresh = v,
            0x20 => self.ar_mm = (self.ar_mm & 0xFFFF) | ((v as u32) << 16),
            0x22 => self.ar_mm = (self.ar_mm & 0xFFFF_0000) | v as u32,
            0x24 => self.ar_ar = (self.ar_ar & 0xFFFF) | ((v as u32) << 16),
            0x26 => self.ar_ar = (self.ar_ar & 0xFFFF_0000) | v as u32,
            0x28 => self.ar_cnt = (self.ar_cnt & 0xFFFF) | ((v as u32) << 16),
            0x2A => {
                self.ar_cnt = (self.ar_cnt & 0xFFFF_0000) | v as u32;
                self.aram_dma(c);
            }
            0x30 => self.ai_dma_start = (self.ai_dma_start & 0xFFFF) | (((v & 0x3FF) as u32) << 16),
            0x32 => self.ai_dma_start = (self.ai_dma_start & 0xFFFF_0000) | (v & 0xFFE0) as u32,
            0x36 => {
                let was = self.ai_dma_ctrl & 0x8000 != 0;
                self.ai_dma_ctrl = v;
                let now = v & 0x8000 != 0;
                if now && !was && !self.ai_running {
                    self.ai_running = true;
                    self.ai_reload(c);
                } else if !now {
                    self.ai_running = false;
                }
            }
            _ => {}
        }
    }

    fn aram_dma(&mut self, c: &mut Cpu) {
        let to_mram = self.ar_cnt & 0x8000_0000 != 0;
        let len = (self.ar_cnt & 0x7FFF_FFFF) as usize;
        let mm = self.ar_mm & 0x01FF_FFE0;
        let ar = (self.ar_ar & 0x00FF_FFE0) as usize;
        for k in 0..len {
            let a = (ar + k) % ARAM_SIZE;
            let m = mm.wrapping_add(k as u32);
            if to_mram {
                c.ram_slice_mut(m, 1)[0] = self.aram[a];
            } else {
                self.aram[a] = c.ram_slice(m, 1)[0];
            }
        }
        self.ar_cnt &= 0x8000_0000;
        self.csr |= CSR_DSPDMA;
        // ~ 160 MB/s.
        c.schedule(16 + len as u64 * CPU_HZ / 160_000_000, EV_ARAM_DMA, 0);
    }
    pub fn aram_done(&mut self) {
        self.csr &= !CSR_DSPDMA;
        self.csr |= CSR_ARINT;
    }

    /// Latch the AI DMA registers and start playing that buffer; raise AID.
    fn ai_reload(&mut self, c: &mut Cpu) {
        self.ai_cur_addr = self.ai_dma_start;
        self.ai_cur_left = ((self.ai_dma_ctrl & 0x7FFF) as u32) * 32;
        if std::env::var_os("FSA_LOG_AI").is_some() {
            let b = c.ram_slice(self.ai_cur_addr, self.ai_cur_left as usize);
            let pk = b.chunks_exact(2).map(|p| i16::from_be_bytes([p[0], p[1]]).unsigned_abs()).max().unwrap_or(0);
            eprintln!("[ai] start {:08X} len {:X} peak-at-start {pk} t={}", self.ai_cur_addr, self.ai_cur_left, c.now());
        }
        self.csr |= CSR_AIDINT;
        let frames = (self.ai_cur_left / 4).max(1) as u64;
        c.schedule(frames * CPU_HZ / self.dma_rate() as u64, EV_AI_DMA, 0);
    }

    /// The current AI DMA buffer finished playing: hand it to the host and start the next.
    pub fn aid_event(&mut self, c: &mut Cpu, io: &mut HostIo) {
        if !self.ai_running {
            self.ai_cur_left = 0;
            return;
        }
        let n = self.ai_cur_left as usize;
        let buf = c.ram_slice(self.ai_cur_addr, n);
        if std::env::var_os("FSA_LOG_AI").is_some() {
            let pk = buf.chunks_exact(2).map(|p| i16::from_be_bytes([p[0], p[1]]).unsigned_abs()).max().unwrap_or(0);
            eprintln!("[ai] end   {:08X} peak-at-end {pk}", self.ai_cur_addr);
        }
        io.audio_rate = self.dma_rate();
        for pair in buf.chunks_exact(4) {
            // Stored as big-endian [R, L].
            let r = i16::from_be_bytes([pair[0], pair[1]]);
            let l = i16::from_be_bytes([pair[2], pair[3]]);
            io.audio.push(l);
            io.audio.push(r);
        }
        self.ai_cur_left = 0;
        if self.ai_dma_ctrl & 0x8000 != 0 {
            self.ai_reload(c);
        } else {
            self.ai_running = false;
        }
    }

    /// Run the DSP up to the current CPU time.
    fn catch_up(&mut self, c: &mut Cpu) {
        let now = c.now();
        let dt = now.saturating_sub(self.last_dsp_time);
        self.last_dsp_time = now;
        if self.dsp_running && dt > 0 {
            let mut out = DspOut::default();
            // DSP runs at CPU/6.
            let cycles = (dt / 6).max(1) as u32;
            let ram: &mut [u8] = &mut c.ram[..cpu::RAM_SIZE];
            DSP_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if TIMING.load(std::sync::atomic::Ordering::Relaxed) {
                let t = std::time::Instant::now();
                self.core.run(cycles, ram, &mut self.aram, &mut out);
                DSP_NANOS.fetch_add(t.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
            } else {
                self.core.run(cycles, ram, &mut self.aram, &mut out);
            }
            if out.interrupt {
                self.csr |= CSR_DSPINT;
            }
        }
    }

    pub fn dsp_event(&mut self, c: &mut Cpu, _param: u64) {
        self.catch_up(c);
        c.schedule(DSP_SLICE, EV_DSP, 0);
    }
}

/// Measure host time spent in the DSP (profiling; off by default).
pub static TIMING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Number of DSP catch-up runs (profiling).
pub static DSP_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Host time spent running the DSP (profiling).
pub static DSP_NANOS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl Default for Audio {
    fn default() -> Self {
        Self::new()
    }
}

/// Placeholder DSP: performs only the boot-ROM handshake so the game does not hang.
#[derive(Default)]
pub struct NullDsp {
    out: std::collections::VecDeque<u32>,
    inbox: Option<u32>,
    log: u32,
}

impl DspCore for NullDsp {
    fn snap(&mut self, s: &mut snap::Snap) {
        let mut out: Vec<u32> = self.out.iter().copied().collect();
        s.field(&mut out);
        self.out = out.into();
        s.field(&mut self.inbox);
    }
    fn cpu_mail(&mut self, mail: u32) {
        if self.log < 64 {
            self.log += 1;
            eprintln!("[dsp] cpu->dsp {:08X}", mail);
        }
        self.inbox = None;
    }
    fn reset(&mut self) {
        self.out.clear();
    }
    fn set_halt(&mut self, halt: bool) {
        if !halt && self.out.is_empty() {
            self.out.push_back(0x8071_FEED);
        }
    }
    fn cpu_interrupt(&mut self) {}
    fn run(&mut self, _cycles: u32, _ram: &mut [u8], _aram: &mut [u8], _out: &mut DspOut) {}
    fn cpu_mail_pending(&self) -> bool {
        self.inbox.is_some()
    }
    fn ack_dsp_mail(&mut self) {
        self.out.pop_front();
    }
    fn dsp_mail(&self) -> Option<u32> {
        self.out.front().copied()
    }
}

impl Audio {
    pub fn snap(&mut self, s: &mut snap::Snap) {
        s.section("ai");
        snap::fields!(s, self; aicr, aivr, aiscnt, aiit, scnt_time, mbox_cpu_hi, csr, ar_size, ar_mode,
            ar_refresh, ar_mm, ar_ar, ar_cnt, ai_dma_start, ai_dma_ctrl, ai_cur_addr, ai_cur_left,
            ai_running, dsp_running, last_dsp_time);
        s.section("aram");
        s.field(&mut self.aram);
        s.section("dsp");
        self.core.snap(s);
    }
}
