//! Audio output: game samples (32/48 kHz) resampled to the device rate, with the playback rate
//! nudged by up to 0.5% to keep the buffer level steady (absorbs video/audio clock drift).

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

struct Queue {
    buf: VecDeque<[f32; 2]>,
    src_rate: f64,
    pos: f64,
    volume: f32,
    primed: bool,
    last: [f32; 2],
    underruns: u64,
}

pub struct AudioOut {
    _stream: Option<cpal::Stream>,
    q: Arc<Mutex<Queue>>,
    #[allow(dead_code)]
    pub out_rate: u32,
}

const TARGET_SEC: f64 = 0.06;

impl AudioOut {
    pub fn new(volume: f32) -> AudioOut {
        let q = Arc::new(Mutex::new(Queue {
            buf: VecDeque::with_capacity(48000),
            src_rate: 32000.0,
            pos: 0.0,
            volume,
            primed: false,
            last: [0.0; 2],
            underruns: 0,
        }));
        let (stream, out_rate) = match Self::open(q.clone()) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("audio: no output device ({e}); continuing without sound");
                (None, 48000)
            }
        };
        AudioOut { _stream: stream, q, out_rate }
    }

    fn open(q: Arc<Mutex<Queue>>) -> Result<(Option<cpal::Stream>, u32), String> {
        let host = cpal::default_host();
        let dev = host.default_output_device().ok_or("no default device")?;
        let sc = dev.default_output_config().map_err(|e| e.to_string())?;
        let fmt = sc.sample_format();
        let cfg = sc.config();
        let rate = cfg.sample_rate;
        let ch = cfg.channels as usize;
        let err = |e| eprintln!("audio error: {e}");
        let stream = match fmt {
            cpal::SampleFormat::F32 => dev.build_output_stream::<f32, _, _>(
                cfg,
                move |out, _| fill(&q, out, ch, rate, |v| v),
                err,
                None,
            ),
            cpal::SampleFormat::I16 => dev.build_output_stream::<i16, _, _>(
                cfg,
                move |out, _| fill(&q, out, ch, rate, |v| (v * 32767.0) as i16),
                err,
                None,
            ),
            other => return Err(format!("unsupported sample format {other:?}")),
        }
        .map_err(|e| e.to_string())?;
        stream.play().map_err(|e| e.to_string())?;
        Ok((Some(stream), rate))
    }

    /// Interleaved stereo i16 samples from the game.
    pub fn push(&self, s: &[i16], rate: u32) {
        let mut q = self.q.lock().unwrap();
        if rate != 0 {
            q.src_rate = rate as f64;
        }
        for p in s.chunks_exact(2) {
            q.buf.push_back([p[0] as f32 / 32768.0, p[1] as f32 / 32768.0]);
        }
        // Never let latency grow without bound (e.g. after a stall).
        let max = (q.src_rate * TARGET_SEC * 4.0) as usize;
        while q.buf.len() > max {
            q.buf.pop_front();
        }
    }

    pub fn volume(&self) -> f32 {
        self.q.lock().unwrap().volume
    }
    pub fn set_volume(&self, v: f32) {
        self.q.lock().unwrap().volume = v;
    }

    pub fn underruns(&self) -> u64 {
        self.q.lock().unwrap().underruns
    }
}

fn fill<T: Copy>(q: &Mutex<Queue>, out: &mut [T], ch: usize, out_rate: u32, conv: impl Fn(f32) -> T) {
    let mut q = q.lock().unwrap();
    let target = q.src_rate * TARGET_SEC;
    if !q.primed && q.buf.len() as f64 >= target {
        q.primed = true;
    }
    let fill = q.buf.len() as f64;
    let adj = (1.0 + (fill - target) / target * 0.005).clamp(0.995, 1.005);
    let step = q.src_rate / out_rate as f64 * adj;
    let vol = q.volume;
    for frame in out.chunks_mut(ch) {
        let s = if q.primed && q.buf.len() >= 2 {
            let a = q.buf[0];
            let b = q.buf[1];
            let t = q.pos as f32;
            let s = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
            q.pos += step;
            while q.pos >= 1.0 && q.buf.len() >= 2 {
                q.buf.pop_front();
                q.pos -= 1.0;
            }
            q.last = s;
            s
        } else {
            if q.primed {
                q.underruns += 1;
                q.primed = false;
            }
            // Fade the held sample to silence to avoid clicks.
            q.last = [q.last[0] * 0.995, q.last[1] * 0.995];
            q.last
        };
        for (c, o) in frame.iter_mut().enumerate() {
            *o = conv(s[c.min(1)] * vol);
        }
    }
}
