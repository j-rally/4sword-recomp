//! Online play: delay-based lockstep with one host.
//!
//! Every PC runs the whole game; only controller input travels. Each field ("frame") the game
//! runs needs a [`Record`]: the four pads and any events (a GBA plugged in, ...), the same on every
//! PC. The host builds records from its own pads and the inputs clients send it, and sends them
//! to everyone; nobody runs frame N before having record N, so all machines stay identical.
//!
//! * Joining: the host sends its machine (a save state) for the frame the joiner starts at,
//!   then records from there. Players can drop in at any time, as a new GBA.
//! * Input delay: each PC sends its pads for a frame a few frames ahead of the one it runs, so
//!   they reach the host in time. Clients pick their delay from the round trip time.
//! * Desyncs: clients send a hash of their machine now and then; on a mismatch the host sends
//!   that client its state again.
//! * Loss: inputs and records travel unreliably, each packet repeating everything the other
//!   side has not acknowledged yet. States and control messages travel reliably.
//!
//! The session knows nothing of the game: the app runs frames, makes and loads states and hashes.

#[cfg(feature = "online")]
pub mod online;
pub mod sim;
pub mod wire;

use std::collections::{BTreeMap, HashMap};
use wire::{Msg, PlayerInfo};

pub type Frame = u32;
/// One controller's state for a frame (the app's encoding).
pub type Pad = [u8; 8];
pub type PeerId = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Ports with a Game Boy Advance (bit per port).
    GbaMask(u8),
}

/// Everything a frame needs, identical on every PC.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Record {
    pub pads: [Pad; 4],
    pub events: Vec<Event>,
}

pub enum NetEvent {
    Connected(PeerId),
    Disconnected(PeerId),
    Message(PeerId, Vec<u8>),
}

/// A connection to peers: reliable ordered messages and unreliable datagrams.
pub trait Transport {
    fn send(&mut self, to: PeerId, reliable: bool, data: Vec<u8>);
    fn poll(&mut self) -> Vec<NetEvent>;
    /// Close the connection to a peer.
    fn drop_peer(&mut self, _p: PeerId) {}
}

#[derive(Clone, Debug, PartialEq)]
pub enum SessionEvent {
    Joined { name: String, slots: Vec<u8> },
    Left { name: String },
    /// Client: the host refused us.
    Rejected(String),
    /// Client: the connection to the host is gone.
    HostLost,
    /// Host: make a save state of the machine now (start of `frame`) and pass it to
    /// `provide_state` before running another frame.
    SaveState { frame: Frame },
    /// Client: load this state; the next frame to run is `frame`.
    LoadState { frame: Frame, data: Vec<u8> },
    /// Host: a client's machine differed (it is being sent a fresh state).
    Desync { frame: Frame, name: String },
}

#[derive(Clone)]
pub struct Config {
    pub name: String,
    /// Identifies the game build: peers must match.
    pub fingerprint: u64,
    /// Players on this PC.
    pub local: u8,
    /// A pad with nothing pressed.
    pub neutral: Pad,
}

/// Frames between hashes of the machine (desync checks).
pub const HASH_EVERY: Frame = 120;
const MAX_PER_PACKET: usize = 24;
const RESEND_MS: u64 = 25;
const PING_MS: u64 = 500;
/// Give up on a client whose input has been missing this long (ms).
const STALL_KICK_MS: u64 = 8000;
/// A joiner still receiving the game (slow through a relay) is given this long.
const LOAD_KICK_MS: u64 = 300_000;

#[derive(Clone, Debug, PartialEq)]
enum Owner {
    Free,
    Host,
    Peer(PeerId),
    /// Its player left; kept for them to rejoin under the same name.
    Away,
}

struct Peer {
    name: String,
    slots: Vec<u8>,
    welcomed: bool,
    needs_state: bool,
    /// The first record the peer lacks.
    need: Frame,
    /// The first record not sent to it yet.
    sent_to: Frame,
    last_send: u64,
    rtt: u64,
    hashes: BTreeMap<Frame, u64>,
    /// When the game was sent to it, until it says it arrived.
    loading_since: Option<u64>,
}

enum Role {
    Host {
        owner: [Owner; 4],
        names: [String; 4],
        slot_start: [Frame; 4],
        inputs: [BTreeMap<Frame, Pad>; 4],
        peers: HashMap<PeerId, Peer>,
        records: BTreeMap<Frame, Record>,
        pending_events: Vec<Event>,
        /// The GBA ports the machines have (at the start: the host's players', as the app set up).
        mask: u8,
        /// Whether the game can take a change of players now (the app says; e.g. only in menus).
        players_open: bool,
        my_hashes: BTreeMap<Frame, u64>,
        /// When the host started waiting for the current frame.
        stall_since: Option<u64>,
    },
    Client {
        host: Option<PeerId>,
        running: bool,
        ended: bool,
        records: BTreeMap<Frame, Record>,
        /// My pads not yet acknowledged by the host.
        mine: BTreeMap<Frame, Vec<Pad>>,
        /// The first of my frames whose pads the host lacks.
        host_need: Frame,
        last_send: u64,
        dirty: bool,
        rtt: u64,
        roster: Vec<PlayerInfo>,
    },
}

pub struct Session {
    cfg: Config,
    net: Box<dyn Transport>,
    role: Role,
    /// Next frame to run.
    frame: Frame,
    /// Slots this PC plays.
    slots: Vec<u8>,
    /// Frames between reading the pads and running them.
    delay: Frame,
    /// Next frame to submit local pads for.
    submit_next: Frame,
    events: Vec<SessionEvent>,
    now: u64,
    last_ping: u64,
    /// The last frame a hash was reported for (each frame's hash counts once).
    hashed: Option<Frame>,
}

fn mask_of(owner: &[Owner; 4]) -> u8 {
    let used: Vec<usize> = (0..4).filter(|&s| owner[s] != Owner::Free).collect();
    // One player alone plays with a controller, not a GBA.
    if used.len() < 2 {
        0
    } else {
        used.iter().fold(0, |m, &s| m | 1 << s)
    }
}

impl Session {
    /// Host a session whose next frame is `frame`. The host's players take the first slots.
    pub fn host(net: Box<dyn Transport>, cfg: Config, frame: Frame) -> Session {
        let n = cfg.local.clamp(1, 4) as usize;
        let mut owner = [Owner::Free, Owner::Free, Owner::Free, Owner::Free];
        let mut names: [String; 4] = Default::default();
        for s in 0..n {
            owner[s] = Owner::Host;
            names[s] = if n == 1 { cfg.name.clone() } else { format!("{} {}", cfg.name, s + 1) };
        }
        let delay = 2;
        let mask = mask_of(&owner);
        Session {
            role: Role::Host {
                owner,
                names,
                slot_start: [frame + delay; 4],
                inputs: Default::default(),
                peers: HashMap::new(),
                records: BTreeMap::new(),
                pending_events: Vec::new(),
                mask,
                players_open: true,
                my_hashes: BTreeMap::new(),
                stall_since: None,
            },
            net,
            frame,
            slots: (0..n as u8).collect(),
            delay,
            submit_next: frame + delay,
            events: Vec::new(),
            now: 0,
            last_ping: 0,
            hashed: None,
            cfg,
        }
    }

    /// Join a host; `net` connects to it (its first `Connected` event is the host).
    pub fn join(net: Box<dyn Transport>, cfg: Config) -> Session {
        Session {
            role: Role::Client {
                host: None,
                running: false,
                ended: false,
                records: BTreeMap::new(),
                mine: BTreeMap::new(),
                host_need: 0,
                last_send: 0,
                dirty: false,
                rtt: 100,
                roster: Vec::new(),
            },
            net,
            frame: 0,
            slots: Vec::new(),
            delay: 6,
            submit_next: 0,
            events: Vec::new(),
            now: 0,
            last_ping: 0,
            hashed: None,
            cfg,
        }
    }

    pub fn is_host(&self) -> bool {
        matches!(self.role, Role::Host { .. })
    }
    /// Next frame to run.
    pub fn frame(&self) -> Frame {
        self.frame
    }
    /// Slots (players / ports) this PC plays, in local controller order.
    pub fn slots(&self) -> &[u8] {
        &self.slots
    }
    pub fn delay(&self) -> Frame {
        self.delay
    }
    /// Client: playing (has the host's machine and is receiving records).
    pub fn running(&self) -> bool {
        match &self.role {
            Role::Host { .. } => true,
            Role::Client { running, ended, .. } => *running && !*ended,
        }
    }
    pub fn ended(&self) -> bool {
        matches!(&self.role, Role::Client { ended: true, .. })
    }
    /// Round trip to the host (client) or the worst client (host), in ms.
    pub fn ping(&self) -> u64 {
        match &self.role {
            Role::Host { peers, .. } => peers.values().map(|p| p.rtt).max().unwrap_or(0),
            Role::Client { rtt, .. } => *rtt,
        }
    }
    /// Who plays which slot.
    pub fn roster(&self) -> Vec<PlayerInfo> {
        match &self.role {
            Role::Host { owner, names, .. } => (0..4)
                .filter(|&s| owner[s] != Owner::Free)
                .map(|s| PlayerInfo { slot: s as u8, name: names[s].clone(), online: owner[s] != Owner::Away })
                .collect(),
            Role::Client { roster, .. } => roster.clone(),
        }
    }
    /// Records ready to run beyond the current frame (clients use it to catch up).
    pub fn ready_ahead(&self) -> u32 {
        match &self.role {
            Role::Host { .. } => 0,
            Role::Client { records, .. } => {
                let mut n = 0;
                while records.contains_key(&(self.frame + n)) {
                    n += 1;
                }
                n
            }
        }
    }
    /// Names of the players whose input the host is waiting for (empty when not stalled).
    pub fn waiting_for(&self) -> Vec<String> {
        let Role::Host { owner, names, slot_start, inputs, .. } = &self.role else { return Vec::new() };
        (0..4)
            .filter(|&s| matches!(owner[s], Owner::Peer(_)) && self.frame >= slot_start[s] && !inputs[s].contains_key(&self.frame))
            .map(|s| names[s].clone())
            .collect()
    }

    /// Host: players still receiving the game.
    pub fn sending_to(&self) -> Vec<String> {
        match &self.role {
            Role::Host { peers, .. } => peers.values().filter(|p| p.loading_since.is_some()).map(|p| p.name.clone()).collect(),
            Role::Client { .. } => Vec::new(),
        }
    }

    pub fn take_events(&mut self) -> Vec<SessionEvent> {
        std::mem::take(&mut self.events)
    }

    fn send(&mut self, to: PeerId, reliable: bool, m: &Msg) {
        self.net.send(to, reliable, m.encode());
    }

    /// Exchange messages; call between frames. `now` is a millisecond clock.
    pub fn update(&mut self, now: u64) {
        self.now = now;
        for ev in self.net.poll() {
            match ev {
                NetEvent::Connected(p) => self.on_connect(p),
                NetEvent::Disconnected(p) => self.on_disconnect(p),
                NetEvent::Message(p, b) => match Msg::decode(&b) {
                    Some(m) => self.on_msg(p, m),
                    None => eprintln!("[net] bad message from {p}"),
                },
            }
        }
        if now >= self.last_ping + PING_MS {
            self.last_ping = now;
            let to: Vec<PeerId> = match &self.role {
                Role::Host { peers, .. } => peers.keys().copied().collect(),
                Role::Client { host, .. } => host.iter().copied().collect(),
            };
            for p in to {
                self.send(p, false, &Msg::Ping { t: now });
            }
        }
        self.flush();
        if self.is_host() {
            self.kick_stalled();
        }
    }

    fn on_connect(&mut self, p: PeerId) {
        match &mut self.role {
            Role::Host { peers, .. } => {
                peers.insert(p, Peer { name: String::new(), slots: Vec::new(), welcomed: false, needs_state: false, need: 0, sent_to: 0, last_send: 0, rtt: 100, hashes: BTreeMap::new(), loading_since: None });
            }
            Role::Client { host, .. } => {
                *host = Some(p);
                let m = Msg::Hello { proto: wire::PROTOCOL, fingerprint: self.cfg.fingerprint, name: self.cfg.name.clone(), local: self.cfg.local };
                self.send(p, true, &m);
            }
        }
    }

    fn on_disconnect(&mut self, p: PeerId) {
        match &mut self.role {
            Role::Host { owner, peers, .. } => {
                let Some(peer) = peers.remove(&p) else { return };
                // The GBAs stay plugged in (the game would stop otherwise); their pads go idle.
                for &s in &peer.slots {
                    owner[s as usize] = Owner::Away;
                }
                if !peer.slots.is_empty() {
                    self.events.push(SessionEvent::Left { name: peer.name.clone() });
                    self.send_roster();
                }
            }
            Role::Client { host, ended, .. } => {
                if *host == Some(p) && !*ended {
                    *ended = true;
                    self.events.push(SessionEvent::HostLost);
                }
            }
        }
    }

    fn send_roster(&mut self) {
        let players = self.roster();
        let to: Vec<PeerId> = match &self.role {
            Role::Host { peers, .. } => peers.iter().filter(|(_, p)| p.welcomed).map(|(k, _)| *k).collect(),
            _ => return,
        };
        for p in to {
            self.send(p, true, &Msg::Roster { players: players.clone() });
        }
    }

    fn on_msg(&mut self, p: PeerId, m: Msg) {
        match m {
            Msg::Ping { t } => self.send(p, false, &Msg::Pong { t }),
            Msg::Pong { t } => {
                let rtt = self.now.saturating_sub(t);
                match &mut self.role {
                    Role::Host { peers, .. } => {
                        if let Some(peer) = peers.get_mut(&p) {
                            peer.rtt = (peer.rtt * 3 + rtt) / 4;
                        }
                    }
                    Role::Client { rtt: r, .. } => *r = (*r * 3 + rtt) / 4,
                }
                self.adapt_delay();
            }
            _ if self.is_host() => self.host_msg(p, m),
            _ => self.client_msg(m),
        }
    }

    /// Clients: pick the input delay from the round trip (pads must reach the host before it
    /// runs their frame).
    fn adapt_delay(&mut self) {
        let Role::Client { rtt, .. } = &self.role else { return };
        let want = ((*rtt + 20) * 60 / 1000 + 2).clamp(2, 20) as Frame;
        // Grow at once; shrink only when clearly too big (each change costs a stall or a skip).
        if want > self.delay || want + 2 < self.delay {
            self.delay = want;
        }
    }

    fn host_msg(&mut self, p: PeerId, m: Msg) {
        let frame = self.frame;
        let Role::Host { owner, names, slot_start, inputs, peers, my_hashes, .. } = &mut self.role else { return };
        match m {
            Msg::Hello { proto, fingerprint, name, local } => {
                let reject = if proto != wire::PROTOCOL {
                    Some("Your game is a different version from the host's: everyone needs the same copy of the program (ask the host to send it).".to_string())
                } else if fingerprint != self.cfg.fingerprint {
                    Some("Your game build differs from the host's: everyone needs the same build and disc.".to_string())
                } else {
                    None
                };
                if let Some(reason) = reject {
                    self.net.send(p, true, Msg::Reject { reason }.encode());
                    return;
                }
                let Some(peer) = peers.get_mut(&p) else { return };
                let local = local.clamp(1, 4) as usize;
                // Rejoin: the slots kept for this name; otherwise free ones.
                let mut slots: Vec<u8> = (0..4).filter(|&s| owner[s] == Owner::Away && names[s].starts_with(&name)).map(|s| s as u8).collect();
                slots.truncate(local);
                for s in 0..4u8 {
                    if slots.len() < local && owner[s as usize] == Owner::Free {
                        slots.push(s);
                    }
                }
                if slots.len() < local {
                    let reason = format!("The game is full ({} of 4 players).", (0..4).filter(|&s| owner[s] != Owner::Free).count());
                    self.net.send(p, true, Msg::Reject { reason }.encode());
                    return;
                }
                slots.sort();
                // Their pads count from a little after now: the state they load is for `frame`.
                let start = frame + 8;
                for (k, &s) in slots.iter().enumerate() {
                    owner[s as usize] = Owner::Peer(p);
                    names[s as usize] = if local == 1 { name.clone() } else { format!("{name} {}", k + 1) };
                    slot_start[s as usize] = start;
                    inputs[s as usize].clear();
                }
                peer.name = name.clone();
                peer.slots = slots.clone();
                peer.needs_state = true;
                self.events.push(SessionEvent::Joined { name, slots });
                self.events.push(SessionEvent::SaveState { frame });
            }
            Msg::Inputs { ack, first, pads } => {
                let Some(peer) = peers.get_mut(&p) else { return };
                if !peer.welcomed {
                    return;
                }
                peer.need = peer.need.max(ack);
                for (i, f) in pads.iter().enumerate() {
                    let fr = first + i as Frame;
                    for (k, &s) in peer.slots.iter().enumerate() {
                        let s = s as usize;
                        if fr >= frame && fr >= slot_start[s] {
                            if let Some(pad) = f.get(k) {
                                inputs[s].entry(fr).or_insert(*pad);
                            }
                        }
                    }
                }
            }
            Msg::Hash { frame: f, hash } => {
                let Some(peer) = peers.get_mut(&p) else { return };
                match my_hashes.get(&f) {
                    Some(&mine) if mine != hash => {
                        let name = peer.name.clone();
                        eprintln!("[net] desync with {name} at frame {f}: sending them the game again");
                        peer.needs_state = true;
                        self.events.push(SessionEvent::Desync { frame: f, name });
                        self.events.push(SessionEvent::SaveState { frame });
                    }
                    Some(_) => {}
                    None => {
                        peer.hashes.insert(f, hash);
                    }
                }
            }
            Msg::Bye => {
                self.on_disconnect(p);
            }
            Msg::Loaded { .. } => {
                if let Some(peer) = peers.get_mut(&p) {
                    peer.loading_since = None;
                }
                // Their input starts now: the stall clock starts again.
                if let Role::Host { stall_since: Some(t), .. } = &mut self.role {
                    *t = self.now;
                }
            }
            _ => {}
        }
    }

    fn client_msg(&mut self, m: Msg) {
        let Role::Client { running, ended, records, mine, host_need, roster, dirty, .. } = &mut self.role else { return };
        match m {
            Msg::Welcome { slots, start } => {
                self.slots = slots;
                self.submit_next = start;
                mine.clear();
            }
            Msg::State { frame, data } => {
                self.frame = frame;
                records.retain(|&f, _| f >= frame);
                *running = true;
                self.events.push(SessionEvent::LoadState { frame, data });
                if let Role::Client { host: Some(h), .. } = self.role {
                    self.send(h, true, &Msg::Loaded { frame });
                }
            }
            Msg::Reject { reason } => {
                *ended = true;
                self.events.push(SessionEvent::Rejected(reason));
            }
            Msg::Records { ack, first, recs } => {
                *host_need = (*host_need).max(ack);
                mine.retain(|&f, _| f >= ack);
                for (i, r) in recs.into_iter().enumerate() {
                    let f = first + i as Frame;
                    if f >= self.frame {
                        records.entry(f).or_insert(r);
                    }
                }
                *dirty = true;
            }
            Msg::Roster { players } => *roster = players,
            Msg::Bye => {
                *ended = true;
                self.events.push(SessionEvent::HostLost);
            }
            _ => {}
        }
    }

    /// Host: the state asked for by `SaveState` (the machine at the start of the current frame).
    pub fn provide_state(&mut self, data: Vec<u8>) {
        let frame = self.frame;
        let now = self.now;
        let Role::Host { peers, slot_start, .. } = &mut self.role else { return };
        let mut to = Vec::new();
        for (&p, peer) in peers.iter_mut() {
            if peer.needs_state {
                peer.needs_state = false;
                peer.need = frame;
                peer.sent_to = frame;
                peer.hashes.clear();
                peer.loading_since = Some(now);
                let start = peer.slots.first().map(|&s| slot_start[s as usize]).unwrap_or(frame);
                to.push((p, !peer.welcomed, peer.slots.clone(), start));
                peer.welcomed = true;
            }
        }
        for (p, welcome, slots, start) in to {
            if welcome {
                self.send(p, true, &Msg::Welcome { slots, start });
            }
            self.send(p, true, &Msg::State { frame, data: data.clone() });
        }
        self.send_roster();
    }

    /// The pads of this PC's players (in `slots()` order) as of now: they count for a frame a
    /// little ahead (the input delay).
    pub fn local_input(&mut self, pads: &[Pad]) {
        if !self.running() {
            return;
        }
        let target = self.frame + self.delay;
        let neutral = self.cfg.neutral;
        while self.submit_next <= target {
            let f = self.submit_next;
            let v: Vec<Pad> = (0..self.slots.len()).map(|k| pads.get(k).copied().unwrap_or(neutral)).collect();
            match &mut self.role {
                Role::Host { inputs, slot_start, .. } => {
                    for (k, &s) in self.slots.iter().enumerate() {
                        if f >= slot_start[s as usize] {
                            inputs[s as usize].insert(f, v[k]);
                        }
                    }
                }
                Role::Client { mine, dirty, .. } => {
                    mine.insert(f, v);
                    *dirty = true;
                }
            }
            self.submit_next += 1;
        }
    }

    /// Host: whether the game can take a change of players now (the game's menus can; the middle of
    /// a level can't). Players who joined wait until it can. Decided on the host's machine, so every
    /// PC gets the change on the same frame.
    pub fn set_players_open(&mut self, open: bool) {
        if let Role::Host { players_open, .. } = &mut self.role {
            *players_open = open;
        }
    }

    /// Host: someone joined but the game can't take them yet.
    pub fn players_waiting(&self) -> bool {
        match &self.role {
            Role::Host { owner, mask, .. } => mask_of(owner) != *mask,
            Role::Client { .. } => false,
        }
    }

    /// The record for the current frame if it is ready; the caller runs the frame with it.
    pub fn next_frame(&mut self) -> Option<Record> {
        let frame = self.frame;
        let neutral = self.cfg.neutral;
        let now = self.now;
        let rec = match &mut self.role {
            Role::Host { owner, slot_start, inputs, records, pending_events, stall_since, mask, players_open, .. } => {
                let mut r = Record { pads: [neutral; 4], events: Vec::new() };
                // A change of players (GBA ports) only when the game can take it.
                let m2 = mask_of(owner);
                if *players_open && m2 != *mask {
                    *mask = m2;
                    pending_events.push(Event::GbaMask(m2));
                }
                for s in 0..4 {
                    let needed = matches!(owner[s], Owner::Host | Owner::Peer(_)) && frame >= slot_start[s];
                    if needed {
                        match inputs[s].get(&frame) {
                            Some(p) => r.pads[s] = *p,
                            None => {
                                stall_since.get_or_insert(now);
                                return None;
                            }
                        }
                    }
                }
                *stall_since = None;
                r.events = std::mem::take(pending_events);
                for i in inputs.iter_mut() {
                    i.retain(|&f, _| f > frame);
                }
                records.insert(frame, r.clone());
                r
            }
            Role::Client { running, ended, records, .. } => {
                if !*running || *ended {
                    return None;
                }
                records.remove(&frame)?
            }
        };
        self.frame += 1;
        Some(rec)
    }

    /// The hash of the machine at the start of `frame` (call when `frame % HASH_EVERY == 0`).
    pub fn report_hash(&mut self, frame: Frame, hash: u64) {
        if self.hashed == Some(frame) {
            return;
        }
        self.hashed = Some(frame);
        match &mut self.role {
            Role::Host { my_hashes, peers, .. } => {
                my_hashes.insert(frame, hash);
                while my_hashes.len() > 16 {
                    let k = *my_hashes.keys().next().unwrap();
                    my_hashes.remove(&k);
                }
                let mut bad = Vec::new();
                for peer in peers.values_mut() {
                    if let Some(h) = peer.hashes.remove(&frame) {
                        if h != hash {
                            peer.needs_state = true;
                            bad.push(peer.name.clone());
                        }
                    }
                    peer.hashes.retain(|&f, _| f > frame);
                }
                for name in bad {
                    eprintln!("[net] desync with {name} at frame {frame}: sending them the game again");
                    self.events.push(SessionEvent::Desync { frame, name });
                    self.events.push(SessionEvent::SaveState { frame: self.frame });
                }
            }
            Role::Client { host: Some(h), running: true, .. } => {
                let h = *h;
                self.send(h, true, &Msg::Hash { frame, hash });
            }
            _ => {}
        }
    }

    /// Send records (host) or inputs (client) the other side lacks.
    fn flush(&mut self) {
        let now = self.now;
        let mut out = Vec::new();
        match &mut self.role {
            Role::Host { peers, records, slot_start, inputs, .. } => {
                for (&p, peer) in peers.iter_mut() {
                    if !peer.welcomed || peer.needs_state {
                        continue;
                    }
                    let fresh = peer.sent_to < self.frame;
                    if !(fresh || (peer.need < self.frame && now >= peer.last_send + RESEND_MS) || now >= peer.last_send + 100) {
                        continue;
                    }
                    let first = peer.need;
                    let recs: Vec<Record> = records.range(first..).take(MAX_PER_PACKET).map(|(_, r)| r.clone()).collect();
                    // The first frame for which the host lacks some of this peer's pads.
                    let mut ack = Frame::MAX;
                    for &s in &peer.slots {
                        let s = s as usize;
                        let mut f = self.frame.max(slot_start[s]);
                        while inputs[s].contains_key(&f) {
                            f += 1;
                        }
                        ack = ack.min(f);
                    }
                    if ack == Frame::MAX {
                        ack = self.frame;
                    }
                    peer.sent_to = peer.sent_to.max(first + recs.len() as Frame);
                    peer.last_send = now;
                    out.push((p, Msg::Records { ack, first, recs }));
                }
                // Forget records every peer has.
                let low = peers.values().filter(|p| p.welcomed).map(|p| p.need).min().unwrap_or(self.frame);
                records.retain(|&f, _| f >= low.min(self.frame));
            }
            Role::Client { host: Some(h), running: true, ended: false, records, mine, host_need, last_send, dirty, .. } => {
                let due = *dirty || now >= *last_send + if mine.is_empty() { 100 } else { RESEND_MS };
                if !due {
                    return;
                }
                // The first record I lack.
                let mut ack = self.frame;
                while records.contains_key(&ack) {
                    ack += 1;
                }
                let first = mine.keys().next().copied().unwrap_or(*host_need);
                let pads: Vec<Vec<Pad>> = mine.range(first..).take(MAX_PER_PACKET).map(|(_, v)| v.clone()).collect();
                *dirty = false;
                *last_send = now;
                out.push((*h, Msg::Inputs { ack, first, pads }));
            }
            _ => {}
        }
        for (p, m) in out {
            self.send(p, false, &m);
        }
    }

    /// Host: drop a client whose input has been missing for a long time (their players go idle
    /// and can rejoin).
    fn kick_stalled(&mut self) {
        let Role::Host { stall_since: Some(t), owner, slot_start, inputs, peers, .. } = &self.role else { return };
        if self.now < t + STALL_KICK_MS {
            return;
        }
        let now = self.now;
        // Someone still receiving the game isn't stuck (unless it takes very long).
        let loading = |p: &PeerId| peers.get(p).and_then(|x| x.loading_since).map(|l| now < l + LOAD_KICK_MS).unwrap_or(false);
        let late: Vec<PeerId> = (0..4)
            .filter_map(|s| match owner[s] {
                Owner::Peer(p) if self.frame >= slot_start[s] && !inputs[s].contains_key(&self.frame) && !loading(&p) => Some(p),
                _ => None,
            })
            .collect();
        if late.is_empty() {
            return;
        }
        for p in late {
            eprintln!("[net] no input from peer {p} for {} s: dropping them", STALL_KICK_MS / 1000);
            self.send(p, true, &Msg::Bye);
            self.net.drop_peer(p);
            self.on_disconnect(p);
        }
        if let Role::Host { stall_since, .. } = &mut self.role {
            *stall_since = None;
        }
    }

    /// Leave (client) or end (host) the session.
    pub fn close(&mut self) {
        let to: Vec<PeerId> = match &self.role {
            Role::Host { peers, .. } => peers.keys().copied().collect(),
            Role::Client { host, .. } => host.iter().copied().collect(),
        };
        for p in to {
            self.send(p, true, &Msg::Bye);
        }
    }
}

#[cfg(test)]
mod tests;
