//! GameCube disc image reader (plain ISO/GCM and CISO), DOL parser and file table.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

const CISO_HEADER: u64 = 0x8000;

fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

/// Random-access view of the logical disc contents.
pub struct Disc {
    file: File,
    /// CISO: block size and per-block index into the stored blocks (None = sparse). Plain ISO: None.
    ciso: Option<(u64, Vec<Option<u32>>)>,
    pub game_id: String,
    pub title: String,
    pub dol_offset: u32,
    pub fst_offset: u32,
    pub fst_size: u32,
    pub files: Vec<FileEntry>,
}

#[derive(Clone, Debug)]
pub struct FileEntry {
    pub path: String,
    pub offset: u32,
    pub size: u32,
}

impl Disc {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Disc> {
        let mut file = File::open(path)?;
        let mut hdr = vec![0u8; CISO_HEADER as usize];
        file.read_exact(&mut hdr)?;
        let ciso = if &hdr[0..4] == b"CISO" {
            let bs = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as u64;
            let mut n = 0u32;
            let map = hdr[8..]
                .iter()
                .map(|&b| {
                    if b != 0 {
                        n += 1;
                        Some(n - 1)
                    } else {
                        None
                    }
                })
                .collect();
            Some((bs, map))
        } else {
            None
        };
        let mut d = Disc {
            file,
            ciso,
            game_id: String::new(),
            title: String::new(),
            dol_offset: 0,
            fst_offset: 0,
            fst_size: 0,
            files: Vec::new(),
        };
        let h = d.read_vec(0, 0x440)?;
        if be32(&h, 0x1C) != 0xC2339F3D {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "not a GameCube disc image"));
        }
        d.game_id = String::from_utf8_lossy(&h[0..6]).into_owned();
        d.title = String::from_utf8_lossy(&h[0x20..0x60]).trim_end_matches('\0').to_string();
        d.dol_offset = be32(&h, 0x420);
        d.fst_offset = be32(&h, 0x424);
        d.fst_size = be32(&h, 0x428);
        d.parse_fst()?;
        Ok(d)
    }

    /// Read `buf.len()` bytes at logical disc offset `off`. Out-of-range/sparse areas read as zero.
    pub fn read(&mut self, mut off: u64, buf: &mut [u8]) -> io::Result<()> {
        match &self.ciso {
            None => {
                self.file.seek(SeekFrom::Start(off))?;
                let mut done = 0;
                while done < buf.len() {
                    let n = self.file.read(&mut buf[done..])?;
                    if n == 0 {
                        buf[done..].fill(0);
                        break;
                    }
                    done += n;
                }
            }
            Some((bs, map)) => {
                let bs = *bs;
                let mut done = 0usize;
                while done < buf.len() {
                    let blk = (off / bs) as usize;
                    let o = off % bs;
                    let take = ((bs - o) as usize).min(buf.len() - done);
                    match map.get(blk).copied().flatten() {
                        Some(idx) => {
                            self.file.seek(SeekFrom::Start(CISO_HEADER + idx as u64 * bs + o))?;
                            self.file.read_exact(&mut buf[done..done + take])?;
                        }
                        None => buf[done..done + take].fill(0),
                    }
                    done += take;
                    off += take as u64;
                }
            }
        }
        Ok(())
    }

    pub fn read_vec(&mut self, off: u64, len: usize) -> io::Result<Vec<u8>> {
        let mut v = vec![0u8; len];
        self.read(off, &mut v)?;
        Ok(v)
    }

    fn parse_fst(&mut self) -> io::Result<()> {
        let f = self.read_vec(self.fst_offset as u64, self.fst_size as usize)?;
        let n = be32(&f, 8) as usize;
        let strs = &f[n * 12..];
        let name = |o: usize| -> String {
            let e = strs[o..].iter().position(|&c| c == 0).unwrap_or(0);
            String::from_utf8_lossy(&strs[o..o + e]).into_owned()
        };
        let mut path: Vec<String> = Vec::new();
        let mut ends: Vec<usize> = vec![n];
        let mut i = 1;
        while i < n {
            while i >= *ends.last().unwrap() {
                ends.pop();
                path.pop();
            }
            let e = &f[i * 12..i * 12 + 12];
            let is_dir = e[0] != 0;
            let no = (be32(e, 0) & 0x00FF_FFFF) as usize;
            let a = be32(e, 4);
            let b = be32(e, 8);
            let nm = name(no);
            if is_dir {
                path.push(nm);
                ends.push(b as usize);
            } else {
                let mut full = path.join("/");
                if !full.is_empty() {
                    full.push('/');
                }
                full.push_str(&nm);
                self.files.push(FileEntry { path: full, offset: a, size: b });
            }
            i += 1;
        }
        Ok(())
    }

    pub fn load_dol(&mut self) -> io::Result<Dol> {
        let h = self.read_vec(self.dol_offset as u64, 0x100)?;
        let mut sections = Vec::new();
        for i in 0..18 {
            let off = be32(&h, i * 4);
            let addr = be32(&h, 0x48 + i * 4);
            let size = be32(&h, 0x90 + i * 4);
            if size == 0 {
                continue;
            }
            let data = self.read_vec(self.dol_offset as u64 + off as u64, size as usize)?;
            sections.push(Section { addr, data, is_text: i < 7 });
        }
        Ok(Dol {
            sections,
            bss_addr: be32(&h, 0xD8),
            bss_size: be32(&h, 0xDC),
            entry: be32(&h, 0xE0),
        })
    }
}

pub struct Section {
    pub addr: u32,
    pub data: Vec<u8>,
    pub is_text: bool,
}

pub struct Dol {
    pub sections: Vec<Section>,
    pub bss_addr: u32,
    pub bss_size: u32,
    pub entry: u32,
}

impl Dol {
    pub fn text_sections(&self) -> impl Iterator<Item = &Section> {
        self.sections.iter().filter(|s| s.is_text)
    }

    /// Read a big-endian word from the initialised image, if the address is inside a section.
    pub fn read_u32(&self, addr: u32) -> Option<u32> {
        for s in &self.sections {
            if addr >= s.addr && addr.wrapping_add(4) <= s.addr + s.data.len() as u32 {
                return Some(be32(&s.data, (addr - s.addr) as usize));
            }
        }
        None
    }

    pub fn is_text_addr(&self, addr: u32) -> bool {
        self.text_sections().any(|s| addr >= s.addr && addr < s.addr + s.data.len() as u32)
    }
}

/// Find the single disc image in a directory (used by tools so no path needs to be typed).
pub fn find_image(dir: impl AsRef<Path>) -> Option<std::path::PathBuf> {
    std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).find(|p| {
        matches!(
            p.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref(),
            Some("ciso" | "iso" | "gcm")
        )
    })
}
