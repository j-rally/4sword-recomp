//! Rewind: a snapshot of the game every second, kept for the last minute. A background thread
//! compresses them: every tenth is whole, the others only as their difference from it (most of
//! the machine doesn't change in a few seconds, so those are small).

use std::collections::VecDeque;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};

/// Snapshots kept (one per `EVERY` fields).
const KEEP: usize = 60;
const KEY_EVERY: usize = 20;
pub const EVERY: u64 = 60;

struct Entry {
    /// The whole state this one is based on, compressed.
    key: Arc<Vec<u8>>,
    /// This state XOR the key's (the key cut or zero-extended to this state's length),
    /// compressed (None: it is the key).
    delta: Option<Vec<u8>>,
}

#[derive(Default)]
struct Store {
    entries: VecDeque<Entry>,
    /// Snapshots from before this generation are stale (taken before a rewind).
    generation: u64,
}

pub struct Rewind {
    tx: Sender<(u64, Vec<u8>)>,
    store: Arc<Mutex<Store>>,
    /// Buffers the thread is done with, to save the next snapshots into.
    pool: Arc<Mutex<Vec<Vec<u8>>>>,
    /// Field of the last snapshot.
    last: u64,
}

fn xor_into(a: &mut [u8], b: &[u8]) {
    for (x, y) in a.iter_mut().zip(b) {
        *x ^= *y;
    }
}

impl Rewind {
    pub fn new() -> Rewind {
        let (tx, rx) = channel::<(u64, Vec<u8>)>();
        let store = Arc::new(Mutex::new(Store::default()));
        let pool: Arc<Mutex<Vec<Vec<u8>>>> = Default::default();
        let (st, pl) = (store.clone(), pool.clone());
        std::thread::Builder::new()
            .name("rewind".into())
            .spawn(move || {
                let give_back = |b: Vec<u8>| {
                    let mut p = pl.lock().unwrap();
                    if p.len() < 2 {
                        p.push(b);
                    }
                };
                // The key the newest entries are based on, and its uncompressed bytes.
                let mut key: Option<(Arc<Vec<u8>>, Vec<u8>)> = None;
                let mut since_key = 0usize;
                while let Ok((gen, raw)) = rx.recv() {
                    if st.lock().unwrap().generation != gen {
                        give_back(raw);
                        continue;
                    }
                    let usable = {
                        let s = st.lock().unwrap();
                        match (&key, s.entries.back()) {
                            (Some((k, _)), Some(last)) => Arc::ptr_eq(k, &last.key) && since_key < KEY_EVERY,
                            _ => false,
                        }
                    };
                    let entry = if usable {
                        let (k, kraw) = key.as_ref().unwrap();
                        let mut d = raw;
                        xor_into(&mut d, kraw);
                        since_key += 1;
                        let e = Entry { key: k.clone(), delta: Some(zstd::bulk::compress(&d, 1).expect("zstd")) };
                        give_back(d);
                        e
                    } else {
                        let k = Arc::new(zstd::bulk::compress(&raw, 1).expect("zstd"));
                        if let Some((_, old)) = key.replace((k.clone(), raw)) {
                            give_back(old);
                        }
                        since_key = 1;
                        Entry { key: k, delta: None }
                    };
                    let mut s = st.lock().unwrap();
                    if s.generation != gen {
                        continue;
                    }
                    s.entries.push_back(entry);
                    while s.entries.len() > KEEP {
                        s.entries.pop_front();
                    }
                    if std::env::var_os("FSA_STATS").is_some() {
                        let mut keys: Vec<*const Vec<u8>> = s.entries.iter().map(|e| Arc::as_ptr(&e.key)).collect();
                        keys.dedup();
                        let kb: usize = keys.iter().map(|&k| unsafe { (*k).len() }).sum::<usize>() + s.entries.iter().filter_map(|e| e.delta.as_ref()).map(|d| d.len()).sum::<usize>();
                        let last = s.entries.back().map(|e| e.delta.as_ref().map(|d| d.len()).unwrap_or(e.key.len())).unwrap_or(0);
                        eprintln!("rewind: {} s kept in {} KB (newest {} KB)", s.entries.len(), kb / 1024, last / 1024);
                    }
                }
            })
            .expect("rewind thread");
        Rewind { tx, store, pool, last: 0 }
    }

    /// After each field: take a snapshot when it's time.
    pub fn tick(&mut self, sys: &mut rt::System, field: u64) {
        if field >= self.last + EVERY || field < self.last {
            self.last = field;
            let gen = self.store.lock().unwrap().generation;
            let t = std::time::Instant::now();
            let buf = self.pool.lock().unwrap().pop().unwrap_or_else(|| Vec::with_capacity(64 << 20));
            let raw = sys.save_state_into(buf);
            if std::env::var_os("FSA_STATS").is_some() {
                eprintln!("rewind snapshot: {} KB in {:.2} ms", raw.len() / 1024, t.elapsed().as_secs_f64() * 1e3);
            }
            let _ = self.tx.send((gen, raw));
        }
    }

    /// Seconds that can be rewound.
    pub fn available(&self) -> usize {
        self.store.lock().unwrap().entries.len()
    }

    /// Take the newest snapshot (dropping it): the game as it was about a second earlier
    /// each time. `field` restarts the snapshot clock.
    pub fn pop(&mut self, field: u64) -> Option<Vec<u8>> {
        let mut s = self.store.lock().unwrap();
        s.generation += 1;
        // Keep the oldest snapshot so holding rewind stops there.
        if s.entries.len() < 2 {
            let e = s.entries.back()?;
            return decode(e);
        }
        let e = s.entries.pop_back()?;
        drop(s);
        self.last = field;
        decode(&e)
    }

    /// Forget everything (a different game was loaded).
    pub fn clear(&mut self) {
        let mut s = self.store.lock().unwrap();
        s.generation += 1;
        s.entries.clear();
    }
}

fn decode(e: &Entry) -> Option<Vec<u8>> {
    let mut raw = zstd::stream::decode_all(&e.key[..]).ok()?;
    if let Some(d) = &e.delta {
        let d = zstd::stream::decode_all(&d[..]).ok()?;
        raw.resize(d.len(), 0);
        xor_into(&mut raw, &d);
    }
    Some(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deltas_round_trip() {
        let key: Vec<u8> = (0..100_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let mut later = key.clone();
        later[500] ^= 0x55;
        later[99_999] = 3;
        let k = Arc::new(zstd::bulk::compress(&key, 1).unwrap());
        let mut d = later.clone();
        xor_into(&mut d, &key);
        let e = Entry { key: k.clone(), delta: Some(zstd::bulk::compress(&d, 1).unwrap()) };
        assert_eq!(decode(&e).unwrap(), later);
        assert!(e.delta.as_ref().unwrap().len() < 1000);
        assert_eq!(decode(&Entry { key: k.clone(), delta: None }).unwrap(), key);
        // States of another length (a list in the machine grew or shrank).
        for len in [99_990usize, 100_010] {
            let mut other: Vec<u8> = later.clone();
            other.resize(len, 9);
            let mut d = other.clone();
            xor_into(&mut d, &key);
            let e = Entry { key: k.clone(), delta: Some(zstd::bulk::compress(&d, 1).unwrap()) };
            assert_eq!(decode(&e).unwrap(), other);
        }
    }

    #[test]
    fn rewinds_through_the_thread() {
        // Without a machine: drive the worker with raw bytes directly.
        let mut r = Rewind::new();
        let states: Vec<Vec<u8>> = (0..25u8).map(|i| { let mut v = vec![i; 5000]; v.resize(5000 + i as usize, 7); v }).collect();
        for s in &states {
            let gen = r.store.lock().unwrap().generation;
            r.tx.send((gen, s.clone())).unwrap();
        }
        for _ in 0..200 {
            if r.available() == 25 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(r.available(), 25);
        // Newest first, down to the oldest, which stays.
        for i in (1..25).rev() {
            assert_eq!(r.pop(0).unwrap(), states[i]);
        }
        assert_eq!(r.pop(0).unwrap(), states[0]);
        assert_eq!(r.pop(0).unwrap(), states[0]);
    }
}
