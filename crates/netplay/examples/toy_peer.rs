//! A netplay peer over the real network with a toy machine in place of the game (no disc needed):
//! checks that two computers on different networks connect and stay in step.
//!
//!   cargo run --release -p netplay --features online --example toy_peer -- --host [--frames N] [--wait 2]
//!   cargo run --release -p netplay --features online --example toy_peer -- --join CODE [--frames N]
//!
//! Prints `hash FRAME VALUE` every 120 frames: compare the two outputs. The joiner gets a 7 MB
//! state, like the game's, so a slow relay shows up as it would in play.

use netplay::online::Online;
use netplay::{Config, Session, SessionEvent, HASH_EVERY};
use std::time::{Duration, Instant};

const STATE_BYTES: usize = 7 << 20;

/// Bytes that don't compress, from a seed (the joiner checks every one).
fn filler(seed: u64) -> Vec<u8> {
    let mut x = seed | 1;
    (0..STATE_BYTES)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

fn main() {
    let mut args = std::env::args().skip(1);
    let (mut join, mut frames, mut wait, mut name) = (None, 3600u32, 2usize, String::from("peer"));
    while let Some(a) = args.next() {
        match a.as_str() {
            "--host" => {}
            "--join" => join = args.next(),
            "--frames" => frames = args.next().and_then(|v| v.parse().ok()).expect("--frames N"),
            "--wait" => wait = args.next().and_then(|v| v.parse().ok()).expect("--wait N"),
            "--name" => name = args.next().expect("--name NAME"),
            other => panic!("unknown argument {other}"),
        }
    }
    let cfg = Config { name: name.clone(), fingerprint: 0x70F, local: 1, neutral: [0; 8] };
    let (net, status, code) = match &join {
        None => {
            let o = Online::host(netplay::online::new_key());
            let (s, c) = (o.status.clone(), o.code.clone());
            (o, s, c)
        }
        Some(c) => {
            let o = Online::join(c).expect("bad invite code");
            let s = o.status.clone();
            (o, s, Default::default())
        }
    };
    let host = join.is_none();
    let mut s = if host { Session::host(Box::new(net), cfg, 0) } else { Session::join(Box::new(net), cfg) };
    let t0 = Instant::now();
    let mut st: u64 = 0;
    let mut announced = false;
    let mut last_status = String::new();
    let mut joined_at = None;
    let mut seed = 0u8;
    for b in name.bytes() {
        seed = seed.wrapping_mul(31).wrapping_add(b);
    }
    loop {
        let now = t0.elapsed().as_millis() as u64;
        if t0.elapsed() > Duration::from_secs(1800) {
            eprintln!("gave up after 30 minutes");
            std::process::exit(2);
        }
        let stat = status.lock().unwrap().clone();
        if stat != last_status {
            eprintln!("[{:.1}s] {stat}", t0.elapsed().as_secs_f64());
            last_status = stat;
        }
        if !announced {
            if let Some(c) = code.lock().unwrap().clone() {
                println!("invite code: {c}");
                announced = true;
            }
        }
        s.update(now);
        for e in s.take_events() {
            match e {
                SessionEvent::SaveState { frame } => {
                    let mut d = st.to_le_bytes().to_vec();
                    d.extend(filler(st ^ frame as u64));
                    s.provide_state(d);
                }
                SessionEvent::LoadState { frame, data } => {
                    st = u64::from_le_bytes(data[..8].try_into().unwrap());
                    assert!(data[8..] == filler(st ^ frame as u64)[..], "the state arrived damaged");
                    eprintln!("[{:.1}s] got the host's state ({} KB) for frame {frame}", t0.elapsed().as_secs_f64(), data.len() / 1024);
                    joined_at = Some(t0.elapsed());
                }
                SessionEvent::HostLost => {
                    eprintln!("host left");
                    break_out(&s, st, t0);
                }
                other => eprintln!("[{:.1}s] {other:?}", t0.elapsed().as_secs_f64()),
            }
        }
        if host && s.roster().len() < wait {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        if s.frame() >= frames {
            break;
        }
        let f = s.frame();
        let pad = [seed, (f / 15) as u8, (f / 7) as u8 ^ seed, 0x80, 0x80, 0x80, 0, 0];
        s.local_input(&[pad]);
        let mut ran = 0;
        while s.running() {
            let f = s.frame();
            if f % HASH_EVERY == 0 {
                s.report_hash(f, st);
            }
            let Some(r) = s.next_frame() else { break };
            if f % HASH_EVERY == 0 {
                println!("hash {f} {st:016X}");
            }
            for p in &r.pads {
                for &b in p {
                    st = (st ^ b as u64).wrapping_mul(0x100_0000_01B3);
                }
            }
            st = st.rotate_left(5) ^ f as u64;
            ran += 1;
            if ran >= 3 || s.ready_ahead() <= 2 {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    if let Some(t) = joined_at {
        eprintln!("joined {:.1} s after starting", t.as_secs_f64());
    }
    break_out(&s, st, t0);
}

fn break_out(s: &Session, st: u64, t0: Instant) -> ! {
    eprintln!("done: frame {}, state {st:016X}, {:.1} s, ping {} ms, delay {}", s.frame(), t0.elapsed().as_secs_f64(), s.ping(), s.delay());
    std::process::exit(0)
}
