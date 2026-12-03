//! The real network: iroh (QUIC between PCs, dialled by key; it punches through home routers and
//! falls back to public relays, so nobody has to forward ports).
//!
//! The host's invite code is its public key. A background thread runs the async side; the game
//! thread talks to it through channels and never blocks.

use crate::{NetEvent, PeerId, Transport};
use iroh::endpoint::{presets, Connection};
use iroh::{Endpoint, EndpointId, SecretKey};
use std::collections::HashMap;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc as tmpsc;

const ALPN: &[u8] = b"fsa-recomp/netplay/1";
const B32: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";

/// The invite code for a public key: 52 letters/digits in groups of four.
pub fn invite_code(id: &EndpointId) -> String {
    let b = id.as_bytes();
    let mut bits = 0u32;
    let mut n = 0;
    let mut s = String::new();
    for &x in b.iter() {
        bits = bits << 8 | x as u32;
        n += 8;
        while n >= 5 {
            n -= 5;
            s.push(B32[((bits >> n) & 31) as usize] as char);
        }
    }
    if n > 0 {
        s.push(B32[((bits << (5 - n)) & 31) as usize] as char);
    }
    s.as_bytes().chunks(4).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join("-")
}

/// Parse an invite code (dashes, spaces and case ignored; 0/o and 1/l read alike).
pub fn parse_invite(code: &str) -> Option<EndpointId> {
    let mut bits = 0u64;
    let mut n = 0;
    let mut out = Vec::new();
    for c in code.trim().chars() {
        let c = match c.to_ascii_lowercase() {
            '-' | ' ' | '\n' | '\r' | '\t' => continue,
            '0' => 'o',
            '1' | 'l' => 'i',
            c => c,
        };
        let v = B32.iter().position(|&x| x as char == c)? as u64;
        bits = bits << 5 | v;
        n += 5;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
        }
    }
    let b: [u8; 32] = out.get(..32)?.try_into().ok()?;
    if out.len() != 32 {
        return None;
    }
    EndpointId::from_bytes(&b).ok()
}

/// A new random secret key (for `Online::host`).
pub fn new_key() -> [u8; 32] {
    SecretKey::generate().to_bytes()
}

enum Cmd {
    Send(PeerId, bool, Vec<u8>),
    Drop(PeerId),
    Close,
}

/// Shared status text for the menus ("Connecting...", ...).
pub type Status = Arc<Mutex<String>>;

pub struct Online {
    cmds: tmpsc::UnboundedSender<Cmd>,
    events: mpsc::Receiver<NetEvent>,
    pub status: Status,
    /// The host's invite code (hosts only, once the network is up).
    pub code: Arc<Mutex<Option<String>>>,
    _thread: std::thread::JoinHandle<()>,
}

impl Transport for Online {
    fn send(&mut self, to: PeerId, reliable: bool, data: Vec<u8>) {
        let _ = self.cmds.send(Cmd::Send(to, reliable, data));
    }
    fn poll(&mut self) -> Vec<NetEvent> {
        self.events.try_iter().collect()
    }
    fn drop_peer(&mut self, p: PeerId) {
        let _ = self.cmds.send(Cmd::Drop(p));
    }
}

impl Drop for Online {
    fn drop(&mut self) {
        let _ = self.cmds.send(Cmd::Close);
    }
}

fn set(s: &Status, v: &str) {
    *s.lock().unwrap() = v.to_string();
}

impl Online {
    /// Host with this secret key (keep it to keep the same invite code).
    pub fn host(key: [u8; 32]) -> Online {
        Online::start(Some(key), None)
    }
    /// Join the host with this invite code.
    pub fn join(code: &str) -> Result<Online, String> {
        let id = parse_invite(code).ok_or("That invite code isn't right: copy the whole code from the host.")?;
        Ok(Online::start(None, Some(id)))
    }

    fn start(key: Option<[u8; 32]>, dial: Option<EndpointId>) -> Online {
        let (cmd_tx, cmd_rx) = tmpsc::unbounded_channel();
        let (ev_tx, ev_rx) = mpsc::channel();
        let status: Status = Arc::new(Mutex::new("Starting the network...".into()));
        let code = Arc::new(Mutex::new(None));
        let (st, cd) = (status.clone(), code.clone());
        let thread = std::thread::Builder::new()
            .name("netplay".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("tokio");
                rt.block_on(run(key, dial, cmd_rx, ev_tx, st, cd));
            })
            .expect("netplay thread");
        Online { cmds: cmd_tx, events: ev_rx, status, code, _thread: thread }
    }
}

struct PeerConn {
    conn: Connection,
    reliable: tmpsc::UnboundedSender<Vec<u8>>,
}

async fn run(key: Option<[u8; 32]>, dial: Option<EndpointId>, mut cmds: tmpsc::UnboundedReceiver<Cmd>, ev: mpsc::Sender<NetEvent>, status: Status, code: Arc<Mutex<Option<String>>>) {
    let secret = key.map(|k| SecretKey::from_bytes(&k)).unwrap_or_else(SecretKey::generate);
    let mut b = Endpoint::builder(presets::N0).secret_key(secret);
    if dial.is_none() {
        b = b.alpns(vec![ALPN.to_vec()]);
    }
    // FSA_NET_RELAY_ONLY=1 (tests): no direct UDP at all, as between two strict home routers.
    if std::env::var("FSA_NET_RELAY_ONLY").map(|v| !v.is_empty() && v != "0").unwrap_or(false) {
        b = b.clear_ip_transports();
    }
    let ep = match b.bind().await {
        Ok(e) => e,
        Err(e) => {
            set(&status, &format!("Network error: {e}"));
            return;
        }
    };
    let (new_tx, mut new_rx) = tmpsc::unbounded_channel::<(PeerId, Connection)>();
    let next_id = Arc::new(std::sync::atomic::AtomicU64::new(1));
    match dial {
        None => {
            set(&status, "Getting online...");
            let _ = tokio::time::timeout(std::time::Duration::from_secs(10), ep.online()).await;
            *code.lock().unwrap() = Some(invite_code(&ep.id()));
            set(&status, "Waiting for players to join");
            let ep2 = ep.clone();
            let ids = next_id.clone();
            tokio::spawn(async move {
                while let Some(inc) = ep2.accept().await {
                    let Ok(acc) = inc.accept() else { continue };
                    let tx = new_tx.clone();
                    let ids = ids.clone();
                    tokio::spawn(async move {
                        if let Ok(conn) = acc.await {
                            let _ = tx.send((ids.fetch_add(1, std::sync::atomic::Ordering::Relaxed), conn));
                        }
                    });
                }
            });
        }
        Some(id) => {
            set(&status, "Connecting to the host...");
            let ep2 = ep.clone();
            let st = status.clone();
            tokio::spawn(async move {
                match tokio::time::timeout(std::time::Duration::from_secs(30), ep2.connect(id, ALPN)).await {
                    Ok(Ok(conn)) => {
                        set(&st, "Connected");
                        let _ = new_tx.send((0, conn));
                    }
                    Ok(Err(e)) => set(&st, &format!("Couldn't reach the host: {e}")),
                    Err(_) => set(&st, "Couldn't reach the host (timed out). Is their game running and hosting?"),
                }
            });
        }
    }
    let mut peers: HashMap<PeerId, PeerConn> = HashMap::new();
    let (gone_tx, mut gone_rx) = tmpsc::unbounded_channel::<PeerId>();
    loop {
        tokio::select! {
            Some((id, conn)) = new_rx.recv() => {
                let (rtx, rrx) = tmpsc::unbounded_channel::<Vec<u8>>();
                spawn_peer(id, conn.clone(), dial.is_some(), rrx, ev.clone(), gone_tx.clone(), status.clone());
                peers.insert(id, PeerConn { conn, reliable: rtx });
                let _ = ev.send(NetEvent::Connected(id));
            }
            Some(id) = gone_rx.recv() => {
                if peers.remove(&id).is_some() {
                    let _ = ev.send(NetEvent::Disconnected(id));
                }
            }
            c = cmds.recv() => match c {
                Some(Cmd::Send(to, reliable, data)) => {
                    let Some(p) = peers.get(&to) else { continue };
                    let fits = p.conn.max_datagram_size().map(|m| data.len() <= m).unwrap_or(false);
                    if reliable || !fits {
                        let _ = p.reliable.send(data);
                    } else {
                        let _ = p.conn.send_datagram(data.into());
                    }
                }
                Some(Cmd::Drop(id)) => {
                    if let Some(p) = peers.remove(&id) {
                        p.conn.close(0u32.into(), b"bye");
                    }
                }
                Some(Cmd::Close) | None => {
                    for p in peers.values() {
                        p.conn.close(0u32.into(), b"bye");
                    }
                    // Let the close reach the other side.
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    ep.close().await;
                    return;
                }
            },
        }
    }
}

/// Per connection: one stream each way for reliable messages (length-prefixed) plus datagrams.
fn spawn_peer(id: PeerId, conn: Connection, dialer: bool, mut out: tmpsc::UnboundedReceiver<Vec<u8>>, ev: mpsc::Sender<NetEvent>, gone: tmpsc::UnboundedSender<PeerId>, status: Status) {
    let c = conn.clone();
    let g = gone.clone();
    tokio::spawn(async move {
        let Ok(mut s) = c.open_uni().await else {
            let _ = g.send(id);
            return;
        };
        // QUIC opens a stream lazily: say hello so the other side's accept fires now.
        let _ = s.write_all(&[if dialer { 1 } else { 2 }]).await;
        while let Some(m) = out.recv().await {
            let mut b = (m.len() as u32).to_le_bytes().to_vec();
            b.extend_from_slice(&m);
            if s.write_all(&b).await.is_err() {
                break;
            }
        }
        let _ = g.send(id);
    });
    let c = conn.clone();
    let e = ev.clone();
    let g = gone.clone();
    tokio::spawn(async move {
        let Ok(mut r) = c.accept_uni().await else {
            let _ = g.send(id);
            return;
        };
        let mut hello = [0u8; 1];
        if r.read_exact(&mut hello).await.is_err() {
            let _ = g.send(id);
            return;
        }
        loop {
            let mut len = [0u8; 4];
            if r.read_exact(&mut len).await.is_err() {
                break;
            }
            let n = u32::from_le_bytes(len) as usize;
            if n > 64 << 20 {
                break;
            }
            let mut buf = vec![0u8; n];
            // A big message (the game) shows its progress, as it can take a while through a relay.
            let step = if dialer && n > 1 << 20 { 256 << 10 } else { n.max(1) };
            let mut got = 0;
            let mut ok = true;
            while got < n {
                let k = step.min(n - got);
                if r.read_exact(&mut buf[got..got + k]).await.is_err() {
                    ok = false;
                    break;
                }
                got += k;
                if step < n {
                    set(&status, &format!("Getting the host's game: {:.1} of {:.1} MB", got as f64 / 1048576.0, n as f64 / 1048576.0));
                }
            }
            if !ok {
                break;
            }
            if e.send(NetEvent::Message(id, buf)).is_err() {
                break;
            }
        }
        let _ = g.send(id);
    });
    tokio::spawn(async move {
        loop {
            match conn.read_datagram().await {
                Ok(d) => {
                    if ev.send(NetEvent::Message(id, d.to_vec())).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = gone.send(id);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_codes_round_trip() {
        for seed in 0..20u8 {
            let k = SecretKey::from_bytes(&[seed.wrapping_mul(37).wrapping_add(1); 32]);
            let id = k.public();
            let c = invite_code(&id);
            assert_eq!(c.replace('-', "").len(), 52);
            assert_eq!(parse_invite(&c), Some(id));
            assert_eq!(parse_invite(&c.to_uppercase().replace('-', " ")), Some(id));
            assert_eq!(parse_invite(&format!("  {c}\n")), Some(id));
            assert_eq!(parse_invite(&c[..c.len() - 3]), None);
        }
        assert_eq!(parse_invite("hello"), None);
    }

    /// Three sessions on this PC over the real network (needs internet): they connect by invite
    /// code and stay in step.
    #[test]
    #[ignore]
    fn real_network_sessions_stay_in_step() {
        use crate::{Config, Record, Session, SessionEvent};
        let cfg = |n: &str| Config { name: n.into(), fingerprint: 1, local: 1, neutral: [0; 8] };
        let host_net = Online::host([7; 32]);
        let code = loop {
            if let Some(c) = host_net.code.lock().unwrap().clone() {
                break c;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        eprintln!("invite code {code}");
        let mut peers: Vec<(Session, u64, Vec<(u32, u64)>)> = vec![(Session::host(Box::new(host_net), cfg("H"), 0), 0, Vec::new())];
        for n in ["A", "B"] {
            peers.push((Session::join(Box::new(Online::join(&code).unwrap()), cfg(n)), 0, Vec::new()));
        }
        let t0 = std::time::Instant::now();
        let step = |st: &mut u64, r: &Record| {
            for p in &r.pads {
                for &b in p {
                    *st = (*st ^ b as u64).wrapping_mul(0x100_0000_01B3);
                }
            }
        };
        while t0.elapsed().as_secs() < 25 {
            let now = t0.elapsed().as_millis() as u64;
            for (k, (s, st, log)) in peers.iter_mut().enumerate() {
                s.update(now);
                for e in s.take_events() {
                    match e {
                        SessionEvent::SaveState { .. } => s.provide_state(st.to_le_bytes().to_vec()),
                        SessionEvent::LoadState { data, .. } => *st = u64::from_le_bytes(data[..8].try_into().unwrap()),
                        other => eprintln!("peer {k}: {other:?}"),
                    }
                }
                let f = s.frame();
                s.local_input(&[[k as u8, (f / 10) as u8, 0, 0, 0, 0, 0, 0]]);
                while let Some(r) = s.next_frame() {
                    step(st, &r);
                    log.push((s.frame(), *st));
                    if s.ready_ahead() < 2 {
                        break;
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        let host: HashMap<u32, u64> = peers[0].2.iter().copied().collect();
        eprintln!("host ran {} frames", peers[0].2.len());
        for k in 1..3 {
            let log = &peers[k].2;
            assert!(log.len() > 300, "peer {k} ran {} frames", log.len());
            for (f, st) in log {
                if let Some(h) = host.get(f) {
                    assert_eq!(h, st, "peer {k} differs at frame {f}");
                }
            }
            eprintln!("peer {k}: {} frames, ping {} ms, delay {}", log.len(), peers[k].0.ping(), peers[k].0.delay());
        }
    }
}
