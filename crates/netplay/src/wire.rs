//! Messages between peers and their byte encoding (little-endian, length-prefixed).

use crate::{Event, Frame, Pad, Record};

pub const PROTOCOL: u32 = 2;

#[derive(Clone, Debug, PartialEq)]
pub struct PlayerInfo {
    pub slot: u8,
    pub name: String,
    /// The peer that plays this slot (0 = the host), or none if they left.
    pub online: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    /// Client -> host, first message. `local` = players on that PC.
    Hello { proto: u32, fingerprint: u64, name: String, local: u8 },
    /// Host -> client: accepted, playing `slots`; the state for `start` follows.
    Welcome { slots: Vec<u8>, start: Frame },
    Reject { reason: String },
    /// Host -> client: the machine at the start of `frame` (compressed save state).
    State { frame: Frame, data: Vec<u8> },
    /// Client -> host: pads of its slots for frames `first..`, and the first record it lacks.
    Inputs { ack: Frame, first: Frame, pads: Vec<Vec<Pad>> },
    /// Host -> client: records `first..`, and the first frame of the client's pads it lacks.
    Records { ack: Frame, first: Frame, recs: Vec<Record> },
    /// Client -> host: hash of the machine at the start of `frame`.
    Hash { frame: Frame, hash: u64 },
    Ping { t: u64 },
    Pong { t: u64 },
    /// Host -> everyone: who plays which slot.
    Roster { players: Vec<PlayerInfo> },
    Bye,
    /// Client -> host: the state for `frame` arrived (it can be slow through a relay).
    Loaded { frame: Frame },
}

struct W(Vec<u8>);
impl W {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn bytes(&mut self, v: &[u8]) {
        self.u32(v.len() as u32);
        self.0.extend_from_slice(v);
    }
    fn str(&mut self, v: &str) {
        self.bytes(v.as_bytes());
    }
    fn pad(&mut self, p: &Pad) {
        self.0.extend_from_slice(p);
    }
    fn record(&mut self, r: &Record) {
        for p in &r.pads {
            self.pad(p);
        }
        self.u8(r.events.len() as u8);
        for e in &r.events {
            match *e {
                Event::GbaMask(m) => {
                    self.u8(0);
                    self.u32(m as u32);
                }
            }
        }
    }
}

struct R<'a>(&'a [u8], usize);
impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.0.get(self.1..self.1.checked_add(n)?)?;
        self.1 += n;
        Some(s)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn bytes(&mut self) -> Option<Vec<u8>> {
        let n = self.u32()? as usize;
        Some(self.take(n)?.to_vec())
    }
    fn str(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?).ok()
    }
    fn pad(&mut self) -> Option<Pad> {
        self.take(8)?.try_into().ok()
    }
    fn record(&mut self) -> Option<Record> {
        let mut r = Record::default();
        for p in &mut r.pads {
            *p = self.pad()?;
        }
        for _ in 0..self.u8()? {
            match self.u8()? {
                0 => r.events.push(Event::GbaMask(self.u32()? as u8)),
                _ => return None,
            }
        }
        Some(r)
    }
}

impl Msg {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W(Vec::new());
        match self {
            Msg::Hello { proto, fingerprint, name, local } => {
                w.u8(1);
                w.u32(*proto);
                w.u64(*fingerprint);
                w.str(name);
                w.u8(*local);
            }
            Msg::Welcome { slots, start } => {
                w.u8(2);
                w.bytes(slots);
                w.u32(*start);
            }
            Msg::Reject { reason } => {
                w.u8(3);
                w.str(reason);
            }
            Msg::State { frame, data } => {
                w.u8(4);
                w.u32(*frame);
                w.bytes(data);
            }
            Msg::Inputs { ack, first, pads } => {
                w.u8(5);
                w.u32(*ack);
                w.u32(*first);
                w.u8(pads.len() as u8);
                w.u8(pads.first().map(|p| p.len()).unwrap_or(0) as u8);
                for f in pads {
                    for p in f {
                        w.pad(p);
                    }
                }
            }
            Msg::Records { ack, first, recs } => {
                w.u8(6);
                w.u32(*ack);
                w.u32(*first);
                w.u8(recs.len() as u8);
                for r in recs {
                    w.record(r);
                }
            }
            Msg::Hash { frame, hash } => {
                w.u8(7);
                w.u32(*frame);
                w.u64(*hash);
            }
            Msg::Ping { t } => {
                w.u8(8);
                w.u64(*t);
            }
            Msg::Pong { t } => {
                w.u8(9);
                w.u64(*t);
            }
            Msg::Roster { players } => {
                w.u8(10);
                w.u8(players.len() as u8);
                for p in players {
                    w.u8(p.slot);
                    w.str(&p.name);
                    w.u8(p.online as u8);
                }
            }
            Msg::Bye => w.u8(11),
            Msg::Loaded { frame } => {
                w.u8(12);
                w.u32(*frame);
            }
        }
        w.0
    }

    pub fn decode(b: &[u8]) -> Option<Msg> {
        let mut r = R(b, 0);
        let m = match r.u8()? {
            1 => Msg::Hello { proto: r.u32()?, fingerprint: r.u64()?, name: r.str()?, local: r.u8()? },
            2 => Msg::Welcome { slots: r.bytes()?, start: r.u32()? },
            3 => Msg::Reject { reason: r.str()? },
            4 => Msg::State { frame: r.u32()?, data: r.bytes()? },
            5 => {
                let (ack, first) = (r.u32()?, r.u32()?);
                let (n, k) = (r.u8()? as usize, r.u8()? as usize);
                let mut pads = Vec::with_capacity(n);
                for _ in 0..n {
                    pads.push((0..k).map(|_| r.pad()).collect::<Option<Vec<_>>>()?);
                }
                Msg::Inputs { ack, first, pads }
            }
            6 => {
                let (ack, first) = (r.u32()?, r.u32()?);
                let n = r.u8()?;
                Msg::Records { ack, first, recs: (0..n).map(|_| r.record()).collect::<Option<Vec<_>>>()? }
            }
            7 => Msg::Hash { frame: r.u32()?, hash: r.u64()? },
            8 => Msg::Ping { t: r.u64()? },
            9 => Msg::Pong { t: r.u64()? },
            10 => {
                let n = r.u8()?;
                let mut players = Vec::new();
                for _ in 0..n {
                    players.push(PlayerInfo { slot: r.u8()?, name: r.str()?, online: r.u8()? != 0 });
                }
                Msg::Roster { players }
            }
            11 => Msg::Bye,
            12 => Msg::Loaded { frame: r.u32()? },
            _ => return None,
        };
        (r.1 == b.len()).then_some(m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let rec = Record { pads: [[1, 2, 3, 4, 5, 6, 7, 8], [0; 8], [9; 8], [255; 8]], events: vec![Event::GbaMask(7)] };
        let msgs = vec![
            Msg::Hello { proto: PROTOCOL, fingerprint: 0x1234_5678_9ABC_DEF0, name: "Zelda".into(), local: 2 },
            Msg::Welcome { slots: vec![1, 2], start: 99 },
            Msg::Reject { reason: "full".into() },
            Msg::State { frame: 5, data: vec![1; 1000] },
            Msg::Inputs { ack: 3, first: 4, pads: vec![vec![[1; 8], [2; 8]], vec![[3; 8], [4; 8]]] },
            Msg::Records { ack: 7, first: 8, recs: vec![rec.clone(), Record::default()] },
            Msg::Hash { frame: 120, hash: u64::MAX },
            Msg::Ping { t: 42 },
            Msg::Pong { t: 43 },
            Msg::Roster { players: vec![PlayerInfo { slot: 0, name: "a".into(), online: true }, PlayerInfo { slot: 3, name: "b".into(), online: false }] },
            Msg::Bye,
            Msg::Loaded { frame: 31054 },
        ];
        for m in msgs {
            let b = m.encode();
            assert_eq!(Msg::decode(&b), Some(m.clone()), "{m:?}");
            // Truncated or extended messages are rejected, never misread.
            assert_eq!(Msg::decode(&b[..b.len() - 1]), None);
            let mut x = b.clone();
            x.push(0);
            assert_eq!(Msg::decode(&x), None);
        }
    }
}
