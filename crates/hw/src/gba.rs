//! A Game Boy Advance on a controller port, as the game sees it over the JOY BUS link cable.
//!
//! Phase 1 answers the SDK's JoyBoot upload like the GBA BIOS does: key exchange, header, the
//! encrypted program and its CRC. The protocol is as documented by the community (Icedude907's
//! gba-joyboot-client and Seth Larson's port, MIT). Afterwards the uploaded client program would
//! run on the GBA; `client` takes its place.
//!
//! Phase 2 is the uploaded client's own link layer: after a reset it offers its game code, takes
//! the game's key, reports an info block, then receives fixed-length packets (12/16/24/26 words)
//! and answers each with one reply word carrying the player's GBA buttons.

use std::fmt::Write as _;

pub const JOYSTAT_RECV: u8 = 0x02;
pub const JOYSTAT_SEND: u8 = 0x08;
const JOYSTAT_AUTO: u8 = JOYSTAT_RECV | JOYSTAT_SEND;

const KEY_CLIENT_TRF: u32 = 0x6F64_6573; // "sedo"
const KEY_TYPE_JOYBUS: u32 = 0x2079_6220;
const KEY_MAGIC: &[u8; 8] = b"Kawasedo";
const CRC_INIT: u32 = 0x15A0;
const CRC_POLY: u32 = 0xA1C1;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Boot {
    /// Powered on with no cartridge: the BIOS waits for a JOY BUS reset.
    #[default]
    Announce,
    KeyExchange,
    Header,
    Program,
    /// Upload done: the GBA answers with a check value (a product of two program words).
    PostRecv,
    /// The program started and offers its game code; the host echoes it to finish.
    Handshake,
    /// The client program is running.
    Running,
}

fn next_key(x: u32) -> u32 {
    x.wrapping_mul(0x6177_614B).wrapping_add(1)
}

fn crc_step(mut crc: u32, mut src: u32) -> u32 {
    for _ in 0..32 {
        crc = if (crc ^ src) & 1 != 0 { (crc >> 1) ^ CRC_POLY } else { crc >> 1 };
        src >>= 1;
    }
    crc
}

pub struct GbaLink {
    pub port: usize,
    pub joystat: u8,
    pub send_buf: u32,
    pub recv_buf: u32,
    pub boot: Boot,
    client_key: u32,
    datalen: usize,
    readpos: usize,
    /// The uploaded image (header + program), as words.
    pub image: Vec<u32>,
    pub log: bool,
    /// Words sent by the game after boot (for protocol research).
    pub trace: Vec<String>,
    /// The running client program's link state (used when the client is not emulated).
    pub client: Client,
    /// The uploaded client program, running on the built-in GBA (the default after boot).
    pub emu: Option<Box<gba::Gba>>,
    /// Host time (GBA cycles) when the client started.
    emu_base: u64,
    /// Host time (GBA cycles) of the latest command or tick.
    now: u64,
}

/// GameCube CPU cycles to GBA cycles.
pub fn gba_time(gc_cycles: u64) -> u64 {
    (gc_cycles as u128 * gba::CLOCK as u128 / cpu::CPU_HZ as u128) as u64
}

/// After each link command the GBA runs this far ahead, so its interrupt handler has answered
/// before the game's next command (as on hardware, where the GBA reacts within microseconds).
const REACT: u64 = 4096;

/// Packet lengths in words (header included), by header bits 25..24.
const PKT_LEN: [usize; 4] = [26, 24, 16, 12];

/// The client's link layer state after boot (see `docs/multiplayer-patches.md`).
#[derive(Default, Clone)]
pub struct Client {
    /// Handshake done: packets flow.
    pub data: bool,
    /// Handshake step: 0 idle (needs reset), 1 code offered, 2 await key, 3 await 4, 4 sending
    /// info, 5 await X, 6 echo X.
    hs: u8,
    /// Data phase: 0 idle, 1 reply pending, 2 block exchange, 3 receiving a packet.
    ds: u8,
    idx: usize,
    info: [u32; 8],
    blk: [u32; 8],
    pkt: Vec<u32>,
    pkt_len: usize,
    /// GBA buttons, 1 = pressed: A B Select Start Right Left Up Down R L.
    pub keys: u16,
    /// Reply status: 1 normal, 2 bulk transfer done, 3 stream end acknowledged.
    status: u8,
    /// Complete packets received since boot.
    pub packets: u64,
    /// Last complete packet.
    pub last: Vec<u32>,
}

/// GBA buttons (1 = pressed: A B Select Start Right Left Up Down R L) from a GameCube pad:
/// A, B, Z/X/Y = Select, Start, D-pad or stick, L, R.
pub fn keys_from_pad(p: &crate::PadState) -> u16 {
    let b = p.buttons;
    let mut k = 0u16;
    let mut set = |on: bool, bit: u16| {
        if on {
            k |= 1 << bit;
        }
    };
    set(b & 0x0100 != 0, 0);
    set(b & 0x0200 != 0, 1);
    set(b & 0x0C10 != 0, 2);
    set(b & 0x1000 != 0, 3);
    set(b & 0x0002 != 0 || p.stick_x > 178, 4);
    set(b & 0x0001 != 0 || p.stick_x < 78, 5);
    set(b & 0x0008 != 0 || p.stick_y > 178, 6);
    set(b & 0x0004 != 0 || p.stick_y < 78, 7);
    set(b & 0x0020 != 0, 8);
    set(b & 0x0040 != 0, 9);
    k
}

fn shot_every() -> Option<u64> {
    std::env::var("FSA_GBA_SHOT").ok().and_then(|v| v.parse().ok()).filter(|&n| n > 0)
}

/// The reply word's CRC: CRC-8, polynomial 0xCD, MSB first, init 0.
pub fn crc8(data: &[u8]) -> u8 {
    let mut c = 0u8;
    for &b in data {
        c ^= b;
        for _ in 0..8 {
            c = if c & 0x80 != 0 { (c << 1) ^ 0xCD } else { c << 1 };
        }
    }
    c
}

impl GbaLink {
    pub fn new(port: usize) -> GbaLink {
        let mut g = GbaLink {
            port,
            joystat: 0,
            send_buf: 0,
            recv_buf: 0,
            boot: Boot::Announce,
            client_key: 0,
            datalen: 0,
            readpos: 0,
            image: Vec::new(),
            log: std::env::var_os("FSA_LOG_GBA").is_some(),
            trace: Vec::new(),
            client: Client::default(),
            emu: None,
            emu_base: 0,
            now: 0,
        };
        g.restart();
        g
    }

    /// Back to the BIOS waiting state. The key is fixed per port, so runs stay deterministic.
    fn restart(&mut self) {
        self.joystat = 0;
        self.send_buf = 0;
        self.write_send(0);
        // The SDK rejects keys without bit 15 set and challenges with a zero byte.
        let mut k = 0x1234_5678 ^ (self.port as u32) * 0x9E37_79B9;
        for _ in 0..(37 + self.port * 11) {
            k = next_key(k);
        }
        while k & 0x8000 == 0 || (k ^ KEY_CLIENT_TRF).to_le_bytes().contains(&0) {
            k = next_key(k);
        }
        self.client_key = k;
        self.datalen = 0;
        self.readpos = 0;
        self.boot = Boot::Announce;
    }

    fn write_send(&mut self, v: u32) {
        self.joystat |= JOYSTAT_SEND;
        self.send_buf = v;
    }
    fn write_joy_safe(&mut self, x: u8) {
        self.joystat = (x & !JOYSTAT_AUTO) | (self.joystat & JOYSTAT_AUTO);
    }
    fn take_recv(&mut self) -> u32 {
        self.joystat &= !JOYSTAT_RECV;
        self.recv_buf
    }

    /// One JOY BUS command: `out` is the command byte and its payload. Returns the reply.
    /// Advance the emulated client to host time `now` (GBA cycles).
    pub fn tick(&mut self, now: u64) {
        self.now = self.now.max(now);
        if let Some(e) = &mut self.emu {
            let before = e.frames;
            e.run_to(self.now - self.emu_base);
            if let Some(every) = shot_every() {
                if e.frames / every != before / every {
                    let _ = std::fs::create_dir_all("dumps");
                    let _ = std::fs::write(format!("dumps/gba{}_{:06}.ppm", self.port, e.frames), e.frame_ppm());
                }
            }
        }
    }

    /// One JOY BUS command at host time `now` (GBA cycles).
    pub fn command_at(&mut self, out: &[u8], now: u64) -> Vec<u8> {
        self.tick(now);
        if self.boot == Boot::Running {
            if let Some(e) = &mut self.emu {
                e.bus.keys = self.client.keys;
                let r = e.joy(out);
                let t = e.cycles + REACT;
                e.run_to(t);
                if self.log {
                    eprintln!("[gba{}] cmd {:02X} {:02X?} -> {:02X?}", self.port, out[0], &out[1..out.len().min(5)], r);
                }
                return r;
            }
        }
        self.command(out)
    }

    /// One JOY BUS command: `out` is the command byte and its payload. Returns the reply.
    pub fn command(&mut self, out: &[u8]) -> Vec<u8> {
        let cmd = out.first().copied().unwrap_or(0);
        if self.log && self.boot != Boot::Program && self.boot != Boot::Header {
            eprintln!("[gba{}] cmd {cmd:02X} {:02X?} in {:?} stat {:02X}", self.port, &out[1..out.len().min(5)], self.boot, self.joystat);
        }
        match cmd {
            0xFF => {
                let r = vec![0x00, 0x04, self.joystat];
                if self.boot == Boot::Running {
                    // A JOY reset while the program runs only interrupts it; the hardware replies.
                    self.client_reset();
                } else if self.boot == Boot::Announce {
                    let k = self.client_key ^ KEY_CLIENT_TRF;
                    self.write_send(k);
                    self.write_joy_safe(0x10);
                    self.boot = Boot::KeyExchange;
                } else {
                    if self.log {
                        eprintln!("[gba{}] reset in {:?}: boot restarts", self.port, self.boot);
                    }
                    self.restart();
                }
                r
            }
            0x00 => vec![0x00, 0x04, self.joystat],
            0x14 => {
                let mut r = self.send_buf.to_le_bytes().to_vec();
                r.push(self.joystat);
                self.joystat &= !JOYSTAT_SEND;
                match self.boot {
                    Boot::PostRecv => {
                        // The program starts and offers its game code (header word at 0xAC).
                        self.boot = Boot::Handshake;
                        let code = self.image.get(0xAC / 4).copied().unwrap_or(0);
                        self.write_send(code);
                    }
                    _ => {}
                }
                self.on_host_read();
                r
            }
            0x15 => {
                let w = u32::from_le_bytes([
                    out.get(1).copied().unwrap_or(0),
                    out.get(2).copied().unwrap_or(0),
                    out.get(3).copied().unwrap_or(0),
                    out.get(4).copied().unwrap_or(0),
                ]);
                self.joystat |= JOYSTAT_RECV;
                let r = vec![self.joystat];
                self.recv_buf = w;
                self.on_recv();
                r
            }
            _ => {
                if self.log {
                    eprintln!("[gba{}] unknown command {cmd:02X}", self.port);
                }
                vec![]
            }
        }
    }

    fn on_recv(&mut self) {
        match self.boot {
            Boot::KeyExchange => {
                let data = self.take_recv();
                let mi = ((data & 0x200) >> 7) as usize;
                let mask = u32::from_le_bytes(KEY_MAGIC[mi..mi + 4].try_into().unwrap());
                let session = data ^ mask;
                let mut size = (session >> 8) & 0x7F;
                if session & 0x1_0000 != 0 {
                    size += 0x80;
                }
                let size = (((size << 7) | (session & 0x7F)) + 0x3F) << 3;
                self.datalen = (size & 0x0003_FFF8) as usize + 0xC;
                self.image = vec![0; self.datalen / 4 + 4];
                self.readpos = 0;
                self.boot = Boot::Header;
                self.write_joy_safe(0x20);
                if self.log {
                    eprintln!("[gba{}] key exchange: {} bytes to receive", self.port, self.datalen);
                }
            }
            Boot::Header | Boot::Program => {
                let data = self.take_recv();
                self.joystat ^= 0x10;
                self.image[self.readpos / 4] = data;
                self.readpos += 4;
                if self.boot == Boot::Header && self.readpos >= 0xC0 {
                    self.boot = Boot::Program;
                } else if self.boot == Boot::Program && self.readpos >= self.datalen {
                    let ok = self.decrypt();
                    if self.log {
                        eprintln!("[gba{}] program received ({} bytes), CRC {}", self.port, self.datalen - 4, if ok { "ok" } else { "BAD" });
                    }
                    self.boot = Boot::PostRecv;
                    self.write_joy_safe(0);
                    // The check value the SDK accepts: product of the words at 0x1F8 and 0x1FC.
                    let w = |o: usize| self.image.get(o / 4).copied().unwrap_or(0);
                    self.write_send(w(0x1F8).wrapping_mul(w(0x1FC)));
                }
            }
            Boot::Handshake => {
                // The host echoes the game code: boot complete.
                self.take_recv();
                self.boot = Boot::Running;
                // The client's link init clears JOYSTAT and writes JOY_TRANS = 0, which raises the
                // send flag: the game sees status 0x08 until it resets the link.
                self.joystat = 0;
                self.write_send(0);
                if self.log {
                    eprintln!("[gba{}] client program started", self.port);
                }
                if std::env::var_os("FSA_GBA_LINK_ONLY").is_none() {
                    // The BIOS records how the program was downloaded: boot mode 1 = JOY BUS.
                    let mut img = self.program();
                    if img.len() > 0xC4 {
                        img[0xC4] = 1;
                    }
                    self.emu = Some(Box::new(gba::Gba::boot(&img)));
                    self.emu_base = self.now;
                }
            }
            Boot::Running => self.client_recv(),
            _ => {
                self.take_recv();
            }
        }
    }

    fn decrypt(&mut self) -> bool {
        let romlen = self.datalen - 4;
        let mut key = self.client_key;
        let mut crc = CRC_INIT;
        for index in (0xC0..self.datalen).step_by(4) {
            key = next_key(key);
            let ptrkey = (0x0200_0000u32.wrapping_add(index as u32)).wrapping_neg();
            let i = index / 4;
            self.image[i] ^= key ^ ptrkey ^ KEY_TYPE_JOYBUS;
            if index < romlen {
                crc = crc_step(crc, self.image[i]);
            }
        }
        (crc | ((romlen as u32) << 16)) == self.image[romlen / 4]
    }

    /// The uploaded program as bytes (little-endian words), without the CRC word.
    pub fn program(&self) -> Vec<u8> {
        let n = self.datalen.saturating_sub(4);
        self.image.iter().flat_map(|w| w.to_le_bytes()).take(n).collect()
    }

    // ---- after boot: the client program's side of the link (being reverse engineered) ----

    /// The game code the client offers after a reset (multiboot header word at 0xAC).
    fn game_code(&self) -> u32 {
        self.image.get(0xAC / 4).copied().unwrap_or(0)
    }

    fn client_fail(&mut self, why: &str) {
        if self.log {
            eprintln!("[gba{}] link dropped: {why}", self.port);
        }
        self.joystat &= JOYSTAT_AUTO;
        self.client.data = false;
        self.client.hs = 0;
    }

    fn client_reset(&mut self) {
        let code = self.game_code();
        self.write_send(code);
        self.write_joy_safe(0x20);
        let c = &mut self.client;
        c.data = false;
        c.hs = 1;
        c.ds = 0;
        // A fresh client reports an all-zero info block (no cartridge). The game answers by
        // assigning one with a block exchange (word 2), which later handshakes must report back.
        if c.status == 0 {
            c.status = 1;
        }
    }

    /// The game read JOY_TRANS (the send-complete interrupt on the GBA).
    fn client_read(&mut self) {
        let c = &mut self.client;
        let ok = if !c.data {
            match c.hs {
                1 => {
                    c.hs = 2;
                    true
                }
                4 if c.idx == 8 => {
                    if c.info[0] >> 24 != 0 {
                        c.hs = 5;
                    } else {
                        c.data = true;
                        c.hs = 0;
                        c.ds = 0;
                    }
                    true
                }
                4 => {
                    let v = c.info[c.idx];
                    c.idx += 1;
                    self.write_send(v);
                    true
                }
                6 => {
                    c.data = true;
                    c.hs = 0;
                    c.ds = 0;
                    if self.log {
                        eprintln!("[gba{}] link up", self.port);
                    }
                    true
                }
                _ => false,
            }
        } else {
            match c.ds {
                1 => {
                    c.ds = 0;
                    true
                }
                2 if c.idx >= 8 => {
                    if c.idx == 16 {
                        c.info = c.blk;
                        c.ds = 0;
                    } else {
                        let v = c.blk[c.idx - 8];
                        c.idx += 1;
                        self.write_send(v);
                    }
                    true
                }
                _ => false,
            }
        };
        if !ok {
            self.client_fail("unexpected read");
        }
    }

    /// The game wrote a word (the receive-complete interrupt on the GBA).
    fn client_recv(&mut self) {
        let w = self.take_recv();
        let code = self.game_code();
        let c = &mut self.client;
        let ok = if !c.data {
            match c.hs {
                2 if w == code => {
                    self.write_joy_safe(0x30);
                    self.client.hs = 3;
                    true
                }
                3 if w == 4 => {
                    let v = c.info[0];
                    c.idx = 1;
                    c.hs = 4;
                    self.write_send(v);
                    true
                }
                5 => {
                    c.info[2] = w;
                    c.hs = 6;
                    self.write_send(w);
                    true
                }
                _ => false,
            }
        } else {
            match c.ds {
                0 => {
                    c.idx = 0;
                    let t = w >> 28;
                    if w == 2 {
                        c.ds = 2;
                        true
                    } else if w == 3 {
                        // The game asks for a fresh handshake (after assigning an info block).
                        self.client_fail("re-handshake");
                        return;
                    } else if t == 0 || t == 15 {
                        false
                    } else if t <= 4 {
                        true
                    } else {
                        c.pkt_len = PKT_LEN[((w >> 24) & 3) as usize];
                        c.pkt.clear();
                        c.ds = 3;
                        self.packet_word(w);
                        true
                    }
                }
                3 => {
                    self.packet_word(w);
                    true
                }
                2 if c.idx < 8 => {
                    c.blk[c.idx] = w;
                    c.idx += 1;
                    if c.idx == 8 {
                        c.blk[0] = (c.blk[0] & !0x00FF_0000) | (c.info[0] & 0x00FF_0000);
                        c.blk[3] = c.info[3];
                        c.idx = 9;
                        let v = c.blk[0];
                        self.write_send(v);
                    }
                    true
                }
                _ => false,
            }
        };
        if !ok {
            self.client_fail(&format!("unexpected write {w:08X}"));
        }
    }

    fn packet_word(&mut self, w: u32) {
        let c = &mut self.client;
        c.pkt.push(w);
        if c.pkt.len() < c.pkt_len {
            return;
        }
        let kind = c.pkt[0] >> 28;
        // Bulk end (8) and stream end (12) are acknowledged in the reply status.
        match kind {
            8 => c.status = 2,
            12 => c.status = 3,
            _ => {}
        }
        let keys = c.keys & 0x3FF;
        let crc = crc8(&[keys as u8, (keys >> 8) as u8]) as u32;
        let reply = crc << 24 | (keys as u32) << 8 | c.status as u32;
        c.status = 1;
        c.ds = 1;
        c.packets += 1;
        c.last = std::mem::take(&mut c.pkt);
        if self.log {
            let sum: u32 = self.client.last[2..].iter().flat_map(|w| w.to_le_bytes()).map(|b| b as u32).sum::<u32>() & 0xFF;
            let p = &self.client.last;
            let mut s = format!("type {kind:2} len {:2} seq {} sum {}", p.len(), (p[0] >> 22) & 3, if sum == p[0] & 0xFF { "ok" } else { "BAD" });
            for w in p.iter() {
                let _ = write!(s, " {w:08X}");
            }
            eprintln!("[gba{}] packet {}", self.port, s);
            self.trace.push(s);
        }
        self.write_send(reply);
    }

    fn on_host_read(&mut self) {
        if self.boot == Boot::Running {
            self.client_read();
        }
    }

    pub fn snap(&mut self, s: &mut snap::Snap) {
        s.section("gba");
        let mut b = self.boot as u8;
        snap::fields!(s, self; joystat, send_buf, recv_buf, client_key, datalen, readpos, image);
        s.field(&mut b);
        self.boot = [Boot::Announce, Boot::KeyExchange, Boot::Header, Boot::Program, Boot::PostRecv, Boot::Handshake, Boot::Running][b.min(6) as usize];
        let c = &mut self.client;
        snap::fields!(s, c; data, hs, ds, idx, info, blk, pkt, pkt_len, keys, status, packets, last);
        snap::fields!(s, self; emu_base, now);
        let mut has = self.emu.is_some();
        s.field(&mut has);
        if s.is_loading() {
            self.emu = has.then(|| Box::new(gba::Gba::boot(&[])));
        }
        if let Some(e) = &mut self.emu {
            e.snap(s);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plays the host side of JoyBoot (as the GameCube SDK does) against `GbaLink`.
    #[test]
    fn joyboot_round_trip() {
        let mut g = GbaLink::new(1);
        let prog: Vec<u32> = (0..0x100u32).map(|i| i.wrapping_mul(0x0101_0101) ^ 0xA5A5_0000).collect(); // header + body
        let r = g.command(&[0xFF]);
        assert_eq!(r, vec![0, 4, JOYSTAT_SEND]);
        let r = g.command(&[0x14]);
        let client = u32::from_le_bytes(r[..4].try_into().unwrap()) ^ KEY_CLIENT_TRF;
        // Host key word: encodes the length; bit 9 clear selects "Kawa".
        let romlen = prog.len() * 4;
        let blocks = ((romlen - 8) >> 3) as u32 - 0x3F; // inverse of the size formula
        let session = (blocks & 0x7F) | ((blocks >> 7) & 0x7F) << 8;
        assert_eq!(session & 0x200, 0);
        let word = session ^ u32::from_le_bytes(*b"Kawa");
        g.command(&[0x15, word as u8, (word >> 8) as u8, (word >> 16) as u8, (word >> 24) as u8]);
        assert_eq!(g.boot, Boot::Header);
        assert_eq!(g.datalen, romlen + 4, "length formula");
        let mut key = client;
        let mut crc = CRC_INIT;
        let mut send = |g: &mut GbaLink, w: u32| {
            g.command(&[0x15, w as u8, (w >> 8) as u8, (w >> 16) as u8, (w >> 24) as u8]);
        };
        for (i, &w) in prog.iter().enumerate() {
            let index = i * 4;
            if index < 0xC0 {
                send(&mut g, w);
            } else {
                key = next_key(key);
                crc = crc_step(crc, w);
                let ptrkey = (0x0200_0000u32 + index as u32).wrapping_neg();
                send(&mut g, w ^ key ^ ptrkey ^ KEY_TYPE_JOYBUS);
            }
        }
        // CRC word, encrypted like the rest.
        let index = romlen;
        key = next_key(key);
        let ptrkey = (0x0200_0000u32 + index as u32).wrapping_neg();
        send(&mut g, (crc | (romlen as u32) << 16) ^ key ^ ptrkey ^ KEY_TYPE_JOYBUS);
        assert_eq!(g.boot, Boot::PostRecv);
        let p = g.program();
        assert_eq!(p.len(), romlen);
        assert_eq!(&p[0xC0..0xC4], &prog[0x30].to_le_bytes());
    }

    #[test]
    fn crc8_reference_values() {
        assert_eq!(crc8(&[0, 0]), 0x00);
        assert_eq!(crc8(&[1, 0]), 0x98);
        assert_eq!(crc8(&[0, 0x80]), 0x4C);
        assert_eq!(crc8(&[0xFF, 0x03]), 0xFC);
    }

    /// Plays the game's side of the client link: handshake, info block, one packet.
    #[test]
    fn client_link_handshake_and_packet() {
        let w = |g: &mut GbaLink, v: u32| g.command(&[0x15, v as u8, (v >> 8) as u8, (v >> 16) as u8, (v >> 24) as u8]);
        let r = |g: &mut GbaLink| {
            let o = g.command(&[0x14]);
            u32::from_le_bytes(o[..4].try_into().unwrap())
        };
        let stat = |g: &mut GbaLink| g.command(&[0x00])[2];
        let mut g = GbaLink::new(0);
        g.image = vec![0; 0x100];
        g.image[0xAC / 4] = 0x4553_3447; // "G4SE"
        g.boot = Boot::Running;
        g.command(&[0xFF]);
        assert_eq!(stat(&mut g), 0x28);
        assert_eq!(r(&mut g), 0x4553_3447);
        assert_eq!(stat(&mut g), 0x20);
        w(&mut g, 0x4553_3447);
        assert_eq!(stat(&mut g), 0x30);
        w(&mut g, 4);
        for _ in 0..8 {
            assert_eq!(stat(&mut g), 0x38);
            assert_eq!(r(&mut g), 0);
        }
        // A fresh client (info byte 3 = 0) goes straight to the data phase.
        assert!(g.client.data);
        g.client.keys = 1; // A
        let mut pkt = vec![0u32; 12];
        pkt[0] = 0x5300_0000; // type 5, length code 3 (12 words)
        pkt[2] = 0x0102_0304;
        pkt[0] |= 10;
        for &v in &pkt {
            w(&mut g, v);
        }
        assert_eq!(stat(&mut g), 0x38);
        assert_eq!(r(&mut g), 0x98 << 24 | 1 << 8 | 1);
        assert_eq!(g.client.packets, 1);
        assert_eq!(stat(&mut g), 0x30);
    }
}
