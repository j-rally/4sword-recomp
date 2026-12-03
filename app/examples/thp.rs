fn main() {
    let mut d = disc::Disc::open(disc::find_image(".").unwrap()).unwrap();
    for f in d.files.clone() {
        if !f.path.ends_with(".thp") { continue; }
        let h = d.read_vec(f.offset as u64, 0x60).unwrap();
        let be = |b: &[u8], o: usize| u32::from_be_bytes([b[o], b[o+1], b[o+2], b[o+3]]);
        let comp_off = be(&h, 0x20) as u64;
        let c = d.read_vec(f.offset as u64 + comp_off, 0x40).unwrap();
        let n = be(&c, 0) as usize;
        println!("{} ver {:08X} frames {} fps {} comps {:?}", f.path, be(&h, 4), be(&h, 0x14), f32::from_bits(be(&h, 0x10)), &c[4..4 + n]);
        let mut p = 0x14usize;
        for t in &c[4..4 + n] {
            if *t == 0 { println!("  video {}x{}", be(&c, p), be(&c, p + 4)); p += 12; }
            else if *t == 1 { println!("  audio ch {} rate {} samples {}", be(&c, p), be(&c, p + 4), be(&c, p + 8)); p += 16; }
        }
    }
}
