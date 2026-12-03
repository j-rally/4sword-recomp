//! An in-memory network for tests: latency, jitter, loss and reordering, all from a seed.

use crate::{NetEvent, PeerId, Transport};
use std::cell::RefCell;
use std::rc::Rc;

pub struct World {
    pub now: u64,
    rng: u64,
    /// Base one-way latency, jitter (ms) and datagram loss (0..1).
    pub latency: u64,
    pub jitter: u64,
    pub loss: f64,
    queue: Vec<(u64, PeerId, NetEvent)>,
    /// Latest delivery time of reliable messages per (from, to): they stay in order.
    order: Vec<((PeerId, PeerId), u64)>,
    links: Vec<(PeerId, PeerId)>,
    pub sent_bytes: u64,
    /// Extra delivery time of a save state (a big transfer through a slow relay).
    pub state_delay: u64,
}

pub type Net = Rc<RefCell<World>>;

pub fn world(seed: u64, latency: u64, jitter: u64, loss: f64) -> Net {
    Rc::new(RefCell::new(World { now: 0, rng: seed | 1, latency, jitter, loss, queue: Vec::new(), order: Vec::new(), links: Vec::new(), sent_bytes: 0, state_delay: 0 }))
}

impl World {
    fn rand(&mut self) -> u64 {
        // xorshift64*
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn delay(&mut self) -> u64 {
        self.latency + if self.jitter > 0 { self.rand() % (self.jitter + 1) } else { 0 }
    }
    /// Connect two endpoints (both see `Connected` after one latency).
    pub fn connect(&mut self, a: PeerId, b: PeerId) {
        self.links.push((a, b));
        let t = self.now + self.latency;
        self.queue.push((t, a, NetEvent::Connected(b)));
        self.queue.push((t, b, NetEvent::Connected(a)));
    }
    /// Cut the link between two endpoints (both see `Disconnected`).
    pub fn disconnect(&mut self, a: PeerId, b: PeerId) {
        self.links.retain(|&l| l != (a, b) && l != (b, a));
        let t = self.now + self.latency;
        self.queue.push((t, a, NetEvent::Disconnected(b)));
        self.queue.push((t, b, NetEvent::Disconnected(a)));
    }
    fn linked(&self, a: PeerId, b: PeerId) -> bool {
        self.links.iter().any(|&l| l == (a, b) || l == (b, a))
    }
}

pub struct Endpoint {
    pub id: PeerId,
    pub net: Net,
}

impl Transport for Endpoint {
    fn send(&mut self, to: PeerId, reliable: bool, data: Vec<u8>) {
        let mut w = self.net.borrow_mut();
        if !w.linked(self.id, to) {
            return;
        }
        w.sent_bytes += data.len() as u64;
        let mut t = w.now + w.delay();
        if reliable {
            if data.first() == Some(&4) {
                t += w.state_delay;
            }
            let key = (self.id, to);
            let i = match w.order.iter().position(|(k, _)| *k == key) {
                Some(i) => i,
                None => {
                    w.order.push((key, 0));
                    w.order.len() - 1
                }
            };
            t = t.max(w.order[i].1);
            w.order[i].1 = t;
        } else {
            let lost = (w.rand() % 1_000_000) as f64 / 1e6 < w.loss;
            if lost {
                return;
            }
        }
        w.queue.push((t, to, NetEvent::Message(self.id, data)));
    }

    fn poll(&mut self) -> Vec<NetEvent> {
        let mut w = self.net.borrow_mut();
        let now = w.now;
        let mut out = Vec::new();
        let mut keep = Vec::new();
        for (t, to, ev) in std::mem::take(&mut w.queue) {
            if to == self.id && t <= now {
                out.push((t, ev));
            } else {
                keep.push((t, to, ev));
            }
        }
        w.queue = keep;
        out.sort_by_key(|x| x.0);
        out.into_iter().map(|x| x.1).collect()
    }

    fn drop_peer(&mut self, p: PeerId) {
        let id = self.id;
        self.net.borrow_mut().disconnect(id, p);
    }
}
