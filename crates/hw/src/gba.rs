//! A Game Boy Advance on a controller port, as the game sees it over the JOY BUS link cable.
//!
//! Phase 1 answers the SDK's JoyBoot upload like the GBA BIOS does: key exchange, header, the
//! encrypted program and its CRC. The protocol is as documented by the community (Icedude907's
//! gba-joyboot-client and Seth Larson's port, MIT). Afterwards the uploaded client program would
//! run on the GBA; `client` takes its place.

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
                self.joystat = 0;
                if self.log {
                    eprintln!("[gba{}] client program started", self.port);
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

    fn client_recv(&mut self) {
        let w = self.take_recv();
        if self.log {
            let mut s = String::new();
            let _ = write!(s, "{w:08X}");
            self.trace.push(s);
            eprintln!("[gba{}] game -> gba {w:08X}", self.port);
        }
    }

    fn client_reset(&mut self) {
        if self.log {
            eprintln!("[gba{}] JOY reset while running", self.port);
        }
    }

    fn on_host_read(&mut self) {
        if self.boot == Boot::Running && self.log {
            eprintln!("[gba{}] game <- gba {:08X} stat {:02X}", self.port, self.send_buf, self.joystat);
        }
    }

    pub fn snap(&mut self, s: &mut snap::Snap) {
        s.section("gba");
        let mut b = self.boot as u8;
        snap::fields!(s, self; joystat, send_buf, recv_buf, client_key, datalen, readpos, image);
        s.field(&mut b);
        self.boot = [Boot::Announce, Boot::KeyExchange, Boot::Header, Boot::Program, Boot::PostRecv, Boot::Handshake, Boot::Running][b.min(6) as usize];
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
}
