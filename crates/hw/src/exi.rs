//! External Interface: RTC/SRAM (channel 0 device 1) and memory card slot A (channel 0 device 0).

use cpu::Cpu;

pub mod card;

pub struct Channel {
    csr: u32,
    mar: u32,
    len: u32,
    cr: u32,
    data: u32,
}

pub struct Exi {
    ch: [Channel; 3],
    ipl: IplDevice,
    pub card_a: Option<card::MemCard>,
    log_rom: u32,
}

/// RTC, SRAM and the (absent) IPL ROM behind EXI channel 0, chip select 1.
pub struct IplDevice {
    cmd: Option<u32>,
    cmd_bytes: u32,
    cmd_acc: u32,
    pos: u32,
    pub sram: [u8; 64],
    rtc_base: u32,
}

static TIME_OVERRIDE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Boot with this clock (seconds since 1970) instead of the wall clock: netplay peers all use
/// the host's, so the game's clock and anything derived from it agree. 0 restores the wall clock.
pub fn set_time_override(unix_secs: u64) {
    TIME_OVERRIDE.store(unix_secs, std::sync::atomic::Ordering::Relaxed);
}

/// Wall-clock seconds since 1970, or a fixed time when FSA_FIXED_TIME is set (deterministic test runs).
pub fn unix_now() -> u64 {
    let o = TIME_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed);
    if o != 0 {
        return o;
    }
    if std::env::var_os("FSA_FIXED_TIME").is_some() {
        return 1_700_000_000;
    }
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

const GC_EPOCH_UNIX: u64 = 946_684_800; // 2000-01-01

impl IplDevice {
    fn new() -> IplDevice {
        let mut sram = [0u8; 64];
        sram[0x13] = 0x2C; // flags: stereo sound, settings valid
        // Memory card flash IDs (slot A, slot B) and their checksums (inverted byte sums):
        // a card is only accepted when its header serial matches this console's ID.
        for slot in 0..2 {
            sram[0x14 + 12 * slot..0x14 + 12 * slot + 12].copy_from_slice(&card::FLASH_ID);
            let s = card::FLASH_ID.iter().fold(0u8, |a, &b| a.wrapping_add(b));
            sram[0x3A + slot] = !s;
        }
        let mut d = IplDevice { cmd: None, cmd_bytes: 0, cmd_acc: 0, pos: 0, sram, rtc_base: 0 };
        d.fix_checksum();
        let now = unix_now();
        d.rtc_base = now.saturating_sub(GC_EPOCH_UNIX) as u32;
        d
    }
    fn fix_checksum(&mut self) {
        let mut sum: u16 = 0;
        let mut inv: u16 = 0;
        for k in 0..4 {
            let w = u16::from_be_bytes([self.sram[0x0C + 2 * k], self.sram[0x0D + 2 * k]]);
            sum = sum.wrapping_add(w);
            inv = inv.wrapping_add(!w);
        }
        self.sram[0..2].copy_from_slice(&sum.to_be_bytes());
        self.sram[2..4].copy_from_slice(&inv.to_be_bytes());
    }
    fn select(&mut self) {
        self.cmd = None;
        self.cmd_bytes = 0;
        self.cmd_acc = 0;
        self.pos = 0;
    }
    /// Exchange one byte (write `b`, return the byte read).
    fn xfer(&mut self, b: u8, log_rom: &mut u32) -> u8 {
        if self.cmd.is_none() {
            self.cmd_acc = (self.cmd_acc << 8) | b as u32;
            self.cmd_bytes += 1;
            if self.cmd_bytes == 4 {
                self.cmd = Some(self.cmd_acc);
            }
            return 0;
        }
        let cmd = self.cmd.unwrap();
        let write = cmd & 0x8000_0000 != 0;
        let addr = ((cmd & 0x7FFF_FFFF) >> 6) + self.pos;
        self.pos += 1;
        if addr >= 0x80_0000 {
            let off = addr - 0x80_0000;
            match off {
                0..=3 => {
                    if write {
                        let sh = 8 * (3 - off);
                        let cur = self.rtc_base;
                        self.rtc_base = (cur & !(0xFF << sh)) | ((b as u32) << sh);
                        0
                    } else {
                        (self.rtc_base >> (8 * (3 - off))) as u8
                    }
                }
                // SRAM: command 0x20000100 -> address 0x800004 (64 bytes after the RTC).
                0x4..=0x43 => {
                    let i = (off - 0x4) as usize;
                    if write {
                        self.sram[i] = b;
                        0
                    } else {
                        self.sram[i]
                    }
                }
                0x400..=0x4FF => {
                    // UART (OSReport on dev hardware): print.
                    if write && b != 0 {
                        eprint!("{}", b as char);
                    }
                    0
                }
                _ => 0,
            }
        } else {
            // IPL ROM (fonts). Not available: the game is expected not to need it.
            if *log_rom < 4 {
                *log_rom += 1;
                eprintln!("[exi] IPL ROM read at {:06X} (not available)", addr);
            }
            0
        }
    }
}

impl Exi {
    pub fn new() -> Exi {
        let mk = || Channel { csr: 0, mar: 0, len: 0, cr: 0, data: 0 };
        Exi { ch: [mk(), mk(), mk()], ipl: IplDevice::new(), card_a: None, log_rom: 0 }
    }

    pub fn irq(&self) -> bool {
        self.ch.iter().any(|c| {
            (c.csr & 2 != 0 && c.csr & 1 != 0) || (c.csr & 8 != 0 && c.csr & 4 != 0) || (c.csr & 0x800 != 0 && c.csr & 0x400 != 0)
        })
    }

    fn selected(&self, ch: usize) -> u32 {
        (self.ch[ch].csr >> 7) & 7
    }

    pub fn read(&mut self, off: u32) -> u32 {
        let o = off & 0x3FF;
        let ch = (o / 0x14) as usize;
        if ch > 2 {
            return 0;
        }
        let c = &self.ch[ch];
        match o % 0x14 {
            0x00 => {
                let mut v = c.csr;
                // EXT: device present in the slot (memory card on channels 0 and 1).
                let present = ch == 0 && self.card_a.is_some();
                if present {
                    v |= 0x1000;
                } else {
                    v &= !0x1000;
                }
                v
            }
            0x04 => c.mar,
            0x08 => c.len,
            0x0C => c.cr,
            0x10 => c.data,
            _ => 0,
        }
    }

    pub fn write(&mut self, cpu: &mut Cpu, off: u32, v: u32) {
        let o = off & 0x3FF;
        let ch = (o / 0x14) as usize;
        if ch > 2 {
            return;
        }
        match o % 0x14 {
            0x00 => {
                let old_sel = self.selected(ch);
                let c = &mut self.ch[ch];
                // Interrupt status bits are cleared by writing 1.
                let clear = v & (2 | 8 | 0x800);
                c.csr = (c.csr & (2 | 8 | 0x800) & !clear) | (v & !(2 | 8 | 0x800));
                let new_sel = self.selected(ch);
                if new_sel != old_sel && new_sel != 0 {
                    // Chip select asserted: device starts a new command.
                    if ch == 0 && new_sel & 2 != 0 {
                        self.ipl.select();
                    }
                    if ch == 0 && new_sel & 1 != 0 {
                        if let Some(card) = &mut self.card_a {
                            card.select();
                        }
                    }
                }
                if new_sel == 0 && old_sel & 1 != 0 && ch == 0 {
                    if let Some(card) = &mut self.card_a {
                        card.deselect();
                    }
                }
            }
            0x04 => self.ch[ch].mar = v & 0x03FF_FFE0,
            0x08 => self.ch[ch].len = v & 0x03FF_FFE0,
            0x0C => {
                self.ch[ch].cr = v & 0x3F;
                if v & 1 != 0 {
                    self.transfer(cpu, ch);
                }
            }
            0x10 => self.ch[ch].data = v,
            _ => {}
        }
        if let Some(card) = &mut self.card_a {
            if card.irq {
                card.irq = false;
                self.ch[0].csr |= 2; // EXIINT
            }
        }
    }

    fn xfer_byte(&mut self, ch: usize, b: u8) -> u8 {
        let sel = self.selected(ch);
        if ch == 0 && sel & 2 != 0 {
            return self.ipl.xfer(b, &mut self.log_rom);
        }
        if ch == 0 && sel & 1 != 0 {
            if let Some(card) = &mut self.card_a {
                return card.xfer(b);
            }
        }
        0xFF
    }

    fn transfer(&mut self, cpu: &mut Cpu, ch: usize) {
        let cr = self.ch[ch].cr;
        let dma = cr & 2 != 0;
        let rw = (cr >> 2) & 3; // 0 read, 1 write, 2 read/write
        if dma {
            let mar = self.ch[ch].mar;
            let len = self.ch[ch].len as usize;
            for k in 0..len {
                let a = mar + k as u32;
                let out = if rw != 0 { cpu.ram_slice(a, 1)[0] } else { 0 };
                let inb = self.xfer_byte(ch, out);
                if rw != 1 {
                    cpu.ram_slice_mut(a, 1)[0] = inb;
                }
            }
        } else {
            let n = ((cr >> 4) & 3) + 1;
            let out = self.ch[ch].data;
            let mut inv = 0u32;
            for k in 0..n {
                let b = (out >> (24 - 8 * k)) as u8;
                let r = self.xfer_byte(ch, if rw != 0 { b } else { 0 });
                inv |= (r as u32) << (24 - 8 * k);
            }
            if rw != 1 {
                self.ch[ch].data = inv;
            }
        }
        self.ch[ch].cr &= !1;
        self.ch[ch].csr |= 8; // TCINT
        let _ = cpu;
    }

    pub fn complete(&mut self, _c: &mut Cpu, _param: u64) {}

    /// Flush the memory card image to disk, if dirty.
    pub fn flush(&mut self) {
        if let Some(card) = &mut self.card_a {
            card.flush();
        }
    }
}

impl Default for Exi {
    fn default() -> Self {
        Self::new()
    }
}

impl Exi {
    /// The memory card's contents are included: the game caches card state, so they must match.
    pub fn snap(&mut self, s: &mut snap::Snap) {
        s.section("exi");
        for c in &mut self.ch {
            snap::fields!(s, c; csr, mar, len, cr, data);
        }
        let d = &mut self.ipl;
        snap::fields!(s, d; cmd, cmd_bytes, cmd_acc, pos, sram, rtc_base);
        let mut has = self.card_a.is_some();
        s.field(&mut has);
        if has != self.card_a.is_some() {
            s.fail("the state has a memory card in slot A and this setup does not, or the reverse".into());
        }
        if let Some(c) = &mut self.card_a {
            c.snap(s);
        }
    }
}
