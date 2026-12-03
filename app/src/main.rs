#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod hprof;
mod config;
mod input;
mod net;
mod rewind;
mod setup;
mod ui;
mod window;

use std::path::PathBuf;

fn main() {
    // Release builds are GUI programs; still print to the terminal when started from one.
    #[cfg(windows)]
    unsafe {
        windows_sys::Win32::System::Console::AttachConsole(windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS);
    }
    let mut args = std::env::args().skip(1);
    let mut disc_path: Option<PathBuf> = None;
    let mut headless_fields: Option<u32> = None;
    let mut dump_every: u32 = 0;
    let mut dump_from: u32 = 0;
    let mut save_at: Vec<(u32, PathBuf)> = Vec::new();
    let mut load_from: Option<PathBuf> = None;
    // Headless netplay (tests): --host, or --join CODE.
    let mut net_host = false;
    let mut net_join: Option<String> = None;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--headless" => headless_fields = Some(args.next().and_then(|v| v.parse().ok()).unwrap_or(600)),
            "--dump-from" => dump_from = args.next().and_then(|v| v.parse().ok()).unwrap_or(0),
            // --save-state-at N FILE: save the machine just before field N (headless, repeatable).
            "--save-state-at" => {
                let n = args.next().and_then(|v| v.parse().ok()).expect("--save-state-at N FILE");
                save_at.push((n, PathBuf::from(args.next().expect("--save-state-at N FILE"))));
            }
            // --load-state FILE: start from a saved state; field numbering continues from it.
            "--load-state" => load_from = args.next().map(PathBuf::from),
            "--dump-every" => dump_every = args.next().and_then(|v| v.parse().ok()).unwrap_or(60),
            "--files" => {
                let d = disc::Disc::open(disc::find_image(".").unwrap()).unwrap();
                for f in &d.files {
                    println!("{:08X} {:08X} {}", f.offset, f.size, f.path);
                }
                return;
            }
            // --extract DISC_PATH OUT: copy one file out of the disc image (research).
            "--extract" => {
                let (want, out) = (args.next().expect("PATH"), args.next().expect("OUT"));
                let mut d = disc::Disc::open(disc::find_image(".").unwrap()).unwrap();
                let f = d.files.iter().find(|f| f.path.eq_ignore_ascii_case(&want)).expect("no such file").clone();
                std::fs::write(out, d.read_vec(f.offset as u64, f.size as usize).unwrap()).unwrap();
                return;
            }
            "--rumble-test" => {
                // Pulse the controller's motors through the same code path the game uses.
                let base = std::env::current_exe().ok().and_then(|p| p.parent().map(|p| p.to_path_buf())).unwrap_or_default();
                let cfg = config::Config::load(&base.join("config.toml"));
                let mut inp = input::Input::new(&cfg);
                for _ in 0..20 {
                    inp.poll();
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                println!("controller found: {}", inp.has_pad());
                for k in 0..3 {
                    inp.set_rumble(0, true);
                    println!("rumble on ({}), supported: {}", k + 1, inp.rumble_active());
                    for _ in 0..20 {
                        inp.poll();
                        std::thread::sleep(std::time::Duration::from_millis(25));
                    }
                    inp.set_rumble(0, false);
                    std::thread::sleep(std::time::Duration::from_millis(500));
                }
                return;
            }
            // --state-raw IN OUT: decompress a save state file (research tools read RAM from it).
            "--state-raw" => {
                let (i, o) = (args.next().expect("IN"), args.next().expect("OUT"));
                let d = std::fs::read(&i).expect("read");
                let raw = zstd::stream::decode_all(&d[8..]).expect("not a save state file");
                std::fs::write(o, raw).expect("write");
                return;
            }
            // --zstd-bench RAW: size and time of each compression level for a raw state (research).
            "--zstd-bench" => {
                let d = std::fs::read(args.next().expect("RAW")).expect("read");
                if let Some(r) = args.next() {
                    // With a reference state (e.g. a fresh boot) as the dictionary.
                    let r = std::fs::read(r).expect("read ref");
                    for lv in [3, 9, 19] {
                        let mut c = zstd::bulk::Compressor::with_dictionary(lv, &r).unwrap();
                        c.set_parameter(zstd::zstd_safe::CParameter::WindowLog(27)).unwrap();
                        c.set_parameter(zstd::zstd_safe::CParameter::EnableLongDistanceMatching(true)).unwrap();
                        let t = std::time::Instant::now();
                        let out = c.compress(&d).unwrap();
                        println!("level {lv} with reference: {} KB, {:.2} s", out.len() / 1024, t.elapsed().as_secs_f64());
                    }
                    return;
                }
                for lv in [1, 3, 6, 9, 12, 15, 19] {
                    let t = std::time::Instant::now();
                    let c = zstd::bulk::compress(&d, lv).unwrap();
                    let tc = t.elapsed().as_secs_f64();
                    let t = std::time::Instant::now();
                    let _ = zstd::stream::decode_all(&c[..]).unwrap();
                    println!("level {lv}: {} KB, {tc:.2} s, unpack {:.2} s", c.len() / 1024, t.elapsed().as_secs_f64());
                }
                return;
            }
            "--host" => net_host = true,
            "--join" => net_join = args.next(),
            "--disc" => disc_path = args.next().map(PathBuf::from),
            other => disc_path = Some(PathBuf::from(other)),
        }
    }
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|p| p.to_path_buf()));
    let base = exe_dir.clone().unwrap_or_else(|| PathBuf::from("."));
    let mut cfg = config::Config::load(&base.join("config.toml"));
    let disc_path = if headless_fields.is_some() {
        disc_path.or_else(|| disc::find_image(".")).or_else(|| exe_dir.as_ref().and_then(disc::find_image)).expect("Put the Four Swords Adventures disc image next to the program (or pass its path).")
    } else {
        setup::install_panic_hook(base.clone());
        match setup::find_disc(disc_path, &mut cfg, &base) {
            Some(p) => p,
            None => return,
        }
    };

    let mut sys = match rt::System::boot(&disc_path) {
        Ok(s) => s,
        Err(e) => {
            setup::message("Four Swords Adventures", &format!("Couldn't start the game from {}: {e}", disc_path.display()), true);
            return;
        }
    };
    // FSA_CARD overrides the memory card file (automated tests use a scratch card).
    let card = std::env::var_os("FSA_CARD").map(std::path::PathBuf::from).unwrap_or_else(|| base.join("saves").join("MemoryCardA.raw"));
    sys.hw().exi.card_a = Some(hw::exi::card::MemCard::open(card));
    apply_pokes(&mut sys);
    if headless_fields.is_none() {
        // FSA_SKIP=N (tests): run the first N fields without video or pacing, applying FSA_INPUT,
        // then open the window there.
        if let Some(skip) = std::env::var("FSA_SKIP").ok().and_then(|v| v.parse::<u64>().ok()) {
            let script = std::env::var("FSA_INPUT").map(|s| parse_input_script(&s)).unwrap_or_default();
            sys.hw().pads[0] = hw::PadState { connected: true, ..hw::PadState::default() };
            for n in 0..skip {
                script.apply(n, &mut sys.hw().pads);
                sys.run_field();
                sys.hw().io.audio.clear();
            }
        }
        window::run(sys, cfg, base.clone());
        return;
    }
    let scale: u32 = std::env::var("FSA_SCALE").ok().and_then(|v| v.parse().ok()).unwrap_or(4);
    // Headless runs stay 4:3 (reference frames) unless FSA_WIDE=1.
    gfx::set_widescreen(std::env::var("FSA_WIDE").map(|v| v == "1").unwrap_or(false));
    let (device, queue) = gfx::render::headless_device().expect("no GPU adapter");
    let renderer = std::rc::Rc::new(std::cell::RefCell::new(gfx::Renderer::new(device, queue, scale)));
    sys.hw().gx.backend = Box::new(gfx::GpuHandle(renderer.clone()));
    if dump_every > 0 {
        let _ = std::fs::create_dir_all("dumps");
    }
    let fields = headless_fields.unwrap_or(600);
    let prof = std::env::var_os("FSA_DSP_PROF").is_some();
    dsp::PROF_ON.store(prof, std::sync::atomic::Ordering::Relaxed);
    // FSA_GPROF: sample the guest pc from another thread (profiling only).
    let gprof = std::env::var_os("FSA_GPROF").is_some();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sampler = gprof.then(|| {
        let pc_addr = &sys.cpu.pc as *const u32 as usize;
        let stop = stop.clone();
        std::thread::spawn(move || {
            let mut h: std::collections::HashMap<u32, u64> = Default::default();
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let pc = unsafe { std::ptr::read_volatile(pc_addr as *const u32) };
                *h.entry(pc).or_insert(0) += 1;
                std::thread::sleep(std::time::Duration::from_micros(50));
            }
            h
        })
    });
    hw::ai::TIMING.store(std::env::var_os("FSA_HPROF").is_none(), std::sync::atomic::Ordering::Relaxed);
    // FSA_HPROF=N: sample the host from field N on.
    let hprof_from: Option<u32> = std::env::var("FSA_HPROF").ok().map(|v| v.parse().unwrap_or(0));
    let mut hprof = None;
    let t0 = std::time::Instant::now();
    let mut total_audio = 0u64;
    let mut end_nanos = 0u64;
    let mut t_int = std::time::Instant::now();
    let mut worst = (0.0f64, 0u32);
    let wav_path = std::env::var("FSA_WAV").ok();
    let mut last_split = (0u64, 0u64, 0u64);
    let mut last_pipes = (0u64, 0u64);
    let mut max_field = 0.0f64;
    let hash_every: u64 = std::env::var("FSA_HASH").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut wav: Vec<i16> = Vec::new();
    // FSA_INPUT="300:start,310:,600:a,620:,700:up+b" - from that field on, hold those
    // GameCube inputs (a b x y z l r start, up/down/left/right on the stick, cu/cd/cl/cr
    // on the C-stick, du/dd/dl/dr on the d-pad); an empty list releases everything.
    // "700:2/a" drives pad 2 instead of pad 1.
    let script = std::env::var("FSA_INPUT").map(|s| parse_input_script(&s)).unwrap_or_default();
    // Like the window (which always reports pad 1), a controller is plugged in from boot.
    sys.hw().pads[0] = hw::PadState { connected: true, ..hw::PadState::default() };
    // FSA_PADS=N: N standard controllers plugged in (research and multiplayer tests).
    let npads: usize = std::env::var("FSA_PADS").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    for p in 1..npads.min(4) {
        sys.hw().pads[p] = hw::PadState { connected: true, ..hw::PadState::default() };
    }
    let mut start = 0u32;
    if let Some(p) = &load_from {
        let data = std::fs::read(p).expect("read save state");
        start = read_state_file(&mut sys, &data).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        apply_pokes(&mut sys);
        eprintln!("loaded state at field {start}");
    }
    if net_host || net_join.is_some() {
        headless_net(&mut sys, &renderer, net_join, start, fields, hash_every, &script, &base);
        return;
    }
    for n in start..fields {
        if let Some((_, path)) = save_at.iter().find(|(f, _)| *f == n) {
            std::fs::write(path, write_state_file(&mut sys, n)).expect("write save state");
            eprintln!("saved state at field {n} to {}", path.display());
        }
        if hprof_from == Some(n) {
            hprof = Some(hprof::Profiler::start());
        }
        script.apply(n as u64, &mut sys.hw().pads);
        let tf = std::time::Instant::now();
        // FSA_DRAW_LOG: log every draw of the last field.
        gfx::DRAW_LOG.store(n + 1 == fields && std::env::var_os("FSA_DRAW_LOG").is_some(), std::sync::atomic::Ordering::Relaxed);
        let (xfb, w, h) = sys.run_field();
        if wav_path.is_some() {
            wav.extend_from_slice(&sys.hw().io.audio);
        }
        let te = std::time::Instant::now();
        let shown = {
            let ram = &sys.cpu.ram[..cpu::RAM_SIZE];
            renderer.borrow_mut().end_field(ram, xfb, w, h)
        };
        end_nanos += te.elapsed().as_nanos() as u64;
        if dump_every > 0 && n >= dump_from && n % dump_every == 0 {
            if let Some((id, _, _)) = shown {
                if let Some((tw, th, px)) = renderer.borrow_mut().read_rgba(id) {
                    write_png(&format!("dumps/field_{n:05}.png"), tw, th, &px);
                }
            }
        }
        if hash_every > 0 && n as u64 % hash_every == 0 {
            // Differential testing: compare these lines between FSA_INTERP=2 and recompiled runs.
            let mut h: u64 = 0xCBF2_9CE4_8422_2325;
            for w in sys.cpu.ram[..cpu::RAM_SIZE].chunks_exact(8) {
                h = (h ^ u64::from_le_bytes(w.try_into().unwrap())).wrapping_mul(0x100_0000_01B3);
            }
            let g: u64 = sys.cpu.gpr.iter().fold(0u64, |a, &r| a.rotate_left(5) ^ r as u64);
            println!("hash {n} pc={:08X} ram={h:016X} gpr={g:016X} tb={}", sys.cpu.pc, sys.cpu.now());
        }
        max_field = max_field.max(tf.elapsed().as_secs_f64() * 1000.0);
        let audio_frames = sys.hw().io.audio.len() / 2;
        let peak = sys.hw().io.audio.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0);
        if n % 60 == 0 {
            eprintln!("  audio peak this field: {peak} (rate {})", sys.hw().io.audio_rate);
        }
        sys.hw().io.audio.clear();
        total_audio += audio_frames as u64;
        if prof && n % 60 == 0 {
            let mut v: Vec<(u64, usize)> = dsp::PROF.iter().enumerate().map(|(i, a)| (a.swap(0, std::sync::atomic::Ordering::Relaxed), i)).collect();
            v.sort_unstable_by(|a, b| b.cmp(a));
            let total: u64 = v.iter().map(|x| x.0).sum();
            let top: Vec<String> = v.iter().take(6).map(|(n, pc)| format!("{pc:04X}:{n}")).collect();
            eprintln!("  dsp window steps {total} top {}", top.join(" "));
        }
        if n % 60 == 0 {
            let ms = t_int.elapsed().as_secs_f64() * 1000.0 / 60.0;
            t_int = std::time::Instant::now();
            if ms > worst.0 && n > 0 {
                worst = (ms, n);
            }
            let (dn, gn) = (hw::ai::DSP_NANOS.load(std::sync::atomic::Ordering::Relaxed), gfx::GFX_NANOS.load(std::sync::atomic::Ordering::Relaxed));
            eprintln!(
                "  {ms:.2} ms/field (dsp {:.2}, gx backend {:.2}, end_field {:.2})",
                (dn - last_split.0) as f64 / 60e6,
                (gn - last_split.1) as f64 / 60e6,
                (end_nanos - last_split.2) as f64 / 60e6
            );
            last_split = (dn, gn, end_nanos);
            let (pc_, pn) = (gfx::render::PIPE_COUNT.load(std::sync::atomic::Ordering::Relaxed), gfx::render::PIPE_NANOS.load(std::sync::atomic::Ordering::Relaxed));
            eprintln!("  longest field {max_field:.2} ms, new pipelines {} ({:.1} ms)", pc_ - last_pipes.0, (pn - last_pipes.1) as f64 / 1e6);
            last_pipes = (pc_, pn);
            max_field = 0.0;
            let st = sys.hw().gx.stats.clone();
            eprintln!("  audio frames so far: {total_audio}  gfx: {:?}", renderer.borrow_mut().stats());
            eprintln!(
                "field {n}: pc={:08X} xfb={xfb:08X} {w}x{h} draws={} verts={} bp={} xf={} dl={} fin={}",
                sys.cpu.pc, st.draws, st.vertices, st.bp_writes, st.xf_writes, st.display_lists, st.finishes
            );
        }
    }
    if std::env::var_os("FSA_SERVE").is_some() {
        // Interactive test mode: keep the game alive and take commands from dumps/cmd.txt:
        //   line 1: "<fields> <dump every>"   (or "quit")
        //   line 2: input script with offsets relative to now, e.g. "0:up,30:,40:a,46:"
        // Frames go to dumps/live_NNNNN.png; dumps/done.txt receives the field reached.
        let mut n = fields as u64;
        let _ = std::fs::write("dumps/done.txt", n.to_string());
        loop {
            let cmd = loop {
                if let Ok(c) = std::fs::read_to_string("dumps/cmd.txt") {
                    let _ = std::fs::remove_file("dumps/cmd.txt");
                    break c;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            };
            let mut lines = cmd.lines();
            let head = lines.next().unwrap_or("").trim().to_string();
            if head == "quit" {
                break;
            }
            // "save FILE" / "load FILE": save states in serve mode.
            if let Some(f) = head.strip_prefix("save ") {
                std::fs::write(f.trim(), write_state_file(&mut sys, n as u32)).expect("save");
                let _ = std::fs::write("dumps/done.txt", n.to_string());
                continue;
            }
            if let Some(f) = head.strip_prefix("load ") {
                match std::fs::read(f.trim()).map_err(|e| e.to_string()).and_then(|d| read_state_file(&mut sys, &d)) {
                    Ok(at) => n = at as u64,
                    Err(e) => eprintln!("load failed: {e}"),
                }
                let _ = std::fs::write("dumps/done.txt", n.to_string());
                continue;
            }
            // "gba <mask>": research - which ports answer as a Game Boy Advance.
            if let Some(m) = head.strip_prefix("gba ") {
                sys.hw().si.gba_mask = m.trim().parse().unwrap_or(0);
                let _ = std::fs::write("dumps/done.txt", n.to_string());
                continue;
            }
            let mut it = head.split_whitespace();
            let count: u64 = it.next().and_then(|v| v.parse().ok()).unwrap_or(60);
            let every: u64 = it.next().and_then(|v| v.parse().ok()).unwrap_or(10).max(1);
            let scr = parse_input_script(lines.next().unwrap_or(""));
            for k in 0..count {
                scr.apply(k, &mut sys.hw().pads);
                let (xfb, w, h) = sys.run_field();
                let shown = {
                    let ram = &sys.cpu.ram[..cpu::RAM_SIZE];
                    renderer.borrow_mut().end_field(ram, xfb, w, h)
                };
                if k % every == 0 || k + 1 == count {
                    if let Some((id, _, _)) = shown {
                        if let Some((tw, th, px)) = renderer.borrow_mut().read_rgba(id) {
                            write_png(&format!("dumps/live_{n:05}.png"), tw, th, &px);
                        }
                    }
                }
                sys.hw().io.audio.clear();
                n += 1;
            }
            if let Some(c) = &mut sys.hw().exi.card_a {
                c.flush();
            }
            let _ = std::fs::write("dumps/done.txt", n.to_string());
        }
    }
    if let Ok(spec) = std::env::var("FSA_PEEK") {
        // FSA_PEEK=addr[:words],...  ("r13-752c" style SDA offsets allowed)
        let r13 = sys.cpu.gpr[13];
        eprintln!("r13={r13:08X} r2={:08X}", sys.cpu.gpr[2]);
        for item in spec.split(',') {
            let (a, n) = item.split_once(':').map(|(a, n)| (a, n.parse().unwrap_or(4))).unwrap_or((item, 4));
            let addr = if let Some(off) = a.strip_prefix("r13-") {
                r13.wrapping_sub(u32::from_str_radix(off, 16).unwrap())
            } else if let Some(off) = a.strip_prefix("*") {
                let p = u32::from_str_radix(off, 16).unwrap();
                sys.cpu.read32(p)
            } else {
                u32::from_str_radix(a, 16).unwrap()
            };
            let w: Vec<String> = (0..n).map(|k| format!("{:08X}", sys.cpu.read32(addr + 4 * k))).collect();
            eprintln!("  {a} = {addr:08X}: {}", w.join(" "));
        }
    }
    if std::env::var_os("FSA_DUMP").is_some() {
        dump_state(&mut sys);
    }
    let el = t0.elapsed().as_secs_f64();
    eprintln!("slowest 60-field window: {:.2} ms/field ending at field {}", worst.0, worst.1);
    eprintln!("{fields} fields in {el:.2}s ({:.1} fields/s)", fields as f64 / el);
    eprintln!("  DSP time {:.2}s", hw::ai::DSP_NANOS.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1e9);
    eprintln!("  DSP steps {} in {} runs", dsp::DSP_STEPS.load(std::sync::atomic::Ordering::Relaxed), hw::ai::DSP_CALLS.load(std::sync::atomic::Ordering::Relaxed));
    eprintln!("  GX backend time {:.2}s, end_field {:.2}s", gfx::GFX_NANOS.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1e9, end_nanos as f64 / 1e9);
    if prof {
        let mut v: Vec<(u64, usize)> = dsp::PROF.iter().enumerate().map(|(i, a)| (a.load(std::sync::atomic::Ordering::Relaxed), i)).collect();
        v.sort_unstable_by(|a, b| b.cmp(a));
        let total: u64 = v.iter().map(|x| x.0).sum();
        eprintln!("DSP steps {total}");
        sys.hw().ai.core.debug_dump();
        for (n, pc) in v.iter().take(40) {
            eprintln!("  {pc:04X} {n} ({:.1}%)", *n as f64 * 100.0 / total as f64);
        }
    }
    if let Some(p) = hprof {
        p.report();
    }
    if let Some(t) = sampler {
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let h = t.join().unwrap();
        let total: u64 = h.values().sum();
        let mut v: Vec<_> = h.into_iter().map(|(a, n)| (n, a)).collect();
        v.sort_unstable_by(|a, b| b.cmp(a));
        eprintln!("guest pc samples: {total}");
        for (n, a) in v.iter().take(40) {
            eprintln!("  {a:08X} {:5.1}%", *n as f64 * 100.0 / total as f64);
        }
    }
    if let Some(p) = wav_path {
        write_wav(&p, sys.hw().io.audio_rate.max(1), &wav);
        eprintln!("wrote {p} ({} frames)", wav.len() / 2);
    }
    let mut hits: Vec<_> = sys.interp_hits.iter().map(|(a, n)| (*n, *a)).collect();
    hits.sort_unstable_by(|a, b| b.cmp(a));
    eprintln!("interpreted block entries: {}", hits.len());
    for (n, a) in hits.iter().take(12) {
        eprintln!("  {a:08X} x{n}");
    }
}

fn write_wav(path: &str, rate: u32, s: &[i16]) {
    let mut b = Vec::with_capacity(44 + s.len() * 2);
    let data = (s.len() * 2) as u32;
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&(rate * 4).to_le_bytes());
    b.extend_from_slice(&4u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data.to_le_bytes());
    for v in s {
        b.extend_from_slice(&v.to_le_bytes());
    }
    std::fs::write(path, b).expect("write wav");
}

/// Scripted controller input, one timeline per pad.
#[derive(Default)]
pub struct InputScript {
    pub pads: [Vec<(u64, hw::PadState)>; 4],
}

impl InputScript {
    /// Set every scripted pad to what its script holds at field `n`. Pads with no script, or
    /// whose script starts later, are left alone.
    pub fn apply(&self, n: u64, pads: &mut [hw::PadState; 4]) {
        for (k, s) in self.pads.iter().enumerate() {
            if let Some((_, p)) = s.iter().rev().find(|(f, _)| *f <= n) {
                pads[k] = *p;
            }
        }
    }

    /// The last field any pad's script mentions.
    pub fn last(&self) -> Option<u64> {
        self.pads.iter().filter_map(|s| s.last().map(|x| x.0)).max()
    }
}

/// "FIELD:KEYS,..." where KEYS is "a+up" and so on. "FIELD:2/a" drives pad 2 (1-based);
/// without a prefix it is pad 1.
pub fn parse_input_script(s: &str) -> InputScript {
    let mut out = InputScript::default();
    for item in s.split(',') {
        let Some((f, keys)) = item.split_once(':') else { continue };
        let Ok(f) = f.trim().parse::<u64>() else { continue };
        let (pad, keys) = match keys.split_once('/') {
            Some((n, k)) => match n.trim().parse::<usize>() {
                Ok(n @ 1..=4) => (n - 1, k),
                _ => continue,
            },
            None => (0, keys),
        };
        let mut p = hw::PadState { connected: true, buttons: 0, stick_x: 128, stick_y: 128, c_x: 128, c_y: 128, trig_l: 0, trig_r: 0 };
        for k in keys.split('+').map(|k| k.trim().to_ascii_lowercase()) {
            match k.as_str() {
                "a" => p.buttons |= 0x0100,
                "b" => p.buttons |= 0x0200,
                "x" => p.buttons |= 0x0400,
                "y" => p.buttons |= 0x0800,
                "z" => p.buttons |= 0x0010,
                "start" => p.buttons |= 0x1000,
                "l" => {
                    p.buttons |= 0x0040;
                    p.trig_l = 255
                }
                "r" => {
                    p.buttons |= 0x0020;
                    p.trig_r = 255
                }
                "dl" => p.buttons |= 0x0001,
                "dr" => p.buttons |= 0x0002,
                "dd" => p.buttons |= 0x0004,
                "du" => p.buttons |= 0x0008,
                "up" => p.stick_y = 228,
                "down" => p.stick_y = 28,
                "left" => p.stick_x = 28,
                "right" => p.stick_x = 228,
                "cu" => p.c_y = 218,
                "cd" => p.c_y = 38,
                "cl" => p.c_x = 38,
                "cr" => p.c_x = 218,
                _ => {}
            }
        }
        out.pads[pad].push((f, p));
    }
    for s in &mut out.pads {
        s.sort_by_key(|x| x.0);
    }
    out
}

fn write_png(path: &str, w: u32, h: u32, px: &[u8]) {
    let f = std::fs::File::create(path).expect("create png");
    let mut e = png::Encoder::new(std::io::BufWriter::new(f), w, h);
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Eight);
    let mut wr = e.write_header().expect("png header");
    // Dumps are for viewing: force opaque.
    let mut px = px.to_vec();
    for a in px.iter_mut().skip(3).step_by(4) {
        *a = 255;
    }
    wr.write_image_data(&px).expect("png data");
}

fn dis(c: &mut cpu::Cpu, a: u32) -> String {
    let i = c.read32(a);
    format!("{a:08X}: {i:08X}  {}", ppc750cl::Ins::new(i).simplified())
}

/// Debug: registers, disassembly around pc and the guest call stack.
fn dump_state(sys: &mut rt::System) {
    let c = &mut sys.cpu;
    eprintln!("pc={:08X} lr={:08X} ctr={:08X} cr={:08X} msr={:08X} srr0={:08X}", c.pc, c.lr, c.ctr, c.cr, c.msr, c.spr[26]);
    for r in (0..32).step_by(4) {
        eprintln!("r{:<2} {:08X} {:08X} {:08X} {:08X}", r, c.gpr[r], c.gpr[r + 1], c.gpr[r + 2], c.gpr[r + 3]);
    }
    let pc = c.pc;
    for a in (pc.saturating_sub(0x20)..pc + 0x20).step_by(4) {
        eprintln!("{}{}", if a == pc { "> " } else { "  " }, dis(c, a));
    }
    eprintln!("call stack:");
    let mut sp = c.gpr[1];
    for _ in 0..24 {
        if sp & 0xFE00_0000 != 0x8000_0000 {
            break;
        }
        let next = c.read32(sp);
        if next == 0 || next & 0xFE00_0000 != 0x8000_0000 {
            break;
        }
        let lr = c.read32(next + 4);
        eprintln!("  {lr:08X}");
        sp = next;
    }
}

/// Headless online play (tests): run `fields` frames as host or guest, printing machine hashes.
/// FSA_NET_WAIT=N: the host waits for N players before starting. FSA_NET_NAME names this PC.
#[allow(clippy::too_many_arguments)]
fn headless_net(sys: &mut rt::System, renderer: &std::rc::Rc<std::cell::RefCell<gfx::Renderer>>, join: Option<String>, start: u32, fields: u32, hash_every: u64, script: &InputScript, base: &std::path::Path) {
    let name = std::env::var("FSA_NET_NAME").unwrap_or_else(|_| if join.is_some() { "Guest".into() } else { "Host".into() });
    let local: u8 = std::env::var("FSA_NET_LOCAL").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    let mut n = match &join {
        None => net::Net::host(sys, &name, local, net::host_key(base), start),
        Some(code) => net::Net::join(sys, &name, local, code).expect("join"),
    };
    let wait: usize = std::env::var("FSA_NET_WAIT").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    let t0 = std::time::Instant::now();
    let mut announced = false;
    loop {
        if !announced {
            if let Some(c) = n.code.lock().unwrap().clone() {
                eprintln!("invite code: {c}");
                let _ = std::fs::write("dumps/netcode.txt", &c);
                announced = true;
            }
        }
        if join.is_none() && n.session.roster().len() < wait {
            n.session.update(t0.elapsed().as_millis() as u64);
            for e in n.session.take_events() {
                if let netplay::SessionEvent::SaveState { .. } = e {
                    let d = sys.save_state_compressed();
                    n.session.provide_state(d);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
            continue;
        }
        let f = n.session.frame();
        if f >= fields {
            break;
        }
        let mut pads = [hw::PadState::default(); 4];
        script.apply(f as u64, &mut pads);
        let Some(rec) = n.step(sys, &pads) else {
            if let Some(e) = &n.ended {
                eprintln!("session ended: {e}");
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
            continue;
        };
        // The frame this record is for (a guest may just have loaded the host's game).
        let f = n.session.frame() - 1;
        if hash_every > 0 && f as u64 % hash_every == 0 {
            println!("hash {f} {:016X}", net::machine_hash(sys));
        }
        net::Net::apply(sys, &rec);
        let (xfb, w, h) = sys.run_field();
        let ram = &sys.cpu.ram[..cpu::RAM_SIZE];
        let shown = renderer.borrow_mut().end_field(ram, xfb, w, h);
        sys.hw().io.audio.clear();
        // FSA_NET_SHOT=N: save the picture every N frames to dumps/net_FFFFF.png (tests).
        if let (Some(every), Some((id, _, _))) = (std::env::var("FSA_NET_SHOT").ok().and_then(|v| v.parse::<u32>().ok()), shown) {
            if f % every == 0 {
                if let Some((tw, th, px)) = renderer.borrow_mut().read_rgba(id) {
                    write_png(&format!("dumps/net_{f:05}.png"), tw, th, &px);
                }
            }
        }
    }
    let gbas = sys.hw().si.gba_mask;
    eprintln!(
        "netplay: stopped at frame {} after {:.1} s, ping {} ms, delay {}; GBAs {:04b}, {}",
        n.session.frame(),
        t0.elapsed().as_secs_f64(),
        n.session.ping(),
        n.session.delay(),
        gbas,
        if net::in_menus(sys) { "in the menus" } else { "in the adventure" }
    );
}

/// Save-state file: "FSAF", the field number (u32 LE), then the compressed machine state.
pub fn write_state_file(sys: &mut rt::System, field: u32) -> Vec<u8> {
    let mut v = b"FSAF".to_vec();
    v.extend_from_slice(&field.to_le_bytes());
    v.extend_from_slice(&sys.save_state_compressed());
    v
}

/// Load a file made by `write_state_file`; returns its field number.
pub fn read_state_file(sys: &mut rt::System, data: &[u8]) -> Result<u32, String> {
    if data.len() < 8 || &data[..4] != b"FSAF" {
        return Err("not a save state file".into());
    }
    let field = u32::from_le_bytes(data[4..8].try_into().unwrap());
    sys.load_state_compressed(&data[8..])?;
    Ok(field)
}

/// FSA_POKE="80543304=44470000,...": write 32-bit words into RAM after boot (research only).
fn apply_pokes(sys: &mut rt::System) {
    let Ok(s) = std::env::var("FSA_POKE") else { return };
    for kv in s.split(',').filter(|x| !x.is_empty()) {
        let (a, v) = kv.split_once('=').expect("FSA_POKE addr=value");
        let a = u32::from_str_radix(a.trim(), 16).expect("hex address");
        let v = u32::from_str_radix(v.trim(), 16).expect("hex value");
        sys.cpu.write32(a, v);
        eprintln!("poke {a:08X} = {v:08X}");
    }
}
