//! The game window: wgpu presentation, frame pacing, input and audio plumbing.

use crate::audio::AudioOut;
use crate::config::Config;
use crate::input::Input;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
use winit::window::{Fullscreen, Window, WindowId};

/// NTSC field rate.
const FIELD_HZ: f64 = 59.94;

struct Gpu {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    device: wgpu::Device,
}

pub struct App {
    sys: rt::System,
    cfg: Config,
    renderer: Option<Rc<RefCell<gfx::Renderer>>>,
    gpu: Option<Gpu>,
    audio: AudioOut,
    input: Input,
    mods: ModifiersState,
    shown: Option<(u64, u32, u32)>,
    last_field: Instant,
    vsync_locked: bool,
    fields: u64,
    stat_t: Instant,
    stat_fields: u64,
    last_flush: Instant,
    /// FSA_INPUT test script (field, pad) - overrides the controller while set.
    script: Vec<(u64, hw::PadState)>,
    /// FSA_EXIT_AT: quit after this many fields (automated test runs).
    exit_at: Option<u64>,
    /// FSA_SHOT_EVERY: save the shown frame to dumps/win_NNNNN.png every N fields (tests).
    shot_every: u64,
    shot_threads: Vec<std::thread::JoinHandle<()>>,
    /// FSA_STATS: seconds spent running the game, in end_field, acquiring and presenting; worst field.
    prof: [f64; 5],
}

impl App {
    pub fn new(sys: rt::System, cfg: Config) -> App {
        let audio = AudioOut::new(cfg.f32("audio.volume", 1.0).clamp(0.0, 2.0));
        let input = Input::new(&cfg);
        if !input.has_pad() {
            eprintln!("no controller found yet - plug one in or use the keyboard (arrows, X/Z/C/V, Enter)");
        }
        App {
            sys,
            cfg,
            renderer: None,
            gpu: None,
            audio,
            input,
            mods: ModifiersState::empty(),
            shown: None,
            last_field: Instant::now(),
            vsync_locked: false,
            fields: std::env::var("FSA_SKIP").ok().and_then(|v| v.parse().ok()).unwrap_or(0),
            stat_t: Instant::now(),
            stat_fields: 0,
            last_flush: Instant::now(),
            script: std::env::var("FSA_INPUT").map(|s| crate::parse_input_script(&s)).unwrap_or_default(),
            exit_at: std::env::var("FSA_EXIT_AT").ok().and_then(|v| v.parse().ok()),
            shot_threads: Vec::new(),
            prof: [0.0; 5],
            shot_every: std::env::var("FSA_SHOT_EVERY").ok().and_then(|v| v.parse().ok()).unwrap_or(0),
        }
    }

    fn init_gpu(&mut self, el: &ActiveEventLoop) {
        let fullscreen = self.cfg.bool("video.fullscreen");
        let mut attrs = Window::default_attributes()
            .with_title("The Legend of Zelda: Four Swords Adventures")
            .with_inner_size(winit::dpi::LogicalSize::new(1280.0, 960.0));
        if fullscreen {
            attrs = attrs.with_fullscreen(Some(Fullscreen::Borderless(None)));
        }
        let window = Arc::new(el.create_window(attrs).expect("create window"));
        window.set_cursor_visible(!fullscreen);
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let surface = instance.create_surface(window.clone()).expect("create surface");
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: Some(&surface),
            apply_limit_buckets: false,
        }))
        .expect("no suitable GPU");
        eprintln!("GPU: {} ({:?})", adapter.get_info().name, adapter.get_info().backend);
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).expect("GPU device");
        let size = window.inner_size();
        let caps = surface.get_capabilities(&adapter);
        // The game's colours are already gamma-encoded: present through a non-sRGB format.
        let format = caps.formats.iter().copied().find(|f| !f.is_srgb()).unwrap_or(caps.formats[0]);
        let vsync = self.cfg.bool("video.vsync");
        // Lock one game field to one display refresh only when the display runs at ~60 Hz.
        // Faster displays (120/144 Hz) are fed without blocking (tear-free mailbox) and the
        // game is timed at 59.94 Hz by the clock.
        let hz = window.current_monitor().and_then(|m| m.refresh_rate_millihertz()).unwrap_or(60_000) as f64 / 1000.0;
        let locked = vsync && (59.0..61.0).contains(&hz);
        let present_mode = if locked {
            wgpu::PresentMode::Fifo
        } else if caps.present_modes.contains(&wgpu::PresentMode::Mailbox) {
            wgpu::PresentMode::Mailbox
        } else {
            wgpu::PresentMode::Immediate
        };
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode,
            desired_maximum_frame_latency: 1,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        surface.configure(&device, &config);
        self.vsync_locked = locked;
        eprintln!("display {}x{} @ {hz:.2} Hz, {:?}, {}", size.width, size.height, present_mode, if locked { "one field per refresh" } else { "timed at 59.94 Hz" });

        let scale = self.cfg.u32("video.internal_scale", 4).clamp(1, 8);
        // FSA_WIDE=0/1 overrides the config (tests).
        let wide = std::env::var("FSA_WIDE").map(|v| v == "1").unwrap_or_else(|_| self.cfg.bool("video.widescreen"));
        gfx::set_widescreen(wide);
        let r = Rc::new(RefCell::new(gfx::Renderer::new(device.clone(), queue, scale)));
        self.sys.hw().gx.backend = Box::new(gfx::GpuHandle(r.clone()));
        self.renderer = Some(r);
        self.gpu = Some(Gpu { window, surface, config, device });
        self.last_field = Instant::now();
    }

    fn toggle_fullscreen(&mut self) {
        if let Some(g) = &self.gpu {
            let fs = g.window.fullscreen().is_none();
            g.window.set_fullscreen(if fs { Some(Fullscreen::Borderless(None)) } else { None });
            g.window.set_cursor_visible(!fs);
        }
    }

    fn frame(&mut self) {
        // Pace: one field per vsync on a 60 Hz display, otherwise by the clock.
        let period = Duration::from_secs_f64(1.0 / FIELD_HZ);
        let min = if self.vsync_locked { Duration::from_secs_f64(1.0 / 66.0) } else { period };
        let mut now = Instant::now();
        let el = now - self.last_field;
        if el < min {
            let rem = min - el;
            if rem > Duration::from_millis(2) {
                std::thread::sleep(rem - Duration::from_millis(2));
            }
            while Instant::now() - self.last_field < min {
                std::hint::spin_loop();
            }
            now = Instant::now();
        }
        // Carry up to ~4 fields of debt so a few slow fields are caught up (the audio buffer holds
        // 60 ms) instead of permanently slowing the game; after a long stall, start afresh.
        self.last_field = if now - self.last_field > period * 10 { now } else { (self.last_field + min).max(now - period * 4) };

        // Input -> pad 1
        let mut pad = self.input.poll();
        // A test script drives the pad until its last entry; the real controller takes over after.
        if self.script.last().map(|(f, _)| self.fields <= *f).unwrap_or(false) {
            if let Some((_, p)) = self.script.iter().rev().find(|(f, _)| *f <= self.fields) {
                pad = *p;
            }
        }
        self.sys.hw().pads[0] = pad;

        // Run one field of the game.
        let t_run = Instant::now();
        let (xfb, w, h) = self.sys.run_field();
        self.prof[0] += t_run.elapsed().as_secs_f64();
        self.fields += 1;
        {
            let hw = self.sys.hw();
            let rate = hw.io.audio_rate;
            let samples = std::mem::take(&mut hw.io.audio);
            self.audio.push(&samples, rate);
            let rumble = hw.si.rumble()[0];
            self.input.set_rumble(rumble);
        }
        let Some(r) = self.renderer.clone() else { return };
        let t_end = Instant::now();
        {
            let ram = &self.sys.cpu.ram[..cpu::RAM_SIZE];
            if let Some(s) = r.borrow_mut().end_field(ram, xfb, w, h) {
                self.shown = Some(s);
            }
        }
        if self.shot_every > 0 && self.fields % self.shot_every == 0 {
            if let Some((id, _, _)) = self.shown {
                if let Some((tw, th, px)) = r.borrow_mut().read_rgba(id) {
                    let path = format!("dumps/win_{:05}.png", self.fields);
                    self.shot_threads.retain(|t| !t.is_finished());
                    self.shot_threads.push(std::thread::spawn(move || crate::write_png(&path, tw, th, &px)));
                }
            }
        }

        self.prof[1] += t_end.elapsed().as_secs_f64();
        // Present
        let t_acq = Instant::now();
        let Some(g) = &mut self.gpu else { return };
        let tex = match g.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => return,
            _ => {
                g.surface.configure(&g.device, &g.config);
                return;
            }
        };
        self.prof[2] += t_acq.elapsed().as_secs_f64();
        let t_pres = Instant::now();
        let view = tex.texture.create_view(&Default::default());
        let mut rr = r.borrow_mut();
        let (device, queue) = (rr.tc.device.clone(), rr.tc.queue.clone());
        let mut gx = rr.lock_gfx();
        let mut enc = device.create_command_encoder(&Default::default());
        if let Some((id, vw, vh)) = self.shown {
            gx.blit(&mut enc, id, vw, vh, &view, g.config.format, g.config.width, g.config.height);
            let hw = self.sys.hw();
            let list: Vec<(usize, &[u32])> = hw.si.gba.iter().enumerate().filter_map(|(p, l)| l.as_ref()?.emu.as_ref().map(|e| (p, &e.frame[..]))).collect();
            gx.panels(&mut enc, vw, &view, g.config.format, g.config.width, g.config.height, &list);
        } else {
            drop(enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            }));
        }
        queue.submit([enc.finish()]);
        g.window.pre_present_notify();
        queue.present(tex);
        drop(gx);
        drop(rr);
        self.prof[3] += t_pres.elapsed().as_secs_f64();
        self.prof[4] = self.prof[4].max(t_run.elapsed().as_secs_f64());

        // Save the memory card a few seconds after it was written.
        if self.last_flush.elapsed() > Duration::from_secs(3) {
            self.flush_card();
            self.last_flush = Instant::now();
        }
        self.stat_fields += 1;
        let stat_secs = std::env::var("FSA_STATS").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(5.0);
        if std::env::var_os("FSA_STATS").is_some() && self.stat_t.elapsed().as_secs_f64() > stat_secs {
            let s = self.stat_t.elapsed().as_secs_f64();
            let n = self.stat_fields.max(1) as f64;
            let pr = self.prof;
            eprintln!(
                "field {}: {:.2} fields/s, audio underruns {} | ms/field: game {:.2}, end_field {:.2}, acquire {:.2}, present {:.2}; worst {:.2}",
                self.fields, self.stat_fields as f64 / s, self.audio.underruns(), pr[0] * 1e3 / n, pr[1] * 1e3 / n, pr[2] * 1e3 / n, pr[3] * 1e3 / n, pr[4] * 1e3
            );
            self.prof = [0.0; 5];
            self.stat_t = Instant::now();
            self.stat_fields = 0;
        }
    }

    pub fn done(&self) -> bool {
        self.exit_at.map(|n| self.fields >= n).unwrap_or(false)
    }

    fn flush_card(&mut self) {
        if let Some(c) = &mut self.sys.hw().exi.card_a {
            c.flush();
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.gpu.is_none() {
            self.init_gpu(el);
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, ev: WindowEvent) {
        match ev {
            WindowEvent::CloseRequested => {
                self.flush_card();
                el.exit();
            }
            WindowEvent::Resized(sz) => {
                if let Some(g) = &mut self.gpu {
                    g.config.width = sz.width.max(1);
                    g.config.height = sz.height.max(1);
                    g.surface.configure(&g.device, &g.config);
                }
            }
            WindowEvent::ModifiersChanged(m) => self.mods = m.state(),
            WindowEvent::Focused(false) => self.input.keys.clear(),
            WindowEvent::KeyboardInput { event, .. } => {
                if let PhysicalKey::Code(k) = event.physical_key {
                    let down = event.state == ElementState::Pressed;
                    if down && !event.repeat {
                        match k {
                            KeyCode::F11 => self.toggle_fullscreen(),
                            KeyCode::Enter if self.mods.alt_key() => {
                                self.toggle_fullscreen();
                                return;
                            }
                            KeyCode::Escape => {
                                if self.gpu.as_ref().map(|g| g.window.fullscreen().is_some()).unwrap_or(false) {
                                    self.toggle_fullscreen();
                                }
                            }
                            _ => {}
                        }
                    }
                    if down {
                        self.input.keys.insert(k);
                    } else {
                        self.input.keys.remove(&k);
                    }
                }
            }
            WindowEvent::RedrawRequested => {
                self.frame();
                if self.done() {
                    self.flush_card();
                    for t in self.shot_threads.drain(..) {
                        let _ = t.join();
                    }
                    el.exit();
                    return;
                }
                if let Some(g) = &self.gpu {
                    g.window.request_redraw();
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _el: &ActiveEventLoop) {
        if let Some(g) = &self.gpu {
            g.window.request_redraw();
        }
    }

    fn exiting(&mut self, _el: &ActiveEventLoop) {
        self.flush_card();
    }
}

pub fn run(sys: rt::System, cfg: Config) {
    let el = EventLoop::new().expect("event loop");
    el.set_control_flow(ControlFlow::Poll);
    let mut app = App::new(sys, cfg);
    el.run_app(&mut app).expect("run");
}
