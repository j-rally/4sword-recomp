//! GameCube GX graphics on wgpu.
//!
//! Vertex decode, transform, lighting and texgen run on the CPU (`vertex`, `xform`); per-pixel
//! TEV combiners become generated WGSL (`tev`); the EFB is a GPU render target at an integer
//! multiple of the native 640x528, EFB copies stay on the GPU and are found again by RAM address.

pub mod render;
pub mod tev;
pub mod texture;
pub mod vertex;
pub mod xform;

use hw::gx::{CpState, GpuBackend, VtxFmt};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{mpsc, Arc, Condvar, Mutex};
use vertex::InVertex;
use xform::{OutVertex, ScreenSetup, Xf};

pub use render::{Gfx, GfxStats, PanelLayout, PanelPlace, TexCache};

pub const EFB_W: u32 = 640;
pub const EFB_H: u32 = 528;

/// Width of the game's own screen: it renders and displays a 608x448 picture.
pub const SCREEN_W: u32 = 608;

/// Widescreen: native pixels added on each side of the game's 608-wide screen (0 = original 4:3).
/// 94 makes its 608x448 picture 16:9 (796x448). The game keeps its coordinate space; vertices
/// beyond its edges, which the console would clip, land in the extra area instead.
static WIDE_PAD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Turn widescreen on or off. Call before creating the `Renderer`.
pub fn set_widescreen(on: bool) {
    WIDE_PAD.store(if on { 94 } else { 0 }, std::sync::atomic::Ordering::Relaxed);
}

/// Extra native pixels on each side of the EFB.
pub fn wide_pad() -> u32 {
    WIDE_PAD.load(std::sync::atomic::Ordering::Relaxed)
}

/// Width of the rendered EFB in native pixels (640, or 796 in widescreen).
pub fn efb_w_total() -> u32 {
    match wide_pad() {
        0 => EFB_W,
        p => SCREEN_W + 2 * p,
    }
}

/// GX register state on the emulation thread. Everything that reads guest RAM happens here
/// (vertex fetch, textures, TLUTs, EFB-copy bookkeeping); transform, batching and all GPU
/// recording run on a render thread fed through `Packet`s, so they overlap with emulation.
/// The render thread never writes guest state, so emulation stays deterministic.
pub struct Renderer {
    pub bp: Vec<u32>,
    bp_mask: u32,
    /// TEV colour registers (raw RA/BG pairs) and konst registers.
    creg_raw: [u32; 8],
    kreg_raw: [u32; 8],
    /// Mirror of the render thread's XF state (for texgen counts and draw logging).
    pub xf: Xf,
    pub tmem: Vec<u8>,
    /// The draw state changed since it was last sent.
    pub dirty: bool,
    /// The render thread has an open batch built from the last state sent.
    open: bool,
    last_cull: u8,
    last_ntex: u8,
    pub tc: TexCache,
    gfx: Arc<Mutex<Gfx>>,
    pkt: Packet,
    tx: Option<mpsc::Sender<Packet>>,
    recycle: mpsc::Receiver<Packet>,
    done: Arc<Done>,
    sent: u64,
    worker: Option<std::thread::JoinHandle<()>>,
}

/// Draw state for the batches that follow.
struct DrawState {
    key: tev::ShaderKey,
    regs: render::DrawRegs,
    uni: tev::Uniforms,
    tex: render::TexBind,
    scissor: [u32; 4],
}

enum Cmd {
    /// XF write of `words[off..off+len]` at `addr`.
    Xf { addr: u16, off: u32, len: u32 },
    State(Box<DrawState>),
    /// A primitive of `n` vertices at `verts[off..]`; `lp` is BP 0x22 (line/point size).
    Draw { prim: u8, cull: u8, ntex: u8, scr: (f32, f32), lp: u32, off: u32, n: u32 },
    Copy(render::CopyCmd),
    FreeTex(u64),
    EndField,
}

/// A run of commands with their payloads.
#[derive(Default)]
struct Packet {
    cmds: Vec<Cmd>,
    words: Vec<u32>,
    verts: Vec<InVertex>,
    draws: u32,
}

impl Packet {
    fn clear(&mut self) {
        self.cmds.clear();
        self.words.clear();
        self.verts.clear();
        self.draws = 0;
    }
}

/// Packets the render thread has finished.
#[derive(Default)]
struct Done {
    n: Mutex<u64>,
    cv: Condvar,
}

/// Render-thread state: XF copy, vertex scratch, the current draw state.
struct Back {
    xf: Xf,
    outv: Vec<OutVertex>,
    tri: Vec<OutVertex>,
    /// Triangle-list order of `outv` for triangle primitives (lines/points use `tri`).
    idx: Vec<u32>,
    state: Option<Box<DrawState>>,
    /// The next draw must start a new batch (the state was resent).
    fresh: bool,
    /// Widescreen pan for this field's world draws (from the last field's extent), and the
    /// horizontal extent of this field's world draws so far.
    pan: f32,
    ext: (f32, f32),
}

/// Widescreen: how far to move the field left so the wider view stays within the area's map,
/// whose drawn extent (native pixels) was `ext`. The map is drawn whole and the camera stops
/// at its edges, so at an edge the extra columns would show what lies past it.
fn wide_pan(ext: (f32, f32)) -> f32 {
    let pad = wide_pad() as f32;
    let (l, r) = ext;
    if pad == 0.0 || l > r {
        return 0.0;
    }
    let sw = SCREEN_W as f32;
    if r - l <= sw + 2.0 * pad {
        // Narrower than the view: centre it.
        return ((l + r - sw) / 2.0).round();
    }
    0f32.clamp(l + pad, r - sw - pad).round()
}

/// Vertices a primitive of `n` input vertices becomes as a triangle list.
fn tri_count(prim: u8, n: usize) -> usize {
    match prim {
        0x80 | 0x88 => n / 4 * 6,
        0x90 => n / 3 * 3,
        0x98 | 0xA0 => n.saturating_sub(2) * 3,
        0xA8 => n / 2 * 6,
        0xB0 => n.saturating_sub(1) * 6,
        _ => n * 6,
    }
}

/// The backend handed to `hw::gx::Gx`; shares the renderer with the app.
pub struct GpuHandle(pub Rc<RefCell<Renderer>>);

fn sext11(v: u32) -> i32 {
    ((v << 21) as i32) >> 21
}

/// Fast non-cryptographic hash over bytes.
pub fn hash(b: &[u8]) -> u64 {
    let mut h: u64 = 0x9E37_79B9_7F4A_7C15 ^ b.len() as u64;
    let mut chunks = b.chunks_exact(8);
    for c in &mut chunks {
        let v = u64::from_le_bytes(c.try_into().unwrap());
        h = (h ^ v).wrapping_mul(0xFF51_AFD7_ED55_8CCD).rotate_left(29);
    }
    for &x in chunks.remainder() {
        h = (h ^ x as u64).wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    }
    h ^ (h >> 31)
}

impl Renderer {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue, scale: u32) -> Renderer {
        let tc = TexCache::new(device.clone(), queue.clone(), scale);
        let gfx = Arc::new(Mutex::new(Gfx::new(device, queue, scale, tc.texs.clone(), tc.dummy)));
        let (tx, rx) = mpsc::channel::<Packet>();
        let (rtx, recycle) = mpsc::channel::<Packet>();
        let done = Arc::new(Done::default());
        let (g2, d2) = (gfx.clone(), done.clone());
        let worker = std::thread::Builder::new()
            .name("gx render".into())
            .spawn(move || {
                let mut back = Back { xf: Xf::new(), outv: Vec::new(), tri: Vec::new(), idx: Vec::new(), state: None, fresh: true, pan: 0.0, ext: (f32::MAX, f32::MIN) };
                while let Ok(mut p) = rx.recv() {
                    back.run(&mut g2.lock().unwrap(), &p);
                    p.clear();
                    let _ = rtx.send(p);
                    *d2.n.lock().unwrap() += 1;
                    d2.cv.notify_all();
                }
            })
            .expect("render thread");
        Renderer {
            bp: vec![0; 256],
            bp_mask: 0xFF_FFFF,
            creg_raw: [0; 8],
            kreg_raw: [0; 8],
            xf: Xf::new(),
            tmem: vec![0; 1 << 20],
            dirty: true,
            open: false,
            last_cull: 0,
            last_ntex: 0,
            tc,
            gfx,
            pkt: Packet::default(),
            tx: Some(tx),
            recycle,
            done,
            sent: 0,
            worker: Some(worker),
        }
    }

    /// Hand the commands gathered so far to the render thread.
    fn send(&mut self) {
        if self.pkt.cmds.is_empty() {
            return;
        }
        let next = self.recycle.try_recv().unwrap_or_default();
        let p = std::mem::replace(&mut self.pkt, next);
        if let Some(tx) = &self.tx {
            if tx.send(p).is_ok() {
                self.sent += 1;
            }
        }
    }

    /// Queue frees of textures the cache dropped (after every command that may use them).
    fn drain_freed(&mut self) {
        for id in self.tc.freed.drain(..) {
            self.pkt.cmds.push(Cmd::FreeTex(id));
        }
    }

    /// Wait until the render thread has recorded everything sent so far.
    pub fn sync(&mut self) {
        self.send();
        let mut n = self.done.n.lock().unwrap();
        while *n < self.sent {
            let (g, _) = self.done.cv.wait_timeout(n, std::time::Duration::from_millis(100)).unwrap();
            n = g;
            if self.worker.as_ref().is_none_or(|w| w.is_finished()) && *n < self.sent {
                panic!("render thread stopped");
            }
        }
    }

    /// End of a video field: submit its GPU work and find the texture holding the XFB at
    /// `addr` (id, visible width, height). Call `lock_gfx` before presenting it.
    pub fn end_field(&mut self, ram: &[u8], addr: u32, w: u32, h: u32) -> Option<(u64, u32, u32)> {
        self.pkt.cmds.push(Cmd::EndField);
        self.open = false;
        let r = self.tc.end_field(ram, addr, w, h);
        self.drain_freed();
        self.send();
        r
    }

    /// The GPU side, once everything sent has been recorded (for presenting).
    pub fn lock_gfx(&mut self) -> std::sync::MutexGuard<'_, Gfx> {
        self.sync();
        self.gfx.lock().unwrap()
    }

    /// Read a texture back as RGBA8 (for frame dumps).
    pub fn read_rgba(&mut self, id: u64) -> Option<(u32, u32, Vec<u8>)> {
        self.sync();
        self.tc.read_rgba(id)
    }

    pub fn stats(&mut self) -> GfxStats {
        let mut s = self.tc.stats.clone();
        let g = self.lock_gfx().stats.clone();
        s.batches = g.batches;
        s.flushes = g.flushes;
        s.pipelines = g.pipelines;
        s
    }

    pub fn tex_reg(&self, map: usize, kind: usize) -> u32 {
        let base = if map < 4 { 0x80 } else { 0xA0 };
        self.bp[base + kind * 4 + (map & 3)]
    }

    /// Texcoords carried per vertex (XF numTexGens).
    pub fn ntex(&self) -> u8 {
        self.xf.num_texgens().min(8) as u8
    }
    pub fn genmode(&self) -> u32 {
        self.bp[0x00]
    }

    pub fn shader_key(&self) -> tev::ShaderKey {
        let gm = self.genmode();
        let n = (((gm >> 10) & 15) + 1) as usize;
        let mut k = tev::ShaderKey { nstages: n as u8, ..Default::default() };
        for i in 0..n {
            let tref = self.bp[0x28 + i / 2];
            let tr = if i & 1 == 0 { tref & 0x3FF } else { (tref >> 12) & 0x3FF };
            let ksel = self.bp[0xF6 + i / 2];
            let (kc, ka) = if i & 1 == 0 {
                ((ksel >> 4) & 31, (ksel >> 9) & 31)
            } else {
                ((ksel >> 14) & 31, (ksel >> 19) & 31)
            };
            k.stages[i] = tev::Stage {
                cenv: self.bp[0xC0 + 2 * i] & 0xFF_FFFF,
                aenv: self.bp[0xC1 + 2 * i] & 0xFF_FFFF,
                tref: tr,
                kcsel: kc as u8,
                kasel: ka as u8,
                ind: if no_ind() { 0 } else { self.bp[0x10 + i] & 0x1F_FFFF },
            };
        }
        let nind = if no_ind() { 0 } else { ((gm >> 16) & 7).min(4) };
        k.nind = nind as u8;
        if nind > 0 {
            k.iref = self.bp[0x27] & ((1u32 << (6 * nind)) - 1);
            let ss = (self.bp[0x25] & 0xFFFF) | (self.bp[0x26] & 0xFFFF) << 16;
            k.iss = ss & (u32::MAX >> (32 - 8 * nind));
        }
        for t in 0..4 {
            let a = self.bp[0xF6 + 2 * t];
            let b = self.bp[0xF7 + 2 * t];
            k.swap[t] = ((a & 3) | ((a & 0xC) << 0) | ((b & 3) << 4) | ((b & 0xC) << 4)) as u8;
        }
        let at = self.bp[0xF3];
        k.alpha_test = (((at >> 16) & 7) | (((at >> 19) & 7) << 3) | (((at >> 22) & 3) << 6)) as u8;
        let fog = self.bp[0xF1];
        k.fog = (((fog >> 21) & 7) | (((fog >> 20) & 1) << 3)) as u8;
        let cm0 = self.bp[0x41];
        let cm1 = self.bp[0x42];
        k.const_alpha = cm1 & 0x100 != 0 && cm0 & 1 == 0;
        k
    }

    pub fn uniforms(&self) -> tev::Uniforms {
        let mut u = tev::Uniforms::default();
        for i in 0..4 {
            let (ra, bg) = (self.creg_raw[2 * i], self.creg_raw[2 * i + 1]);
            u.creg[i] = [sext11(ra), sext11(bg >> 12), sext11(bg), sext11(ra >> 12)];
            let (ra, bg) = (self.kreg_raw[2 * i], self.kreg_raw[2 * i + 1]);
            u.kreg[i] = [sext11(ra), sext11(bg >> 12), sext11(bg), sext11(ra >> 12)];
        }
        let at = self.bp[0xF3];
        u.aref = [(at & 255) as i32, ((at >> 8) & 255) as i32, (self.bp[0x42] & 255) as i32, 0];
        let fc = self.bp[0xF2];
        u.fogc = [((fc >> 16) & 255) as i32, ((fc >> 8) & 255) as i32, (fc & 255) as i32, 0];
        let ffloat = |v: u32| f32::from_bits(((v >> 19) & 1) << 31 | ((v >> 11) & 0xFF) << 23 | (v & 0x7FF) << 12);
        u.fogp = [ffloat(self.bp[0xEE]), ffloat(self.bp[0xF1]), (self.bp[0xEF] & 0xFF_FFFF) as f32, (self.bp[0xF0] & 31) as f32];
        for i in 0..8 {
            let s = (self.bp[0x30 + 2 * i] & 0xFFFF) + 1;
            let t = (self.bp[0x31 + 2 * i] & 0xFFFF) + 1;
            u.su[i] = [s as f32, t as f32, 0.0, 0.0];
        }
        for m in 0..8 {
            let img0 = self.tex_reg(m, 2);
            let w = (img0 & 0x3FF) + 1;
            let h = ((img0 >> 10) & 0x3FF) + 1;
            u.invts[m] = [1.0 / w as f32, 1.0 / h as f32, 0.0, 0.0];
        }
        let sx11 = |v: u32| ((v << 21) as i32) >> 21;
        for m in 0..3 {
            let (a, b, c) = (self.bp[0x06 + 3 * m], self.bp[0x07 + 3 * m], self.bp[0x08 + 3 * m]);
            let scale = ((a >> 22) & 3) | ((b >> 22) & 3) << 2 | ((c >> 22) & 3) << 4;
            let sh = 17 - scale as i32;
            u.imtx[2 * m] = [sx11(a), sx11(b), sx11(c), sh];
            u.imtx[2 * m + 1] = [sx11(a >> 11), sx11(b >> 11), sx11(c >> 11), sh];
        }
        u
    }

    /// Scissor rectangle in native EFB pixels: (x0, y0, x1, y1).
    pub fn scissor(&self) -> [u32; 4] {
        let (ox, oy) = self.offsets();
        let tl = self.bp[0x20];
        let br = self.bp[0x21];
        let top = (tl & 0x7FF) as i32 - oy;
        let left = ((tl >> 12) & 0x7FF) as i32 - ox;
        let bottom = (br & 0x7FF) as i32 - oy + 1;
        let right = ((br >> 12) & 0x7FF) as i32 - ox + 1;
        let x0 = left.clamp(0, EFB_W as i32) as u32;
        let y0 = top.clamp(0, EFB_H as i32) as u32;
        let x1 = right.clamp(0, EFB_W as i32) as u32;
        let y1 = bottom.clamp(0, EFB_H as i32) as u32;
        [x0, y0, x1.max(x0), y1.max(y0)]
    }

    fn offsets(&self) -> (i32, i32) {
        let so = self.bp[0x59];
        (((so & 0x3FF) * 2) as i32, (((so >> 10) & 0x3FF) * 2) as i32)
    }

    fn load_tlut(&mut self, ram: &[u8]) {
        let src = ((self.bp[0x64] & 0x1F_FFFF) << 5) as usize & 0x01FF_FFFF;
        let v = self.bp[0x65];
        let dst = ((v & 0x3FF) << 9) as usize;
        let count = (((v >> 10) & 0x7FF) * 32) as usize;
        for i in 0..count {
            let s = src + i;
            let d = (dst + i) & 0xF_FFFF;
            self.tmem[d] = *ram.get(s).unwrap_or(&0);
        }
    }
}

impl Renderer {
    /// Save or load the guest-visible GX state held by the renderer: BP, XF and texture memory.
    /// On load the render thread is sent the full XF state and every cached texture is dropped.
    pub fn snap_state(&mut self, s: &mut snap::Snap) {
        s.section("gfx");
        s.field(&mut self.bp);
        s.field(&mut self.bp_mask);
        s.field(&mut self.creg_raw);
        s.field(&mut self.kreg_raw);
        s.field(&mut self.xf.mem);
        s.field(&mut self.xf.regs);
        s.field(&mut self.tmem);
        if s.is_loading() && s.error().is_none() {
            for (addr, words) in [(0u16, self.xf.mem.to_vec()), (0x1000, self.xf.regs.to_vec())] {
                let off = self.pkt.words.len() as u32;
                self.pkt.words.extend_from_slice(&words);
                self.pkt.cmds.push(Cmd::Xf { addr, off, len: words.len() as u32 });
            }
            self.tc.invalidate_all();
            self.drain_freed();
            self.dirty = true;
            self.open = false;
            self.send();
        }
    }
}

/// Host time spent in the renderer (decode, transform, batching, EFB copies), for profiling.
pub static GFX_NANOS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct Timed(std::time::Instant);
impl Drop for Timed {
    fn drop(&mut self) {
        GFX_NANOS.fetch_add(self.0.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
    }
}

impl GpuBackend for GpuHandle {
    fn snap(&mut self, s: &mut snap::Snap) {
        self.0.borrow_mut().snap_state(s);
    }
    fn load_cp(&mut self, _reg: u8, _val: u32) {}

    fn load_xf(&mut self, addr: u16, data: &[u32]) {
        let mut r = self.0.borrow_mut();
        let r = &mut *r;
        r.xf.write(addr, data);
        let off = r.pkt.words.len() as u32;
        r.pkt.words.extend_from_slice(data);
        r.pkt.cmds.push(Cmd::Xf { addr, off, len: data.len() as u32 });
    }

    fn load_bp(&mut self, ram: &mut [u8], reg: u8, val: u32) {
        let mut r = self.0.borrow_mut();
        let r = &mut *r;
        if reg == 0xFE {
            r.bp_mask = val & 0xFF_FFFF;
            return;
        }
        let old = r.bp[reg as usize];
        let val = (old & !r.bp_mask) | (val & r.bp_mask);
        r.bp_mask = 0xFF_FFFF;
        r.bp[reg as usize] = val;
        match reg {
            0xE0..=0xE7 => {
                let i = (reg - 0xE0) as usize;
                if val & (1 << 23) != 0 {
                    r.kreg_raw[i] = val;
                } else {
                    r.creg_raw[i] = val;
                }
                r.dirty = true;
            }
            0x52 => {
                let c = r.tc.efb_copy(ram, &r.bp, val);
                r.pkt.cmds.push(Cmd::Copy(c));
                r.open = false;
                r.dirty = true;
                r.send();
            }
            0x65 => {
                r.load_tlut(ram);
                r.dirty = true;
            }
            0x45 | 0x46 | 0x47 | 0x48 | 0x49..=0x51 | 0x64 | 0x66 | 0x67 => {}
            _ => r.dirty = true,
        }
    }

    fn draw(&mut self, ram: &[u8], cp: &CpState, prim: u8, vat: u8, count: u16, data: &[u8]) {
        let _t = Timed(std::time::Instant::now());
        let mut rr = self.0.borrow_mut();
        let r = &mut *rr;
        let is_tri = prim < 0xA8;
        let mut cull = if is_tri { ((r.genmode() >> 14) & 3) as u8 } else { 0 };
        if dbg_flag(&CULL_SWAP, "FSA_CULL_SWAP") && (cull == 1 || cull == 2) {
            cull ^= 3;
        }
        let n = count as usize;
        let fmt = VtxFmt::decode(cp, vat as usize);
        let off = r.pkt.verts.len();
        vertex::decode(ram, cp, &fmt, data, n, &mut r.pkt.verts);
        let (ox, oy) = r.offsets();
        if DRAW_LOG.load(std::sync::atomic::Ordering::Relaxed) {
            let mut outv = Vec::new();
            r.xf.transform(&r.pkt.verts[off..], &ScreenSetup { off_x: ox as f32, off_y: oy as f32, pan: 0.0 }, &mut outv);
            r.log_draw(prim, &outv);
        }
        if dbg_flag(&LOG_IND, "FSA_LOG_IND") {
            r.log_ind();
        }
        if cull == 3 || tri_count(prim, n) == 0 {
            r.pkt.verts.truncate(off);
            return;
        }
        let ntex = r.ntex();
        if r.dirty || !r.open || cull != r.last_cull || ntex != r.last_ntex {
            let mut key = r.shader_key();
            key.ntex = ntex;
            let uni = r.uniforms();
            let scissor = r.scissor();
            let regs = render::DrawRegs { cmode0: r.bp[0x41], zmode: r.bp[0x40], pe_ctrl: r.bp[0x43], cull };
            let tex = r.tc.bind_textures(ram, &r.bp, &r.tmem, &key);
            r.drain_freed();
            r.pkt.cmds.push(Cmd::State(Box::new(DrawState { key, regs, uni, tex, scissor })));
            r.dirty = false;
            r.open = true;
            r.last_cull = cull;
            r.last_ntex = ntex;
        }
        let lp = r.bp[0x22];
        r.pkt.cmds.push(Cmd::Draw { prim, cull, ntex, scr: (ox as f32, oy as f32), lp, off: off as u32, n: n as u32 });
        r.pkt.draws += 1;
        if r.pkt.draws >= 48 || r.pkt.verts.len() >= 8192 {
            r.send();
        }
    }
}

impl Renderer {
    fn log_draw(&self, prim: u8, outv: &[OutVertex]) {
        let r = self;
            let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
            for v in outv {
                let (x, y) = (v.pos[0] / v.pos[3], v.pos[1] / v.pos[3]);
                x0 = x0.min(x); x1 = x1.max(x); y0 = y0.min(y); y1 = y1.max(y);
            }
            let to = |x: f32, n: f32| ((x + 1.0) * 0.5 * n) as i32;
            let gm = r.genmode();
            let nst = ((gm >> 10) & 15) + 1;
            let mut st = String::new();
            for i in 0..nst as usize {
                let tref = r.bp[0x28 + i / 2];
                let tr = if i & 1 == 0 { tref & 0x3FF } else { (tref >> 12) & 0x3FF };
                let m = (tr & 7) as usize;
                let tex = if tr & 0x40 != 0 {
                    let img0 = r.tex_reg(m, 2);
                    let img3 = r.tex_reg(m, 5);
                    format!("t{m}@{:06X}f{}{}x{}", (img3 & 0xFF_FFFF) << 5, (img0 >> 20) & 15, (img0 & 0x3FF) + 1, ((img0 >> 10) & 0x3FF) + 1)
                } else { "-".into() };
                st += &format!(" [{i}: {tex} c{:06X} a{:06X}]", r.bp[0xC0 + 2 * i] & 0xFF_FFFF, r.bp[0xC1 + 2 * i] & 0xFF_FFFF);
            }
            let c0 = outv.first().map(|v| v.col0).unwrap_or_default();
            let g = hw::GATHER_PC.load(std::sync::atomic::Ordering::Relaxed);
            let proj: Vec<f32> = (0..6).map(|i| r.xf.regf(0x1020 + i)).collect();
            eprint!("[proj] {} {:?} ", if r.xf.reg(0x1026) != 0 { "ortho" } else { "persp" }, proj);
            eprintln!("[draw] pc {:08X} lr {:08X} p{prim:02X} n{} box {},{}-{},{} cm0 {:06X} cm1 {:06X} z {:02X} at {:06X} col0 {:?} k {:06X}/{:06X} creg {:06X?}{st}",
                g >> 32, g as u32, outv.len(), to(x0, 608.0), to(-y1, 448.0), to(x1, 608.0), to(-y0, 448.0), r.bp[0x41] & 0xFF_FFFF, r.bp[0x42] & 0xFF_FFFF,
                r.bp[0x40] & 0x1F, r.bp[0xF3] & 0xFF_FFFF, c0, r.kreg_raw[0], r.kreg_raw[1], &r.creg_raw[..]);
    }

    fn log_ind(&self) {
        let r = self;
            let gm = r.genmode();
            let nind = (gm >> 16) & 7;
            let nst = ((gm >> 10) & 15) + 1;
            let ind: Vec<u32> = (0..nst as usize).map(|s| r.bp[0x10 + s] & 0x1F_FFFF).collect();
            if nind != 0 || ind.iter().any(|&v| v != 0) {
                let key = format!("nind={nind} imask={:x} cmd={:x?} iref={:x} ss={:x}/{:x} mtx={:x}/{:x}/{:x}",
                    r.bp[0x0F], ind, r.bp[0x27], r.bp[0x25], r.bp[0x26], r.bp[0x06], r.bp[0x07], r.bp[0x08]);
                static SEEN: std::sync::Mutex<Option<std::collections::HashSet<String>>> = std::sync::Mutex::new(None);
                let mut s = SEEN.lock().unwrap();
                if s.get_or_insert_with(Default::default).insert(key.clone()) {
                    eprintln!("[ind] {key}");
                }
            }
    }
}


impl Drop for Renderer {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

impl Back {
    fn run(&mut self, g: &mut Gfx, p: &Packet) {
        for c in &p.cmds {
            match c {
                Cmd::Xf { addr, off, len } => self.xf.write(*addr, &p.words[*off as usize..(*off + *len) as usize]),
                Cmd::State(st) => {
                    self.state = Some(Box::new(DrawState { key: st.key, regs: st.regs, uni: st.uni, tex: st.tex, scissor: st.scissor }));
                    self.fresh = true;
                }
                &Cmd::Draw { prim, cull, ntex, scr, lp, off, n } => {
                    self.draw(g, prim, cull, ntex, scr, lp, &p.verts[off as usize..(off + n) as usize]);
                }
                Cmd::Copy(c) => g.efb_copy(c),
                Cmd::FreeTex(id) => {
                    g.texs.lock().unwrap().remove(id);
                }
                Cmd::EndField => {
                    self.pan = wide_pan(self.ext);
                    self.ext = (f32::MAX, f32::MIN);
                    g.end_field()
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw(&mut self, g: &mut Gfx, prim: u8, cull: u8, ntex: u8, scr: (f32, f32), lp: u32, verts: &[InVertex]) {
        self.outv.clear();
        if let Some((l, r)) = self.xf.transform(verts, &ScreenSetup { off_x: scr.0, off_y: scr.1, pan: self.pan }, &mut self.outv) {
            self.ext = (self.ext.0.min(l), self.ext.1.max(r));
        }
        self.triangulate(prim, lp);
        let added = (self.tri.len() + self.idx.len()) as u32;
        if added == 0 {
            return;
        }
        let voff = if self.idx.is_empty() { g.pack_verts(self.tri.iter(), ntex) } else { g.pack_indexed(&self.outv, &self.idx, ntex) };
        if !self.fresh && g.extend_last(cull, ntex, voff, added) {
            return;
        }
        self.fresh = false;
        let Some(st) = &self.state else { return };
        g.push_batch(st.key, st.regs, st.uni, st.tex, st.scissor, voff, added);
        // Record in moderate chunks so the end of the field has little left to do.
        if g.pending_batches() >= 256 {
            g.flush();
        }
    }

    fn triangulate(&mut self, prim: u8, lp: u32) {
        let v = &self.outv;
        let out = &mut self.tri;
        out.clear();
        let ix = &mut self.idx;
        ix.clear();
        let n = v.len();
        let nu = n as u32;
        match prim {
            0x80 | 0x88 => {
                for q in 0..nu / 4 {
                    let b = q * 4;
                    ix.extend_from_slice(&[b, b + 1, b + 2, b, b + 2, b + 3]);
                }
            }
            0x90 => ix.extend(0..nu / 3 * 3),
            0x98 => {
                for i in 0..nu.saturating_sub(2) {
                    if i & 1 == 0 {
                        ix.extend_from_slice(&[i, i + 1, i + 2]);
                    } else {
                        ix.extend_from_slice(&[i + 1, i, i + 2]);
                    }
                }
            }
            0xA0 => {
                for i in 1..nu.saturating_sub(1) {
                    ix.extend_from_slice(&[0, i, i + 1]);
                }
            }
            0xA8 | 0xB0 => {
                let lw = (lp & 0xFF) as f32 / 6.0;
                let pairs: Vec<(usize, usize)> =
                    if prim == 0xA8 { (0..n / 2).map(|i| (2 * i, 2 * i + 1)).collect() } else { (0..n.saturating_sub(1)).map(|i| (i, i + 1)).collect() };
                for (a, b) in pairs {
                    let (p, q) = (v[a], v[b]);
                    let (pw, qw) = (p.pos[3], q.pos[3]);
                    let hw = efb_w_total() as f32 / 2.0;
                    let dx = (q.pos[0] / qw - p.pos[0] / pw) * hw;
                    let dy = (q.pos[1] / qw - p.pos[1] / pw) * 264.0;
                    let (ox, oy) = if dx.abs() > dy.abs() { (0.0, lw / 2.0 / 264.0) } else { (lw / 2.0 / hw, 0.0) };
                    let off = |mut o: OutVertex, s: f32| {
                        o.pos[0] += ox * s * o.pos[3];
                        o.pos[1] += oy * s * o.pos[3];
                        o
                    };
                    let (p0, p1, q0, q1) = (off(p, -1.0), off(p, 1.0), off(q, -1.0), off(q, 1.0));
                    out.extend_from_slice(&[p0, p1, q1, p0, q1, q0]);
                }
            }
            _ => {
                // points
                let ps = ((lp >> 8) & 0xFF) as f32 / 6.0;
                let hw = efb_w_total() as f32 / 2.0;
                for &p in v.iter() {
                    let (hx, hy) = (ps / 2.0 / hw * p.pos[3], ps / 2.0 / 264.0 * p.pos[3]);
                    let c = |sx: f32, sy: f32| {
                        let mut o = p;
                        o.pos[0] += sx * hx;
                        o.pos[1] += sy * hy;
                        o
                    };
                    let (a, b, cc, d) = (c(-1.0, 1.0), c(1.0, 1.0), c(1.0, -1.0), c(-1.0, -1.0));
                    out.extend_from_slice(&[a, b, cc, a, cc, d]);
                }
            }
        }
    }
}

/// FSA_NO_IND disables indirect texturing (for comparing frames).
fn no_ind() -> bool {
    dbg_flag(&NO_IND, "FSA_NO_IND")
}
static NO_IND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
/// FSA_CULL_SWAP inverts front/back culling (to check the convention visually).
static CULL_SWAP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
/// FSA_LOG_IND logs each distinct indirect-texture setup that is drawn.
static LOG_IND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
fn dbg_flag(v: &std::sync::OnceLock<bool>, name: &str) -> bool {
    *v.get_or_init(|| std::env::var_os(name).is_some())
}
/// Set by the app to log every draw of one field (debugging).
pub static DRAW_LOG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
