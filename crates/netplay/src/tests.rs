//! Sessions over the simulated network, driving a toy deterministic machine in place of the game.

use super::*;
use crate::sim::{world, Endpoint, Net};

/// A deterministic "machine": its state mixes in every record.
#[derive(Clone, Default)]
struct Toy {
    state: u64,
    frame: Frame,
    /// (frame, state after running it)
    log: BTreeMap<Frame, u64>,
    mask: u8,
}

impl Toy {
    fn step(&mut self, r: &Record) {
        for p in &r.pads {
            for &b in p {
                self.state = (self.state ^ b as u64).wrapping_mul(0x100_0000_01B3);
            }
        }
        for e in &r.events {
            let Event::GbaMask(m) = e;
            self.mask = *m;
            self.state ^= 0xABCD ^ *m as u64;
        }
        self.state = self.state.rotate_left(7) ^ self.frame as u64;
        self.log.insert(self.frame, self.state);
        self.frame += 1;
    }
    fn save(&self) -> Vec<u8> {
        let mut v = self.state.to_le_bytes().to_vec();
        v.push(self.mask);
        v
    }
    fn load(&mut self, d: &[u8], frame: Frame) {
        self.state = u64::from_le_bytes(d[..8].try_into().unwrap());
        self.mask = d[8];
        self.frame = frame;
    }
}

struct Peer {
    s: Session,
    toy: Toy,
    events: Vec<SessionEvent>,
    /// Ms of the next frame (60 Hz pacing).
    next_at: u64,
    seed: u8,
}

fn cfg(name: &str, local: u8, fp: u64) -> Config {
    Config { name: name.into(), fingerprint: fp, local, neutral: [0x80; 8] }
}

fn pad_for(seed: u8, frame: Frame, k: usize) -> Pad {
    let x = (frame / 7) as u8;
    [seed, k as u8, x, x.wrapping_mul(3), seed ^ x, 0, 1, 2]
}

impl Peer {
    fn tick(&mut self, now: u64) {
        self.s.update(now);
        for e in self.s.take_events() {
            match &e {
                SessionEvent::SaveState { .. } => self.s.provide_state(self.toy.save()),
                SessionEvent::LoadState { frame, data } => self.toy.load(data, *frame),
                _ => {}
            }
            self.events.push(e);
        }
        if now < self.next_at {
            return;
        }
        let local: Vec<Pad> = (0..self.s.slots().len()).map(|k| pad_for(self.seed, self.s.frame(), k)).collect();
        self.s.local_input(&local);
        let mut ran = false;
        loop {
            if !ran || self.s.ready_ahead() > 3 {
                assert_eq!(self.toy.frame, self.s.frame());
                if self.s.frame() % HASH_EVERY == 0 && self.s.running() {
                    self.s.report_hash(self.s.frame(), self.toy.state);
                }
                match self.s.next_frame() {
                    Some(r) => {
                        self.toy.step(&r);
                        ran = true;
                        continue;
                    }
                    None => break,
                }
            }
            break;
        }
        if ran {
            self.next_at += 16 + (self.next_at % 3 == 0) as u64;
            self.next_at = self.next_at.max(now.saturating_sub(50));
        }
    }
}

struct Sim {
    net: Net,
    peers: Vec<Peer>,
}

impl Sim {
    fn new(seed: u64, latency: u64, jitter: u64, loss: f64) -> Sim {
        Sim::new_at(seed, latency, jitter, loss, 1000)
    }
    fn new_at(seed: u64, latency: u64, jitter: u64, loss: f64, start: Frame) -> Sim {
        let net = world(seed, latency, jitter, loss);
        let host = Peer { s: Session::host(Box::new(Endpoint { id: 0, net: net.clone() }), cfg("Host", 1, 7), start), toy: Toy { frame: start, ..Toy::default() }, events: Vec::new(), next_at: 0, seed: 1 };
        Sim { net, peers: vec![host] }
    }
    fn join(&mut self, name: &str, local: u8, fp: u64) -> usize {
        let id = self.peers.len() as PeerId;
        let s = Session::join(Box::new(Endpoint { id, net: self.net.clone() }), cfg(name, local, fp));
        self.net.borrow_mut().connect(0, id);
        let now = self.net.borrow().now;
        self.peers.push(Peer { s, toy: Toy::default(), events: Vec::new(), next_at: now, seed: id as u8 * 17 });
        self.peers.len() - 1
    }
    fn run(&mut self, ms: u64) {
        for _ in 0..ms {
            let now = self.net.borrow().now;
            for p in &mut self.peers {
                p.tick(now);
            }
            self.net.borrow_mut().now += 1;
        }
    }
    /// Every frame two peers both ran has the same machine state afterwards (from `from` on).
    fn agree(&self, a: usize, b: usize, from: Frame) -> usize {
        let (la, lb) = (&self.peers[a].toy.log, &self.peers[b].toy.log);
        let mut n = 0;
        for (f, s) in la.range(from..) {
            if let Some(t) = lb.get(f) {
                assert_eq!(s, t, "peers {a} and {b} differ at frame {f}");
                n += 1;
            }
        }
        n
    }
}

#[test]
fn four_players_over_a_lossy_network_stay_in_sync() {
    let mut sim = Sim::new(42, 40, 15, 0.05);
    for n in ["Red", "Blue", "Purple"] {
        sim.join(n, 1, 7);
    }
    sim.run(20_000);
    let host_frames = sim.peers[0].toy.frame - 1000;
    assert!(host_frames > 1000, "host ran only {host_frames} frames in 20 s");
    for c in 1..4 {
        let n = sim.agree(0, c, 0);
        assert!(n > 1000, "client {c} shared only {n} frames");
        assert!(sim.peers[c].events.iter().any(|e| matches!(e, SessionEvent::LoadState { .. })));
    }
    // Everyone sees four GBAs.
    assert!(sim.peers.iter().all(|p| p.toy.mask == 0b1111), "{:?}", sim.peers.iter().map(|p| p.toy.mask).collect::<Vec<_>>());
    let roster = sim.peers[2].s.roster();
    let mut names: Vec<&str> = roster.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names[0], "Host");
    names.sort();
    assert_eq!(names, ["Blue", "Host", "Purple", "Red"]);
    // No desyncs on an honest network.
    assert!(!sim.peers[0].events.iter().any(|e| matches!(e, SessionEvent::Desync { .. })));
}

#[test]
fn records_carry_each_players_own_pads() {
    let mut sim = Sim::new(3, 20, 0, 0.0);
    sim.join("Red", 2, 7);
    sim.run(5_000);
    // Frames well after the join: host pads in slot 0, the client's two in slots 1 and 2.
    let f = sim.peers[0].toy.frame - 50;
    assert!(sim.peers[1].toy.log.contains_key(&f));
    assert_eq!(sim.peers[1].s.slots(), [1, 2]);
    assert!(sim.peers.iter().all(|p| p.toy.mask == 0b111));
    sim.agree(0, 1, 0);
}

#[test]
fn late_join_and_rejoin_after_a_drop() {
    let mut sim = Sim::new(9, 30, 10, 0.02);
    sim.join("Red", 1, 7);
    sim.run(4_000);
    let blue = sim.join("Blue", 1, 7);
    sim.run(4_000);
    assert!(sim.agree(0, blue, 0) > 100);
    assert_eq!(sim.peers[blue].s.slots(), [2]);
    // Blue's connection dies: the host keeps going without them.
    sim.net.borrow_mut().disconnect(0, blue as PeerId);
    let before = sim.peers[0].toy.frame;
    sim.run(3_000);
    assert!(sim.peers[0].toy.frame - before > 150, "host stalled after a player left");
    assert!(sim.peers[0].events.iter().any(|e| matches!(e, SessionEvent::Left { name } if name == "Blue")));
    assert!(sim.peers[blue].events.contains(&SessionEvent::HostLost));
    // Blue comes back and gets the same slot.
    let again = sim.join("Blue", 1, 7);
    sim.run(4_000);
    assert_eq!(sim.peers[again].s.slots(), [2]);
    assert!(sim.agree(0, again, 0) > 100);
    sim.agree(0, 1, 0);
    // GBAs stayed plugged in throughout.
    assert_eq!(sim.peers[0].toy.mask, 0b111);
}

#[test]
fn a_desynced_client_is_detected_and_resynced() {
    let mut sim = Sim::new(5, 25, 5, 0.01);
    sim.join("Red", 1, 7);
    sim.run(4_000);
    // Corrupt the client's machine (as a non-deterministic bug would).
    sim.peers[1].toy.state ^= 1;
    let bad_from = sim.peers[1].toy.frame;
    sim.run(6_000);
    assert!(sim.peers[0].events.iter().any(|e| matches!(e, SessionEvent::Desync { .. })), "desync not detected");
    let loads = sim.peers[1].events.iter().filter(|e| matches!(e, SessionEvent::LoadState { .. })).count();
    assert_eq!(loads, 2, "expected the join state and one resync");
    // In sync again by the end.
    let resync = sim.peers[1].events.iter().rev().find_map(|e| match e { SessionEvent::LoadState { frame, .. } => Some(*frame), _ => None }).unwrap();
    assert!(resync > bad_from && resync < bad_from + 2 * HASH_EVERY + 100, "resync at {resync}, corrupted at {bad_from}");
    assert!(sim.agree(0, 1, resync) > 100);
}

#[test]
fn mismatched_builds_and_full_games_are_refused() {
    let mut sim = Sim::new(1, 10, 0, 0.0);
    let bad = sim.join("Old", 1, 8);
    sim.run(500);
    assert!(matches!(&sim.peers[bad].events[..], [SessionEvent::Rejected(r)] if r.contains("differs")));
    assert!(!sim.peers[bad].s.running());
    sim.join("A", 2, 7);
    let c = sim.join("B", 2, 7);
    sim.run(2_000);
    assert!(sim.peers[c].events.iter().any(|e| matches!(e, SessionEvent::Rejected(r) if r.contains("full"))));
    assert_eq!(sim.peers[0].s.roster().len(), 3);
}

#[test]
fn high_latency_raises_the_input_delay() {
    let mut sim = Sim::new(11, 120, 20, 0.0);
    sim.join("Far", 1, 7);
    sim.run(10_000);
    let d = sim.peers[1].s.delay();
    assert!((14..=20).contains(&d), "delay {d} for a 240 ms round trip");
    // The host still runs near full speed once the delay settled.
    let f0 = sim.peers[0].toy.frame;
    sim.run(5_000);
    let ran = sim.peers[0].toy.frame - f0;
    assert!(ran > 270, "host ran {ran} frames in 5 s at 240 ms round trip");
    sim.agree(0, 1, 0);
}

#[test]
fn many_seeds_rough_networks() {
    for seed in 0..24u64 {
        let latency = 5 + seed * 7 % 90;
        let mut sim = Sim::new(seed, latency, seed % 40, (seed % 5) as f64 * 0.03);
        sim.join("A", 1 + (seed % 2) as u8, 7);
        sim.run(1_500 + seed * 100);
        sim.join("B", 1, 7);
        sim.run(8_000);
        let host = sim.peers[0].toy.frame - 1000;
        assert!(host > 300, "seed {seed}: host ran {host} frames");
        for c in 1..sim.peers.len() {
            assert!(sim.agree(0, c, 0) > 100, "seed {seed}: client {c} barely ran");
        }
        assert!(!sim.peers[0].events.iter().any(|e| matches!(e, SessionEvent::Desync { .. })), "seed {seed}: false desync");
    }
}

#[test]
fn a_session_can_start_at_frame_zero() {
    let mut sim = Sim::new_at(4, 20, 5, 0.02, 0);
    sim.join("Red", 1, 7);
    sim.run(3_000);
    assert!(sim.agree(0, 1, 0) > 100, "client ran {} frames", sim.peers[1].toy.log.len());
}

#[test]
fn new_players_wait_until_the_game_can_take_them() {
    let mut sim = Sim::new(11, 25, 5, 0.01);
    // Mid-level: the host's game can't take a change of players.
    sim.peers[0].s.set_players_open(false);
    sim.join("Red", 1, 7);
    sim.run(4_000);
    // Red plays along (watching) but no GBA was plugged in anywhere.
    assert!(sim.agree(0, 1, 0) > 100);
    assert!(sim.peers.iter().all(|p| p.toy.mask == 0), "{:?}", sim.peers.iter().map(|p| p.toy.mask).collect::<Vec<_>>());
    assert!(sim.peers[0].s.players_waiting());
    // Back at the title screen: both PCs get the change on the same frame.
    sim.peers[0].s.set_players_open(true);
    sim.run(2_000);
    assert!(sim.peers.iter().all(|p| p.toy.mask == 0b11));
    assert!(!sim.peers[0].s.players_waiting());
    assert!(sim.agree(0, 1, 0) > 100);
}

#[test]
fn a_slow_download_of_the_game_is_waited_for() {
    let mut sim = Sim::new(13, 40, 10, 0.02);
    // The game takes 30 s to arrive (a relay), far past the 8 s for a stuck player.
    sim.net.borrow_mut().state_delay = 30_000;
    let red = sim.join("Red", 1, 7);
    sim.run(10_000);
    assert_eq!(sim.peers[0].s.sending_to(), ["Red"]);
    sim.run(30_000);
    assert!(sim.peers[0].s.sending_to().is_empty());
    assert!(!sim.peers[0].events.iter().any(|e| matches!(e, SessionEvent::Left { .. })), "Red was dropped while downloading");
    assert!(sim.agree(0, red, 0) > 100);
}
