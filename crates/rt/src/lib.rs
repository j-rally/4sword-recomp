//! Runtime: boots the recompiled game and runs it, field by field.

use cpu::{Cpu, EV_DEC};
use hw::Hw;
use std::path::Path;

pub type BlockFn = fn(&mut Cpu);

pub struct System {
    pub cpu: Cpu,
    table: Vec<Option<BlockFn>>,
    table_base: u32,
    /// Entries that are the head of an idle loop (load, test, branch back), same indexing as `table`.
    idle: Vec<bool>,
    /// Blocks run through the interpreter because no recompiled entry existed (pc -> count).
    pub interp_hits: std::collections::HashMap<u32, u64>,
    pub interp_only: bool,
    interp_mimic: bool,
    /// Identifies the game build: a hash of the boot image and the recompiled entry table.
    /// Save states and netplay peers must match it.
    pub fingerprint: u64,
    /// The fingerprint version-3 states carry.
    legacy_fingerprint: u64,
}

/// Save-state format version: bump when any snapped struct changes.
pub const STATE_VERSION: u32 = 4;
/// The oldest save-state version this build still reads.
const STATE_VERSION_MIN: u32 = 3;
const STATE_MAGIC: &[u8; 8] = b"FSASTATE";

/// FNV-1a, for fingerprints.
fn fnv(h: u64, b: &[u8]) -> u64 {
    b.iter().fold(h, |h, &x| (h ^ x as u64).wrapping_mul(0x100_0000_01B3))
}

/// Longest CPU time slice between event checks (cycles).
const MAX_SLICE: u64 = 20_000;

/// `lwz/lbz/lhz rD, d(rA)` ; a test of rD that only sets a CR field ; `bc` back to the load.
/// Such a loop has no side effects: it can only exit after an interrupt or device changes memory.
fn is_idle_loop(c: &mut Cpu, a: u32) -> bool {
    let (i0, i1, i2) = (c.read32(a), c.read32(a + 4), c.read32(a + 8));
    let op = |i: u32| i >> 26;
    if !matches!(op(i0), 32 | 34 | 40 | 42) {
        return false;
    }
    let rd = (i0 >> 21) & 31;
    let base = (i0 >> 16) & 31;
    if rd == base {
        return false;
    }
    let test_ok = match op(i1) {
        10 | 11 => (i1 >> 16) & 31 == rd,                                       // cmplwi / cmpwi
        28 => (i1 >> 21) & 31 == rd && (i1 >> 16) & 31 != base,                // andi.
        21 => i1 & 1 == 1 && (i1 >> 21) & 31 == rd && (i1 >> 16) & 31 != base, // rlwinm.
        _ => false,
    };
    if !test_ok || op(i2) != 16 {
        return false;
    }
    let bo = (i2 >> 21) & 31;
    let bd = ((i2 & 0xFFFC) as i16) as i32;
    bo & 4 != 0 && i2 & 3 == 0 && (a + 8).wrapping_add(bd as u32) == a
}

impl System {
    pub fn boot(disc_path: &Path) -> std::io::Result<System> {
        let mut d = disc::Disc::open(disc_path)?;
        let dol = d.load_dol()?;
        let mut c = Cpu::new();

        // Disc header (game id etc.) at 0x80000000.
        let hdr = d.read_vec(0, 0x20)?;
        c.ram[..0x20].copy_from_slice(&hdr);
        for s in &dol.sections {
            let a = (s.addr & cpu::RAM_MASK) as usize;
            c.ram[a..a + s.data.len()].copy_from_slice(&s.data);
        }
        let bss = (dol.bss_addr & cpu::RAM_MASK) as usize;
        // BSS overlaps some data sections in the DOL layout; only zero what is not initialised.
        for a in bss..bss + dol.bss_size as usize {
            let addr = 0x8000_0000 | a as u32;
            if !dol.sections.iter().any(|s| addr >= s.addr && addr < s.addr + s.data.len() as u32) {
                c.ram[a] = 0;
            }
        }

        // What the IPL and apploader leave behind.
        let w32 = |c: &mut Cpu, a: u32, v: u32| c.write32(a, v);
        w32(&mut c, 0x8000_0020, 0x0D15_EA5E); // boot magic (normal boot)
        w32(&mut c, 0x8000_0024, 1); // version
        w32(&mut c, 0x8000_0028, cpu::RAM_SIZE as u32); // physical memory size
        w32(&mut c, 0x8000_002C, 3); // console type: retail
        w32(&mut c, 0x8000_00CC, 0); // VI mode from IPL: NTSC
        w32(&mut c, 0x8000_00D0, 0x0100_0000); // ARAM size
        w32(&mut c, 0x8000_00F8, 0x09A7_EC80); // bus clock
        w32(&mut c, 0x8000_00FC, 0x1CF7_C580); // CPU clock
        // Default exception handlers until the OS installs its own: rfi.
        for v in [0x300u32, 0x800, 0xC00] {
            w32(&mut c, 0x8000_0000 | v, 0x4C00_0064);
        }
        // FST and BI2 at the top of memory (as the apploader does); arena ends below them.
        let fst = d.read_vec(d.fst_offset as u64, d.fst_size as usize)?;
        let fst_addr = (0x8180_0000 - fst.len() as u32) & !0x1F;
        let fa = (fst_addr & cpu::RAM_MASK) as usize;
        c.ram[fa..fa + fst.len()].copy_from_slice(&fst);
        let bi2 = d.read_vec(0x440, 0x2000)?;
        let bi2_addr = (fst_addr - 0x2000) & !0x1F;
        let ba = (bi2_addr & cpu::RAM_MASK) as usize;
        c.ram[ba..ba + 0x2000].copy_from_slice(&bi2);
        w32(&mut c, 0x8000_0034, bi2_addr); // arena hi
        w32(&mut c, 0x8000_0038, fst_addr);
        w32(&mut c, 0x8000_003C, fst.len() as u32);
        w32(&mut c, 0x8000_00F4, bi2_addr);
        // Time base preset: seconds since 2000 * timebase rate.
        let secs = hw::exi::unix_now().saturating_sub(946_684_800);
        let tb = secs * (cpu::CPU_HZ / cpu::CYCLES_PER_TB);
        c.write64(0x8000_30D8, tb);
        c.write_spr(cpu::SPR_TBL_W, tb as u32);
        c.write_spr(cpu::SPR_TBU_W, (tb >> 32) as u32);

        c.msr = 0x0000_2030;
        c.spr[1008] = 0x0011_C464; // HID0
        c.spr[cpu::SPR_HID2 as usize] = 0xE000_0000; // PSE | WPE | LSQE
        c.pc = dol.entry;

        let mut hw = Hw::new(d);
        let mut dsp = dsp::Dsp::new();
        if let Some(c) = dsp_code::COMPILED.as_ref() {
            dsp.set_compiled(c);
        }
        hw.ai.core = Box::new(dsp);
        hw.reset_state(&mut c);
        c.bus = Some(Box::new(hw));

        // Dispatch table over the text range.
        let entries = game_code::ENTRIES;
        let lo = entries.first().map(|e| e.0).unwrap_or(0x8000_0000);
        let hi = entries.last().map(|e| e.0).unwrap_or(0x8000_0000);
        let mut table = vec![None; ((hi - lo) / 4 + 1) as usize];
        for &(a, f) in entries {
            table[((a - lo) / 4) as usize] = Some(f);
        }
        let mut idle = vec![false; table.len()];
        let mut n_idle = 0;
        for (k, f) in idle.iter_mut().enumerate() {
            let a = lo + 4 * k as u32;
            if is_idle_loop(&mut c, a) {
                *f = true;
                n_idle += 1;
            }
        }
        if std::env::var_os("FSA_LOG_IDLE").is_some() {
            eprintln!("[rt] {n_idle} idle loops");
        }
        // The boot time base (0x800030D8) differs per run: leave it out, so states and online
        // peers match between runs of the same build.
        let mut fp = fnv(0xCBF2_9CE4_8422_2325, &c.ram[..0x30D8]);
        fp = fnv(fp, &c.ram[0x30E0..cpu::RAM_SIZE]);
        // States made before that (v3) hashed the time base of the fixed test clock too.
        let fixed_tb = (1_700_000_000u64 - 946_684_800) * (cpu::CPU_HZ / cpu::CYCLES_PER_TB);
        let mut legacy = fnv(0xCBF2_9CE4_8422_2325, &c.ram[..0x30D8]);
        legacy = fnv(legacy, &fixed_tb.to_be_bytes());
        legacy = fnv(legacy, &c.ram[0x30E0..cpu::RAM_SIZE]);
        for &(a, _) in entries {
            fp = fnv(fp, &a.to_le_bytes());
        }
        for &(a, _) in entries {
            legacy = fnv(legacy, &a.to_le_bytes());
        }
        Ok(System {
            legacy_fingerprint: legacy,
            fingerprint: fp,
            cpu: c,
            table,
            table_base: lo,
            idle,
            interp_hits: Default::default(),
            interp_only: std::env::var_os("FSA_INTERP").is_some(),
            interp_mimic: std::env::var("FSA_INTERP").map(|v| v == "2").unwrap_or(false),
        })
    }

    /// Differential-test oracle (FSA_INTERP=2): interpret the recompiled chunk `f` starting at
    /// `pc` with exactly the recompiled code's timing model — each block (up to a branch, an
    /// end instruction or the next entry) is charged in full on entry, and execution stays in
    /// the chunk only through plain local jumps while the slice lasts. With identical timing,
    /// a run must reproduce the recompiled run bit for bit; any difference is a codegen bug.
    fn interp_chunk(&mut self, f: BlockFn) {
        use cpu::table::{decode, Kind};
        let same = |s: &Self, a: u32| s.lookup(a).map(|g| g as usize == f as usize).unwrap_or(false);
        loop {
            let b = self.cpu.pc;
            let mut a = b;
            let mut n = 0i64;
            let mut term = None;
            loop {
                let i = self.cpu.read32(a);
                let op = decode(i);
                n += 1;
                if op.is_branch() || op.end {
                    term = Some((a, i, op.kind));
                    break;
                }
                a += 4;
                if self.lookup(a).is_some() {
                    break;
                }
            }
            self.cpu.downcount -= n;
            for _ in 0..n {
                self.cpu.downcount += 1;
                let at = self.cpu.pc;
                let ended = cpu::interp::step(&mut self.cpu);
                if ended && term.map(|t| t.0) != Some(at) {
                    return; // exception inside the block
                }
            }
            let local_ok = match term {
                None => true,
                Some((a, i, k)) => {
                    let lk = i & 1 != 0;
                    match k {
                        Kind::B => !lk,
                        Kind::Bc => !lk || self.cpu.pc == a + 4,
                        Kind::Bclr | Kind::Bcctr => self.cpu.pc == a + 4,
                        _ => false,
                    }
                }
            };
            if !(local_ok && same(self, self.cpu.pc) && self.cpu.downcount > 0) {
                return;
            }
        }
    }

    pub fn hw(&mut self) -> &mut Hw {
        self.cpu.flush_gather();
        self.cpu.bus.as_mut().unwrap().as_any().downcast_mut::<Hw>().unwrap()
    }

    #[inline]
    fn lookup(&self, pc: u32) -> Option<BlockFn> {
        let i = pc.wrapping_sub(self.table_base) / 4;
        if pc & 3 == 0 {
            self.table.get(i as usize).copied().flatten()
        } else {
            None
        }
    }

    /// Process due events and interrupts, then start a new time slice.
    fn service(&mut self) {
        let c = &mut self.cpu;
        c.flush_gather();
        c.end_slice();
        let now = c.now();
        while let Some((_t, id, p)) = c.sched.pop_due(now) {
            if id == EV_DEC {
                c.dec_event(p);
            } else if let Some(mut bus) = c.bus.take() {
                bus.event(c, id, p);
                c.bus = Some(bus);
            }
        }
        c.check_interrupts();
        let next = c.sched.next_time().unwrap_or(now + MAX_SLICE);
        let slice = next.saturating_sub(now).clamp(1, MAX_SLICE);
        c.begin_slice(slice as i64);
    }

    /// Run until the next video field starts. Returns (xfb address, width, height).
    pub fn run_field(&mut self) -> (u32, u32, u32) {
        loop {
            if self.cpu.downcount <= 0 {
                self.service();
                if let Some(f) = self.hw().io.field_ready.take() {
                    return f;
                }
            }
            let pc = self.cpu.pc;
            let i = pc.wrapping_sub(self.table_base) as usize / 4;
            if self.idle.get(i).copied().unwrap_or(false) {
                // One iteration; if it loops back the game is waiting for an interrupt or
                // device: skip straight to the next scheduled event.
                cpu::interp::run_block(&mut self.cpu);
                if self.cpu.pc == pc {
                    self.cpu.downcount = 0;
                }
                continue;
            }
            if self.interp_mimic {
                if let Some(f) = self.lookup(pc) {
                    self.interp_chunk(f);
                    continue;
                }
            }
            match if self.interp_only { None } else { self.lookup(pc) } {
                Some(f) => f(&mut self.cpu),
                None => {
                    if !self.interp_only {
                        *self.interp_hits.entry(pc).or_insert(0) += 1;
                    }
                    cpu::interp::run_block(&mut self.cpu);
                }
            }
        }
    }

    /// Serialize the whole machine. Only valid between fields (after `run_field` returns).
    pub fn save_state(&mut self) -> Vec<u8> {
        self.save_state_into(Vec::with_capacity(64 << 20))
    }

    /// `save_state` into a reused buffer (rewind takes one every second).
    pub fn save_state_into(&mut self, buf: Vec<u8>) -> Vec<u8> {
        self.cpu.flush_gather();
        let mut s = snap::Snap::saver_into(buf);
        s.version = STATE_VERSION;
        let mut hdr = *STATE_MAGIC;
        s.bytes(&mut hdr);
        s.field(&mut STATE_VERSION.clone());
        s.field(&mut self.fingerprint.clone());
        self.snap_machine(&mut s);
        s.into_bytes()
    }

    /// Restore a state made by `save_state`. On any error the machine is left as it was.
    pub fn load_state(&mut self, data: Vec<u8>) -> Result<(), String> {
        if data.len() < 20 || &data[..8] != STATE_MAGIC {
            return Err("not a save state".into());
        }
        let ver = u32::from_le_bytes(data[8..12].try_into().unwrap());
        if !(STATE_VERSION_MIN..=STATE_VERSION).contains(&ver) {
            return Err(format!("save state version {ver}, this build reads version {STATE_VERSION}"));
        }
        let fp = u64::from_le_bytes(data[12..20].try_into().unwrap());
        if fp != self.fingerprint && !(ver == 3 && fp == self.legacy_fingerprint) {
            return Err("save state is from a different game build".into());
        }
        let backup = self.save_state();
        let mut s = snap::Snap::loader(data);
        s.version = ver;
        s.bytes(&mut [0u8; 20]);
        self.snap_machine(&mut s);
        if let Err(e) = s.finish() {
            let mut b = snap::Snap::loader(backup);
            b.version = STATE_VERSION;
            b.bytes(&mut [0u8; 20]);
            self.snap_machine(&mut b);
            return Err(format!("save state could not be loaded: {e}"));
        }
        Ok(())
    }

    fn snap_machine(&mut self, s: &mut snap::Snap) {
        self.cpu.snap(s);
        self.hw().snap(s);
    }

    /// `save_state`, compressed (for files and the network).
    pub fn save_state_compressed(&mut self) -> Vec<u8> {
        zstd::bulk::compress(&self.save_state(), 3).expect("zstd")
    }

    pub fn load_state_compressed(&mut self, data: &[u8]) -> Result<(), String> {
        let raw = zstd::stream::decode_all(data).map_err(|e| format!("corrupt save state: {e}"))?;
        self.load_state(raw)
    }
}
