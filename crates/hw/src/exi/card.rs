//! Memory card (59-block, 4 Mbit) behind EXI. Backed by a raw image file.

use std::path::PathBuf;

pub const CARD_SIZE: usize = 0x80000;
const SIZE_MBIT: u32 = 4;

pub struct MemCard {
    pub data: Vec<u8>,
    path: PathBuf,
    dirty: bool,
    /// Never write the file (an online guest plays the host's card).
    pub read_only: bool,
    cmd: Vec<u8>,
    status: u8,
    /// Raised when an erase/program completes; the EXI channel turns it into EXIINT.
    pub irq: bool,
    int_enable: bool,
    read_pos: Option<usize>,
}

/// This console's memory card flash ID (mirrored into SRAM).
pub const FLASH_ID: [u8; 12] = [0x46, 0x53, 0x41, 0x2D, 0x52, 0x45, 0x43, 0x4F, 0x4D, 0x50, 0x00, 0x01];

/// The SDK's card checksum: sums of the big-endian 16-bit words and of their complements.
fn checksum(b: &[u8]) -> (u16, u16) {
    let (mut s, mut i) = (0u16, 0u16);
    for w in b.chunks_exact(2) {
        let v = u16::from_be_bytes([w[0], w[1]]);
        s = s.wrapping_add(v);
        i = i.wrapping_add(!v);
    }
    (if s == 0xFFFF { 0 } else { s }, if i == 0xFFFF { 0 } else { i })
}

/// A freshly formatted card image, as CARDFormat would write it (ANSI encoding).
pub fn formatted() -> Vec<u8> {
    const BLOCK: usize = 0x2000;
    let mut d = vec![0xFFu8; CARD_SIZE];
    // Block 0: header. Serial = flash ID scrambled with the format time.
    let format_time: u64 = 0x0000_0001_2345_6789;
    let h = &mut d[..0x200];
    let mut rand = format_time;
    for i in 0..12 {
        rand = rand.wrapping_mul(1103515245).wrapping_add(12345) >> 16;
        h[i] = FLASH_ID[i].wrapping_add(rand as u8);
        rand = (rand.wrapping_mul(1103515245).wrapping_add(12345) >> 16) & 0x7FFF;
    }
    h[0x0C..0x14].copy_from_slice(&format_time.to_be_bytes());
    h[0x14..0x18].copy_from_slice(&0u32.to_be_bytes()); // SRAM counter bias
    h[0x18..0x1C].copy_from_slice(&0u32.to_be_bytes()); // SRAM language
    h[0x1C..0x20].copy_from_slice(&0u32.to_be_bytes());
    h[0x20..0x22].copy_from_slice(&0u16.to_be_bytes()); // device ID
    h[0x22..0x24].copy_from_slice(&(SIZE_MBIT as u16).to_be_bytes());
    h[0x24..0x26].copy_from_slice(&0u16.to_be_bytes()); // encoding: ANSI
    let (s, i) = checksum(&h[..0x1FC]);
    h[0x1FC..0x1FE].copy_from_slice(&s.to_be_bytes());
    h[0x1FE..0x200].copy_from_slice(&i.to_be_bytes());
    // Blocks 1, 2: directory (all entries empty) and its backup.
    for (k, b) in [1usize, 2].into_iter().enumerate() {
        let dir = &mut d[b * BLOCK..(b + 1) * BLOCK];
        dir[0x1FFA..0x1FFC].copy_from_slice(&(k as u16).to_be_bytes());
        let (s, i) = checksum(&dir[..0x1FFC]);
        dir[0x1FFC..0x1FFE].copy_from_slice(&s.to_be_bytes());
        dir[0x1FFE..].copy_from_slice(&i.to_be_bytes());
    }
    // Blocks 3, 4: block allocation table and its backup.
    let total_blocks = (CARD_SIZE / BLOCK) as u16;
    for (k, b) in [3usize, 4].into_iter().enumerate() {
        let bat = &mut d[b * BLOCK..(b + 1) * BLOCK];
        bat.fill(0);
        bat[4..6].copy_from_slice(&(k as u16).to_be_bytes()); // update counter
        bat[6..8].copy_from_slice(&(total_blocks - 5).to_be_bytes()); // free blocks
        bat[8..10].copy_from_slice(&4u16.to_be_bytes()); // last allocated
        let (s, i) = checksum(&bat[4..]);
        bat[0..2].copy_from_slice(&s.to_be_bytes());
        bat[2..4].copy_from_slice(&i.to_be_bytes());
    }
    d
}

const ST_READY: u8 = 0x01;
const ST_UNLOCKED: u8 = 0x40;

impl MemCard {
    pub fn open(path: PathBuf) -> MemCard {
        let (data, dirty) = match std::fs::read(&path) {
            Ok(d) if d.len() == CARD_SIZE && d.iter().any(|&b| b != 0xFF) => (d, false),
            // New (or never written) card: cards ship formatted, so format it for this console.
            _ => (formatted(), true),
        };
        MemCard { data, path, dirty, read_only: false, cmd: Vec::new(), status: ST_READY | ST_UNLOCKED, irq: false, int_enable: false, read_pos: None }
    }

    pub fn flush(&mut self) {
        if self.dirty && !self.read_only {
            if let Some(p) = self.path.parent() {
                let _ = std::fs::create_dir_all(p);
            }
            let tmp = self.path.with_extension("tmp");
            if std::fs::write(&tmp, &self.data).is_ok() {
                let _ = std::fs::rename(&tmp, &self.path);
                self.dirty = false;
            }
        }
    }

    pub fn select(&mut self) {
        self.cmd.clear();
        self.read_pos = None;
    }

    fn addr_rw(&self) -> usize {
        let b = &self.cmd;
        ((((b[1] & 0x7F) as usize) << 17) | ((b[2] as usize) << 9) | (((b[3] & 3) as usize) << 7) | (b[4] & 0x7F) as usize) % CARD_SIZE
    }

    pub fn deselect(&mut self) {
        if self.cmd.is_empty() {
            return;
        }
        if std::env::var_os("FSA_LOG_CARD").is_some() {
            let n = self.cmd.len().min(9);
            eprintln!("[card] cmd {:02X?} len {} read_pos {:?}", &self.cmd[..n], self.cmd.len(), self.read_pos);
        }
        match self.cmd[0] {
            0xF1 if self.cmd.len() >= 3 => {
                let a = ((((self.cmd[1] & 0x7F) as usize) << 17) | ((self.cmd[2] as usize) << 9)) & !0x1FFF;
                let a = a % CARD_SIZE;
                self.data[a..a + 0x2000].fill(0xFF);
                self.dirty = true;
                self.done();
            }
            0xF2 if self.cmd.len() >= 5 => {
                let a = self.addr_rw();
                let payload = &self.cmd[5..];
                let n = payload.len().min(128);
                let page = a & !0x7F;
                for k in 0..n {
                    let dst = page + ((a + k) & 0x7F);
                    self.data[dst] = payload[k];
                }
                self.dirty = true;
                self.done();
            }
            0xF4 => {
                self.data.fill(0xFF);
                self.dirty = true;
                self.done();
            }
            _ => {}
        }
        self.cmd.clear();
    }

    fn done(&mut self) {
        self.status |= ST_READY;
        if self.int_enable {
            self.irq = true;
        }
    }

    pub fn xfer(&mut self, b: u8) -> u8 {
        if let Some(pos) = self.read_pos {
            let v = self.data[pos % CARD_SIZE];
            self.read_pos = Some(pos + 1);
            return v;
        }
        self.cmd.push(b);
        let n = self.cmd.len();
        match self.cmd[0] {
            0x00 => {
                // Get ID: 0x00 0x00, then 4 bytes of ID.
                if n >= 3 {
                    let id = SIZE_MBIT;
                    return (id >> (8 * (3 - ((n - 3).min(3))))) as u8;
                }
                0
            }
            0x83 => {
                if n >= 2 {
                    return self.status;
                }
                0
            }
            0x89 => {
                self.status &= !0x18;
                0
            }
            0x81 => {
                if n == 2 {
                    self.int_enable = b & 1 != 0;
                }
                0
            }
            0x52 => {
                // 4 address bytes + 4 dummy bytes, then data.
                if n == 9 {
                    let a = self.addr_rw();
                    self.read_pos = Some(a);
                }
                0
            }
            _ => 0,
        }
    }
}

impl MemCard {
    /// Contents and protocol state. Loading does not mark the card dirty: the file on disk is only
    /// rewritten if the game writes to the card again.
    pub fn snap(&mut self, s: &mut snap::Snap) {
        s.section("card");
        snap::fields!(s, self; data, cmd, status, irq, int_enable, read_pos);
    }
}
