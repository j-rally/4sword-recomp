//! GBA BIOS software interrupts, done in Rust (no BIOS image is needed).

use crate::bus::Bus;
use crate::cpu::Arm;

pub fn swi(cpu: &mut Arm, bus: &mut Bus, n: u32) {
    let r = &mut cpu.r;
    match n {
        0x01 => register_ram_reset(bus, r[0]),
        0x02 => bus.halted = true,
        0x06 => div(r),
        0x08 => r[0] = (r[0] as f64).sqrt() as u32,
        0x0B => cpu_set(bus, r[0], r[1], r[2]),
        0x0C => cpu_fast_set(bus, r[0], r[1], r[2]),
        0x11 | 0x12 => {
            let out = lz77(bus, r[0]);
            write_out(bus, r[1], &out);
        }
        0x14 | 0x15 => {
            let out = rle(bus, r[0]);
            write_out(bus, r[1], &out);
        }
        // HardReset/SoftReset: the client resets the GBA after many failed link attempts.
        // A fake GBA just keeps running.
        0x00 | 0x26 => {}
        _ => {
            cpu.undefined += 1;
            if std::env::var_os("FSA_LOG_GBA").is_some() {
                eprintln!("[gba-emu] unhandled SWI {n:02X}");
            }
        }
    }
    bus.wait += 20;
}

fn div(r: &mut [u32; 16]) {
    let (a, b) = (r[0] as i32, r[1] as i32);
    if b == 0 {
        return;
    }
    let q = a.wrapping_div(b);
    r[0] = q as u32;
    r[1] = a.wrapping_rem(b) as u32;
    r[3] = q.unsigned_abs();
}

fn register_ram_reset(bus: &mut Bus, f: u32) {
    if f & 1 != 0 {
        bus.ewram.fill(0);
    }
    if f & 2 != 0 {
        bus.iwram[..0x7E00].fill(0);
    }
    if f & 4 != 0 {
        bus.pal.fill(0);
    }
    if f & 8 != 0 {
        bus.vram.fill(0);
    }
    if f & 16 != 0 {
        bus.oam.fill(0);
    }
}

fn cpu_set(bus: &mut Bus, mut src: u32, mut dst: u32, ctrl: u32) {
    let n = ctrl & 0x1F_FFFF;
    let fill = ctrl & (1 << 24) != 0;
    if ctrl & (1 << 26) != 0 {
        let v0 = bus.read32(src & !3);
        for _ in 0..n {
            let v = if fill { v0 } else { bus.read32(src & !3) };
            bus.write32(dst & !3, v);
            if !fill {
                src = src.wrapping_add(4);
            }
            dst = dst.wrapping_add(4);
        }
    } else {
        let v0 = bus.read16(src & !1);
        for _ in 0..n {
            let v = if fill { v0 } else { bus.read16(src & !1) };
            bus.write16(dst & !1, v);
            if !fill {
                src = src.wrapping_add(2);
            }
            dst = dst.wrapping_add(2);
        }
    }
}

fn cpu_fast_set(bus: &mut Bus, src: u32, dst: u32, ctrl: u32) {
    let n = ((ctrl & 0x1F_FFFF) + 7) & !7;
    cpu_set(bus, src, dst, (ctrl & (1 << 24)) | (1 << 26) | n);
}

fn lz77(bus: &mut Bus, mut s: u32) -> Vec<u8> {
    let hdr = bus.read32(s & !3);
    s += 4;
    let size = (hdr >> 8) as usize;
    let mut out = Vec::with_capacity(size);
    while out.len() < size {
        let flags = bus.read8(s);
        s += 1;
        for b in 0..8 {
            if out.len() >= size {
                break;
            }
            if flags & (0x80 >> b) != 0 {
                let x = bus.read8(s) as usize;
                let y = bus.read8(s + 1) as usize;
                s += 2;
                let n = (x >> 4) + 3;
                let disp = (((x & 15) << 8) | y) + 1;
                for _ in 0..n {
                    let v = if disp <= out.len() { out[out.len() - disp] } else { 0 };
                    out.push(v);
                }
            } else {
                out.push(bus.read8(s));
                s += 1;
            }
        }
    }
    out.truncate(size);
    out
}

fn rle(bus: &mut Bus, mut s: u32) -> Vec<u8> {
    let hdr = bus.read32(s & !3);
    s += 4;
    let size = (hdr >> 8) as usize;
    let mut out = Vec::with_capacity(size);
    while out.len() < size {
        let f = bus.read8(s);
        s += 1;
        if f & 0x80 != 0 {
            let v = bus.read8(s);
            s += 1;
            for _ in 0..(f & 0x7F) as usize + 3 {
                out.push(v);
            }
        } else {
            for _ in 0..(f & 0x7F) as usize + 1 {
                out.push(bus.read8(s));
                s += 1;
            }
        }
    }
    out.truncate(size);
    out
}

/// Write decompressed data as halfwords (works for VRAM too, which ignores byte writes).
fn write_out(bus: &mut Bus, dst: u32, data: &[u8]) {
    if !(5..=7).contains(&(dst >> 24)) {
        for (k, &b) in data.iter().enumerate() {
            bus.write8(dst.wrapping_add(k as u32), b);
        }
        return;
    }
    for (k, pair) in data.chunks(2).enumerate() {
        let lo = pair[0] as u16;
        let hi = *pair.get(1).unwrap_or(&0) as u16;
        bus.write16(dst.wrapping_add(2 * k as u32), lo | hi << 8);
    }
}
