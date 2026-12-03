//! Online play in the app: connects the netplay session to the machine.

use hw::PadState;
use netplay::online::Online;
use netplay::{Event, Pad, Record, Session, SessionEvent};
use std::sync::{Arc, Mutex};

/// Bit 15 of the buttons (unused by the GameCube) marks a plugged-in controller.
const CONNECTED: u16 = 0x8000;

pub fn pad_bytes(p: &PadState) -> Pad {
    let b = p.buttons | if p.connected { CONNECTED } else { 0 };
    [b as u8, (b >> 8) as u8, p.stick_x, p.stick_y, p.c_x, p.c_y, p.trig_l, p.trig_r]
}

pub fn pad_state(b: &Pad) -> PadState {
    let buttons = b[0] as u16 | (b[1] as u16) << 8;
    PadState { connected: buttons & CONNECTED != 0, buttons: buttons & !CONNECTED, stick_x: b[2], stick_y: b[3], c_x: b[4], c_y: b[5], trig_l: b[6], trig_r: b[7] }
}

/// Nothing pressed, sticks centred, no controller (empty ports; players who left).
pub fn neutral() -> Pad {
    pad_bytes(&PadState { connected: false, buttons: 0, stick_x: 128, stick_y: 128, c_x: 128, c_y: 128, trig_l: 0, trig_r: 0 })
}

/// Hash of the machine (main RAM and CPU registers), compared between PCs to catch desyncs.
pub fn machine_hash(sys: &mut rt::System) -> u64 {
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    for w in sys.cpu.ram[..cpu::RAM_SIZE].chunks_exact(8) {
        h = (h ^ u64::from_le_bytes(w.try_into().unwrap())).wrapping_mul(0x100_0000_01B3);
    }
    for &r in &sys.cpu.gpr {
        h = (h ^ r as u64).wrapping_mul(0x100_0000_01B3);
    }
    h ^ sys.cpu.pc as u64
}

/// Identifies this program and game: peers must match exactly or they would drift apart.
pub fn fingerprint(sys: &rt::System) -> u64 {
    let mut h = sys.fingerprint ^ (rt::STATE_VERSION as u64) << 56;
    // The program itself: its size and samples of its bytes (cheap, and catches different builds).
    // FSA_NET_ANY_BUILD=1 (tests, set on every PC) leaves it out, so builds for different systems
    // can play together to show they run the game identically.
    let any = std::env::var("FSA_NET_ANY_BUILD").map(|v| v == "1").unwrap_or(false);
    if any {
        return h ^ 0xA11B;
    }
    if let Ok(exe) = std::env::current_exe().and_then(std::fs::read) {
        h = (h ^ exe.len() as u64).wrapping_mul(0x100_0000_01B3);
        for chunk in exe.chunks(1 << 16) {
            for &b in &chunk[..chunk.len().min(64)] {
                h = (h ^ b as u64).wrapping_mul(0x100_0000_01B3);
            }
        }
    }
    h
}

/// The game's mode word: 3 from boot through the title and its menus (up to choosing the number
/// of players), 2 in the adventure. Plugging GBAs in or out mid-adventure makes the game drop
/// back to the title ("The Controller in Socket 1 was removed"), so players change only in menus.
const GAME_MODE: usize = 0x0049_8B78;

pub fn in_menus(sys: &rt::System) -> bool {
    let r = &sys.cpu.ram[GAME_MODE..GAME_MODE + 4];
    u32::from_be_bytes(r.try_into().unwrap()) == 3
}

/// Messages for the screen ("Red joined", ...).
pub struct Toast {
    pub text: String,
    pub until: std::time::Instant,
}

pub struct Net {
    pub session: Session,
    pub status: Arc<Mutex<String>>,
    pub code: Arc<Mutex<Option<String>>>,
    pub toasts: Vec<Toast>,
    t0: std::time::Instant,
    hashed: Option<u32>,
    /// Client: the host refused us or went away (the reason).
    pub ended: Option<String>,
    /// Client: the host's game just arrived (the window closes its menu).
    pub loaded: bool,
}

impl Net {
    pub fn host(sys: &mut rt::System, name: &str, local: u8, key: [u8; 32], frame: u32) -> Net {
        let online = Online::host(key);
        let (status, code) = (online.status.clone(), online.code.clone());
        let cfg = netplay::Config { name: name.into(), fingerprint: fingerprint(sys), local, neutral: neutral() };
        Net::new(Session::host(Box::new(online), cfg, frame), status, code)
    }

    pub fn join(sys: &mut rt::System, name: &str, local: u8, code: &str) -> Result<Net, String> {
        let online = Online::join(code)?;
        let status = online.status.clone();
        let cfg = netplay::Config { name: name.into(), fingerprint: fingerprint(sys), local, neutral: neutral() };
        Ok(Net::new(Session::join(Box::new(online), cfg), status, Arc::new(Mutex::new(None))))
    }

    fn new(session: Session, status: Arc<Mutex<String>>, code: Arc<Mutex<Option<String>>>) -> Net {
        Net { session, status, code, toasts: Vec::new(), t0: std::time::Instant::now(), hashed: None, ended: None, loaded: false }
    }

    pub fn toast(&mut self, text: String) {
        eprintln!("[net] {text}");
        self.toasts.push(Toast { text, until: std::time::Instant::now() + std::time::Duration::from_secs(5) });
    }

    /// Between fields: talk to the network, then the record for the next field if it may run.
    /// `local` are this PC's controllers in player order.
    pub fn step(&mut self, sys: &mut rt::System, local: &[PadState]) -> Option<Record> {
        self.session.update(self.t0.elapsed().as_millis() as u64);
        self.session.set_players_open(in_menus(sys));
        for e in self.session.take_events() {
            match e {
                SessionEvent::SaveState { .. } => {
                    let data = sys.save_state_compressed();
                    eprintln!("[net] sending the game ({} KB)", data.len() / 1024);
                    self.session.provide_state(data);
                }
                SessionEvent::LoadState { frame, data } => {
                    match sys.load_state_compressed(&data) {
                        Ok(()) => {
                            // An online guest plays the host's memory card; never write it to ours.
                            if let Some(c) = &mut sys.hw().exi.card_a {
                                c.read_only = true;
                            }
                            eprintln!("[net] loaded the host's game at frame {frame}");
                            self.loaded = true;
                        }
                        Err(e) => {
                            self.ended = Some(format!("Couldn't load the host's game: {e}"));
                            self.session.close();
                        }
                    }
                }
                SessionEvent::Joined { name, slots } => {
                    let who: Vec<String> = slots.iter().map(|s| format!("P{}", s + 1)).collect();
                    self.toast(format!("{name} joined as {}", who.join(" + ")));
                }
                SessionEvent::Left { name } => self.toast(format!("{name} left (they can rejoin)")),
                SessionEvent::Desync { name, .. } => self.toast(format!("Re-syncing {name}...")),
                SessionEvent::Rejected(r) => self.ended = Some(r),
                SessionEvent::HostLost => self.ended = Some("The host left the game.".into()),
            }
        }
        if self.ended.is_some() {
            return None;
        }
        let pads: Vec<Pad> = self.session.slots().iter().enumerate().map(|(k, _)| local.get(k).map(pad_bytes).unwrap_or_else(neutral)).collect();
        self.session.local_input(&pads);
        if !self.session.running() {
            return None;
        }
        let f = self.session.frame();
        if f % netplay::HASH_EVERY == 0 && self.hashed != Some(f) {
            self.hashed = Some(f);
            let h = machine_hash(sys);
            self.session.report_hash(f, h);
        }
        self.session.next_frame()
    }

    /// A line for the bottom of the screen while new players wait for the title screen.
    pub fn waiting_note(&self, sys: &mut rt::System) -> Option<String> {
        if !self.session.running() || self.ended.is_some() {
            return None;
        }
        if self.session.is_host() {
            self.session.players_waiting().then(|| "New players get their Link at the title screen: save, then quit to the title.".to_string())
        } else {
            let mask = sys.hw().si.gba_mask;
            let mine = self.session.slots().iter().any(|&s| mask & 1 << s != 0);
            (!mine).then(|| "You're watching: you get your own Link when the host goes back to the title screen.".to_string())
        }
    }

    /// Apply a record to the machine before running its field.
    pub fn apply(sys: &mut rt::System, r: &Record) {
        for (k, p) in r.pads.iter().enumerate() {
            sys.hw().pads[k] = pad_state(p);
        }
        for e in &r.events {
            match *e {
                Event::GbaMask(m) => sys.hw().si.gba_mask = m,
            }
        }
    }
}

impl Drop for Net {
    fn drop(&mut self) {
        self.session.close();
    }
}

/// This PC's netplay key (kept so the host's invite code stays the same between sessions).
pub fn host_key(dir: &std::path::Path) -> [u8; 32] {
    let p = dir.join("netplay_key.bin");
    if let Ok(b) = std::fs::read(&p) {
        if let Ok(k) = <[u8; 32]>::try_from(&b[..]) {
            return k;
        }
    }
    let k = netplay::online::new_key();
    let _ = std::fs::write(&p, k);
    k
}
