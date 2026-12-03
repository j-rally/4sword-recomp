//! Boots the game's GBA client (if extracted locally to dumps/gba1/client.bin) with no link
//! partner: it must unpack itself, set up interrupts and reach its idle loop.

#[test]
fn client_boots_standalone() {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../dumps/gba1/client.bin");
    let Ok(img) = std::fs::read(p) else {
        eprintln!("skipped: {p} not present");
        return;
    };
    let mut g = gba::Gba::boot(&img);
    let frame = 280_896u64;
    g.run_to(frame * 120);
    eprintln!("pc {:08X} cpsr {:08X} frames {} undefined {} ie {:04X} ime {} joycnt {:04X} joystat {:02X} dispcnt {:04X}",
        g.cpu.pc, g.cpu.cpsr, g.frames, g.cpu.undefined, g.bus.ie, g.bus.ime, g.bus.joycnt, g.bus.joystat, g.bus.io16(0));
    std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/../../dumps/gba_standalone.ppm"), g.frame_ppm()).unwrap();
    assert_eq!(g.cpu.undefined, 0);
    assert!(g.frames >= 119);
    assert!(g.bus.ie & 0x80 != 0, "serial interrupt enabled");
}
