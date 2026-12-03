//! Static recompiler: main.dol (PowerPC) -> Rust source for the `game_code` crate.
//!
//! Every word of every text section is translated (linear sweep), so no code can be missed
//! by discovery; what discovery decides is only where control may *enter* (block entries) and
//! how blocks are grouped into Rust functions. Entering at an address that is not a known
//! entry falls back to the interpreter for one block, so wrong guesses cost speed, not
//! correctness.

use cpu::table::{branch_target, decode, Kind};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::PathBuf;

const MAX_CHUNK_INSNS: usize = 1500;
const MAX_FILE_INSNS: usize = 12000;

struct Prog {
    /// addr -> instruction word for every text word
    text: BTreeMap<u32, u32>,
    entries: BTreeSet<u32>,
    func_starts: BTreeSet<u32>,
}

impl Prog {
    fn is_text(&self, a: u32) -> bool {
        a & 3 == 0 && self.text.contains_key(&a)
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut disc_path: Option<PathBuf> = None;
    let mut out = PathBuf::from("crates/game_code/src/gen");
    let mut xref: Option<u32> = None;
    let mut dis: Option<(u32, u32)> = None;
    let mut find: Option<u32> = None;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--disc" => disc_path = args.next().map(PathBuf::from),
            "--out" => out = PathBuf::from(args.next().expect("--out needs a path")),
            "--dis" => {
                let a = u32::from_str_radix(args.next().unwrap().trim_start_matches("0x"), 16).unwrap();
                let n = args.next().and_then(|v| v.parse().ok()).unwrap_or(64);
                dis = Some((a, n));
            }
            "--xref" => xref = Some(u32::from_str_radix(args.next().unwrap().trim_start_matches("0x"), 16).unwrap()),
            "--find" => find = Some(u32::from_str_radix(args.next().unwrap().trim_start_matches("0x"), 16).unwrap()),
            _ => panic!("unknown argument {a}"),
        }
    }
    let disc_path = disc_path.or_else(|| disc::find_image(".")).expect("no disc image found (pass --disc)");
    let mut d = disc::Disc::open(&disc_path).expect("open disc");
    eprintln!("disc: {} {}", d.game_id, d.title);
    let dol = d.load_dol().expect("read main.dol");
    if let Some((a, n)) = dis {
        for k in 0..n {
            let addr = a + 4 * k;
            if let Some(i) = dol.read_u32(addr) {
                println!("{addr:08X}: {i:08X}  {}", ppc750cl::Ins::new(i).simplified());
            }
        }
        return;
    }
    if let Some(t) = xref {
        // Direct branches to `t`, and lis/addi pairs or data words equal to it (function pointers).
        for s in dol.text_sections() {
            for (k, w) in s.data.chunks_exact(4).enumerate() {
                let x = u32::from_be_bytes([w[0], w[1], w[2], w[3]]);
                let a = s.addr + 4 * k as u32;
                if x >> 26 == 18 {
                    let off = ((x & 0x03FF_FFFC) << 6) as i32 >> 6;
                    let dst = if x & 2 != 0 { off as u32 } else { a.wrapping_add(off as u32) };
                    if dst == t { println!("{} {a:08X}", if x & 1 != 0 { "bl" } else { "b " }); }
                }
            }
        }
        find = Some(t);
    }
    if let Some(v) = find {
        // Find code that builds constant `v` (lis+ori/addi) or data words equal to it.
        for s in &dol.sections {
            for (k, w) in s.data.chunks_exact(4).enumerate() {
                let x = u32::from_be_bytes([w[0], w[1], w[2], w[3]]);
                let a = s.addr + 4 * k as u32;
                if x == v { println!("data {a:08X}"); }
                if s.is_text && x >> 26 == 15 && (x & 0xFFFF) as u32 == (v >> 16) || s.is_text && x >> 26 == 15 && ((x & 0xFFFF) as u32) == ((v >> 16) + ((v >> 15) & 1)) & 0xFFFF {
                    // check the next few instructions for the low half
                    for j in 1..6 {
                        if let Some(y) = dol.read_u32(a + 4 * j) {
                            if (y >> 26 == 24 || y >> 26 == 14) && (y & 0xFFFF) == (v & 0xFFFF) { println!("code {a:08X}"); break; }
                        }
                    }
                }
            }
        }
        return;
    }

    let mut p = Prog { text: BTreeMap::new(), entries: BTreeSet::new(), func_starts: BTreeSet::new() };
    for s in dol.text_sections() {
        for (k, w) in s.data.chunks_exact(4).enumerate() {
            p.text.insert(s.addr + 4 * k as u32, u32::from_be_bytes([w[0], w[1], w[2], w[3]]));
        }
    }
    discover(&mut p, &dol);
    let stats = emit(&p, &out);
    eprintln!(
        "text words: {}  entries: {}  functions: {}  chunks: {}  files: {}",
        p.text.len(),
        p.entries.len(),
        p.func_starts.len(),
        stats.0,
        stats.1
    );
}

fn discover(p: &mut Prog, dol: &disc::Dol) {
    p.entries.insert(dol.entry);
    p.func_starts.insert(dol.entry);
    // Start of each text section.
    for s in dol.text_sections() {
        p.entries.insert(s.addr);
        p.func_starts.insert(s.addr);
    }
    let text: Vec<(u32, u32)> = p.text.iter().map(|(a, i)| (*a, *i)).collect();
    let mut prev_end = true;
    // Register constant tracking for lis/addi|ori pairs (reset at block boundaries).
    let mut hi: [Option<u32>; 32] = [None; 32];
    for &(pc, i) in &text {
        if prev_end {
            p.entries.insert(pc);
            hi = [None; 32];
        }
        let op = decode(i);
        let lk = i & 1 != 0;
        match op.kind {
            Kind::B | Kind::Bc => {
                let t = branch_target(i, pc);
                if p.is_text(t) {
                    p.entries.insert(t);
                    if lk || (op.kind == Kind::B && !p.near(pc, t)) {
                        p.func_starts.insert(t);
                    }
                }
            }
            _ => {}
        }
        if op.is_branch() && lk {
            p.entries.insert(pc + 4);
        }
        // lis rD,hi / addi|ori rX,rD,lo  -> address constants pointing at code (function pointers).
        let prim = i >> 26;
        let (rd, ra) = ((i >> 21) & 31, (i >> 16) & 31);
        match prim {
            15 if ra == 0 => hi[rd as usize] = Some(i << 16),
            14 | 24 => {
                let (src, dst) = if prim == 14 { (ra, rd) } else { (rd, ra) };
                if let Some(h) = hi[src as usize] {
                    let v = if prim == 14 { h.wrapping_add(i as u16 as i16 as i32 as u32) } else { h | (i & 0xFFFF) };
                    if p.is_text(v) {
                        p.entries.insert(v);
                        p.func_starts.insert(v);
                    }
                    hi[dst as usize] = None;
                }
            }
            _ => {
                // Any other write to rD invalidates a tracked high half (conservative: by rD field).
                if prim != 36 && prim != 38 && prim != 44 && !(52..=55).contains(&prim) && !(60..=61).contains(&prim) {
                    hi[rd as usize] = None;
                }
            }
        }
        prev_end = op.is_branch() || op.end;
    }
    // Pointer scan over data sections: jump tables, vtables, callback tables.
    for s in dol.sections.iter().filter(|s| !s.is_text) {
        for w in s.data.chunks_exact(4) {
            let v = u32::from_be_bytes([w[0], w[1], w[2], w[3]]);
            if p.is_text(v) {
                p.entries.insert(v);
            }
        }
    }
}

impl Prog {
    /// Heuristic: an unconditional branch within the same neighbourhood is a local jump,
    /// a far one is a tail call to another function.
    fn near(&self, a: u32, b: u32) -> bool {
        a.abs_diff(b) < 0x2000
    }
}

fn emit(p: &Prog, out: &PathBuf) -> (usize, usize) {
    std::fs::create_dir_all(out).unwrap();
    for e in std::fs::read_dir(out).unwrap().flatten() {
        let _ = std::fs::remove_file(e.path());
    }
    let addrs: Vec<u32> = p.text.keys().copied().collect();

    // Group into chunks: split at function starts, at gaps between sections, and at size cap.
    let mut chunks: Vec<(u32, u32)> = Vec::new(); // [start, end)
    let mut start = addrs[0];
    let mut count = 0usize;
    let mut prev = addrs[0].wrapping_sub(4);
    for &a in &addrs {
        let split = a != prev.wrapping_add(4)
            || (a != start && p.func_starts.contains(&a))
            || (count >= MAX_CHUNK_INSNS && p.entries.contains(&a));
        if split && a != start {
            chunks.push((start, prev + 4));
            start = a;
            count = 0;
        }
        count += 1;
        prev = a;
    }
    chunks.push((start, prev + 4));

    let mut files: Vec<String> = Vec::new();
    let mut table = String::new();
    let mut body = String::new();
    let mut file_insns = 0usize;
    let flush = |body: &mut String, files: &mut Vec<String>| {
        let name = format!("m{:03}", files.len());
        let src = format!(
            "// Generated by recomp. Do not edit.\n#![allow(unused_mut, unused_variables, unreachable_code, unused_parens, unused_imports, non_snake_case)]\nuse cpu::{{Cpu, MSR_FP}};\nuse cpu::ops as o;\n\n{}",
            body
        );
        std::fs::write(out.join(format!("{name}.rs")), src).unwrap();
        files.push(name);
        body.clear();
    };
    for &(s, e) in &chunks {
        let n = ((e - s) / 4) as usize;
        if file_insns + n > MAX_FILE_INSNS && !body.is_empty() {
            flush(&mut body, &mut files);
            file_insns = 0;
        }
        emit_chunk(p, s, e, &mut body);
        let modname = format!("m{:03}", files.len());
        for a in p.entries.range(s..e) {
            let _ = writeln!(table, "    (0x{a:08X}, {modname}::f_{s:08X}),");
        }
        file_insns += n;
    }
    if !body.is_empty() {
        flush(&mut body, &mut files);
    }
    let mut m = String::from("// Generated by recomp. Do not edit.\n");
    for f in &files {
        let _ = writeln!(m, "pub mod {f};");
    }
    let _ = writeln!(m, "\n/// (guest entry address, host function) sorted by address.\npub static ENTRIES: &[(u32, fn(&mut cpu::Cpu))] = &[");
    m.push_str(&table);
    m.push_str("];\n");
    std::fs::write(out.join("mod.rs"), m).unwrap();
    (chunks.len(), files.len())
}

fn emit_chunk(p: &Prog, s: u32, e: u32, out: &mut String) {
    let local = |t: u32| t >= s && t < e && p.entries.contains(&t);
    let _ = writeln!(out, "pub fn f_{s:08X}(c: &mut Cpu) {{\n    let mut pc = c.pc;\n    loop {{\n        match pc {{");
    let entries: Vec<u32> = p.entries.range(s..e).copied().collect();
    for (bi, &b) in entries.iter().enumerate() {
        let next_entry = entries.get(bi + 1).copied().unwrap_or(e);
        // A block runs from b to the first control transfer or the next entry.
        let mut a = b;
        let mut insns: Vec<(u32, u32)> = Vec::new();
        let mut term: Option<(u32, u32)> = None;
        while a < next_entry {
            let i = p.text[&a];
            let op = decode(i);
            if op.is_branch() || op.end {
                term = Some((a, i));
                break;
            }
            insns.push((a, i));
            a += 4;
        }
        let ninsn = insns.len() + term.is_some() as usize;
        let _ = writeln!(out, "            0x{b:08X} => {{\n                c.downcount -= {ninsn};");
        let mut fp_checked = false;
        for &(a, i) in &insns {
            let op = decode(i);
            if op.fp && !fp_checked {
                fp_checked = true;
                let _ = writeln!(out, "                if c.msr & MSR_FP == 0 {{ c.pc = 0x{a:08X}; c.exception(0x800, 0); return; }}");
            }
            let _ = writeln!(out, "                o::{}(c, 0x{i:08X});", op.name);
        }
        let goto = |t: u32| -> String {
            if local(t) {
                format!("{{ pc = 0x{t:08X}; if c.downcount > 0 {{ continue; }} c.pc = pc; return; }}")
            } else {
                format!("{{ c.pc = 0x{t:08X}; return; }}")
            }
        };
        match term {
            None => {
                // Falls through into the next entry (or off the end of the chunk).
                let _ = writeln!(out, "                {}", goto(a));
            }
            Some((a, i)) => {
                let op = decode(i);
                let lk = i & 1 != 0;
                let next = a + 4;
                let set_lr = if lk { format!("c.lr = 0x{next:08X}; ") } else { String::new() };
                let bo = (i >> 21) & 31;
                let bi_ = (i >> 16) & 31;
                match op.kind {
                    Kind::Normal => {
                        // `end` instruction (mtmsr): execute, then return to the dispatcher.
                        let _ = writeln!(out, "                o::{}(c, 0x{i:08X});\n                c.pc = 0x{next:08X}; return;", op.name);
                    }
                    Kind::B => {
                        let t = branch_target(i, a);
                        if lk {
                            let _ = writeln!(out, "                {set_lr}c.pc = 0x{t:08X}; return;");
                        } else {
                            let _ = writeln!(out, "                {}", goto(t));
                        }
                    }
                    Kind::Bc => {
                        let t = branch_target(i, a);
                        if lk {
                            let _ = writeln!(out, "                let tk = o::bc_cond(c, {bo}, {bi_}); {set_lr}\n                if tk {{ c.pc = 0x{t:08X}; return; }}\n                {}", goto(next));
                        } else {
                            let _ = writeln!(out, "                if o::bc_cond(c, {bo}, {bi_}) {}\n                {}", goto(t), goto(next));
                        }
                    }
                    Kind::Bclr => {
                        let _ = writeln!(out, "                let t = c.lr & !3;\n                let tk = o::bc_cond(c, {bo}, {bi_}); {set_lr}\n                if tk {{ c.pc = t; return; }}\n                {}", goto(next));
                    }
                    Kind::Bcctr => {
                        let _ = writeln!(out, "                let tk = o::bc_cond(c, {}, {bi_}); {set_lr}\n                if tk {{ c.pc = c.ctr & !3; return; }}\n                {}", bo | 4, goto(next));
                    }
                    Kind::Sc => {
                        let _ = writeln!(out, "                c.pc = 0x{next:08X}; c.exception(0xC00, 0); return;");
                    }
                    Kind::Rfi => {
                        let _ = writeln!(out, "                c.rfi(); return;");
                    }
                    Kind::Trap | Kind::Illegal => {
                        // Rare: let the interpreter execute it (it raises the right exception).
                        let _ = writeln!(out, "                c.downcount += 1; c.pc = 0x{a:08X}; cpu::interp::step(c); return;");
                    }
                }
            }
        }
        let _ = writeln!(out, "            }}");
    }
    let _ = writeln!(out, "            _ => {{ c.pc = pc; return; }}\n        }}\n    }}\n}}\n");
}
