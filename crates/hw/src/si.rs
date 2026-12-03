//! Serial Interface: controller ports (polling and direct command transfers).

use crate::{PadState, EV_SI_DONE};
use cpu::Cpu;

pub struct Si {
    outbuf: [u32; 4],
    inbuf: [(u32, u32); 4],
    poll: u32,
    comcsr: u32,
    sr: u32,
    exilk: u32,
    buf: [u8; 128],
    busy: bool,
    pending_reply: Option<(usize, Vec<u8>, bool)>,
    /// Game Boy Advances on the ports that have one.
    pub gba: [Option<crate::gba::GbaLink>; 4],
    /// Ports (bit per port) with a Game Boy Advance plugged in instead of a controller. Part of
    /// the machine state: netplay changes it at a set field on every peer.
    pub gba_mask: u8,
}

const CSR_TCINT: u32 = 1 << 31;
const CSR_TCINTMSK: u32 = 1 << 30;
const CSR_COMERR: u32 = 1 << 29;
const CSR_RDSTINT: u32 = 1 << 28;
const CSR_RDSTINTMSK: u32 = 1 << 27;

fn rdst_bit(ch: usize) -> u32 {
    1 << (29 - 8 * ch)
}
fn norep_bit(ch: usize) -> u32 {
    1 << (27 - 8 * ch)
}

fn log_si() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("FSA_LOG_SI").is_some())
}

fn log_rumble() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("FSA_LOG_RUMBLE").is_some())
}

/// The ports that answer as a Game Boy Advance at power-on: FSA_FAKE_GBA="0,1" (0-based ports).
fn env_gba_mask() -> u8 {
    std::env::var("FSA_FAKE_GBA").map(|v| v.split(',').filter_map(|x| x.trim().parse::<u8>().ok()).filter(|&p| p < 4).fold(0, |m, p| m | 1 << p)).unwrap_or(0)
}

pub fn pad_words(p: &PadState) -> (u32, u32) {
    let b = p.buttons;
    let hi = (((b >> 8) & 0x1F) as u32) << 24 | ((0x80 | (b & 0x7F)) as u32) << 16 | (p.stick_x as u32) << 8 | p.stick_y as u32;
    let lo = (p.c_x as u32) << 24 | (p.c_y as u32) << 16 | (p.trig_l as u32) << 8 | p.trig_r as u32;
    (hi, lo)
}

impl Si {
    pub fn new() -> Si {
        Si { outbuf: [0; 4], inbuf: [(0, 0); 4], poll: 0, comcsr: 0, sr: 0, exilk: 0, buf: [0; 128], busy: false, pending_reply: None, gba: Default::default(), gba_mask: env_gba_mask() }
    }

    pub fn irq(&self) -> bool {
        (self.comcsr & CSR_TCINT != 0 && self.comcsr & CSR_TCINTMSK != 0)
            || (self.rdstint() && self.comcsr & CSR_RDSTINTMSK != 0)
    }
    fn rdstint(&self) -> bool {
        (0..4).any(|ch| self.sr & rdst_bit(ch) != 0)
    }

    /// Rumble motor state requested by the game for each port.
    pub fn rumble(&self) -> [bool; 4] {
        let mut r = [false; 4];
        for (ch, out) in self.outbuf.iter().enumerate() {
            r[ch] = out & 3 == 1;
        }
        r
    }

    /// Called at the start of each video field: polling latches fresh input.
    pub fn vi_field(&mut self, pads: &[PadState; 4], gc_now: u64) {
        let now = crate::gba::gba_time(gc_now);
        for g in self.gba.iter_mut().flatten() {
            g.tick(now);
        }
        for ch in 0..4 {
            let en = self.poll & (0x80 >> ch) != 0;
            if !en {
                continue;
            }
            if pads[ch].connected && self.gba_mask & (1 << ch) == 0 {
                self.inbuf[ch] = pad_words(&pads[ch]);
                self.sr &= !norep_bit(ch);
            } else {
                self.inbuf[ch] = (0x8000_0000, 0);
                self.sr |= norep_bit(ch);
            }
            self.sr |= rdst_bit(ch);
        }
    }

    pub fn read(&mut self, off: u32, _pads: &[PadState; 4]) -> u32 {
        let o = off & 0x3FF;
        match o {
            0x00..=0x2F => {
                let ch = (o / 0x0C) as usize;
                match o % 0x0C {
                    0 => self.outbuf[ch],
                    4 => {
                        self.sr &= !rdst_bit(ch);
                        self.inbuf[ch].0
                    }
                    _ => {
                        self.sr &= !rdst_bit(ch);
                        self.inbuf[ch].1
                    }
                }
            }
            0x30 => self.poll,
            0x34 => (self.comcsr & !CSR_RDSTINT) | if self.rdstint() { CSR_RDSTINT } else { 0 } | (self.busy as u32),
            0x38 => self.sr,
            0x3C => self.exilk,
            0x80..=0xFF => {
                let i = (o - 0x80) as usize;
                u32::from_be_bytes([self.buf[i], self.buf[i + 1], self.buf[i + 2], self.buf[i + 3]])
            }
            _ => 0,
        }
    }

    pub fn write(&mut self, c: &mut Cpu, off: u32, v: u32, pads: &[PadState; 4]) {
        let o = off & 0x3FF;
        if log_si() && o < 0x80 {
            eprintln!("[si] write {o:02X} = {v:08X} (buf0 {:02X})", self.buf[0]);
        }
        match o {
            0x00..=0x2F => {
                let ch = (o / 0x0C) as usize;
                if o % 0x0C == 0 {
                    if (self.outbuf[ch] ^ v) & 3 != 0 && log_rumble() {
                        eprintln!("[si] pad {ch} motor {} (out {v:08X})", ["stop", "rumble", "hard stop", "?"][(v & 3) as usize]);
                    }
                    self.outbuf[ch] = v;
                }
            }
            0x30 => self.poll = v,
            0x34 => {
                if v & CSR_TCINT != 0 {
                    self.comcsr &= !CSR_TCINT;
                }
                let keep = self.comcsr & (CSR_TCINT | CSR_COMERR);
                self.comcsr = (v & !(CSR_TCINT | CSR_RDSTINT | CSR_COMERR | 1)) | keep;
                if v & 1 != 0 {
                    self.transfer(c, pads);
                }
            }
            0x38 => {
                // Writing 1 clears the error bits; bit 31 copies OUTBUFs (immediate here).
                self.sr &= !(v & 0x0F0F_0F0F);
            }
            0x3C => self.exilk = v,
            0x80..=0xFF => {
                let i = (o - 0x80) as usize;
                self.buf[i..i + 4].copy_from_slice(&v.to_be_bytes());
            }
            _ => {}
        }
    }

    fn transfer(&mut self, c: &mut Cpu, pads: &[PadState; 4]) {
        let ch = ((self.comcsr >> 1) & 3) as usize;
        let out_len = match (self.comcsr >> 16) & 0x7F { 0 => 128, n => n as usize };
        let cmd = self.buf[0];
        let p = &pads[ch];
        let reply: Option<Vec<u8>> = if self.gba_mask & (1 << ch) != 0 {
            if (cmd == 0xFF || cmd == 0x14) && std::env::var_os("FSA_GBA_STACK").is_some() {
                eprintln!("[gba{ch}] cmd {cmd:02X} from {}", guest_stack(c));
            }
            let link = self.gba[ch].get_or_insert_with(|| crate::gba::GbaLink::new(ch));
            link.client.keys = crate::gba::keys_from_pad(p);
            Some(link.command_at(&self.buf[..out_len.min(128)], crate::gba::gba_time(c.now())))
        } else if !p.connected {
            None
        } else {
            match cmd {
                0x00 | 0xFF => Some(vec![0x09, 0x00, 0x00]),
                0x40 => {
                    let (h, l) = pad_words(p);
                    let mut r = h.to_be_bytes().to_vec();
                    r.extend_from_slice(&l.to_be_bytes());
                    Some(r)
                }
                0x41 | 0x42 => Some(vec![0x00, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00, 0x00, 0x00, 0x00]),
                _ => {
                    eprintln!("[si] unknown command {:02X} on port {}", cmd, ch);
                    None
                }
            }
        };
        self.busy = true;
        let ok = reply.is_some();
        self.pending_reply = Some((ch, reply.unwrap_or_default(), ok));
        // ~ 4 us per byte at 250 kbit/s, plus turnaround.
        c.schedule(cpu::CPU_HZ / 10_000, EV_SI_DONE, ch as u64);
    }

    pub fn complete(&mut self, _param: u64) {
        let Some((ch, reply, ok)) = self.pending_reply.take() else { return };
        self.busy = false;
        if ok {
            let n = reply.len().min(128);
            self.buf[..n].copy_from_slice(&reply[..n]);
            self.sr &= !norep_bit(ch);
            // COMERR reflects the last transfer only.
            self.comcsr &= !CSR_COMERR;
        } else {
            self.comcsr |= CSR_COMERR;
            self.sr |= norep_bit(ch);
        }
        self.comcsr |= CSR_TCINT;
    }
}

impl Default for Si {
    fn default() -> Self {
        Self::new()
    }
}

impl Si {
    pub fn snap(&mut self, s: &mut snap::Snap) {
        s.section("si");
        snap::fields!(s, self; outbuf, inbuf, poll, comcsr, sr, exilk, buf, busy, pending_reply);
        if s.version >= 4 {
            s.field(&mut self.gba_mask);
        }
        for ch in 0..4 {
            let mut has = self.gba[ch].is_some();
            s.field(&mut has);
            if s.is_loading() {
                self.gba[ch] = has.then(|| crate::gba::GbaLink::new(ch));
            }
            if let Some(g) = &mut self.gba[ch] {
                g.snap(s);
            }
        }
    }
}

/// The guest call chain (pc, lr, then saved LRs up the PowerPC back chain), for debug logs.
fn guest_stack(c: &Cpu) -> String {
    let rd = |a: u32| {
        let o = (a & cpu::RAM_MASK) as usize;
        c.ram.get(o..o + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]])).unwrap_or(0)
    };
    let mut s = format!("pc {:08X} lr {:08X}", c.pc, c.lr);
    let mut sp = c.gpr[1];
    for _ in 0..10 {
        let next = rd(sp);
        if next == 0 || next & 0xF000_0000 != 0x8000_0000 {
            break;
        }
        s += &format!(" <- {:08X}", rd(next + 4));
        sp = next;
    }
    s
}
