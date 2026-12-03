//! The game window: wgpu presentation, frame pacing, input and audio plumbing.

use crate::audio::AudioOut;
use crate::config::Config;
use crate::input::Input;
use crate::net::Net;
use crate::ui::{Canvas, Info, Menu, OnlineInfo};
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
    script: crate::InputScript,
    /// FSA_EXIT_AT: quit after this many fields (automated test runs).
    exit_at: Option<u64>,
    /// FSA_SHOT_EVERY: save the shown frame to dumps/win_NNNNN.png every N fields (tests).
    shot_every: u64,
    shot_threads: Vec<std::thread::JoinHandle<()>>,
    /// FSA_STATS: seconds spent running the game, in end_field, acquiring and presenting; worst field.
    prof: [f64; 5],
    menu: Menu,
    canvas: Canvas,
    /// The online game, if any.
    net: Option<Net>,
    /// A message on the online screen and when it goes away.
    note: Option<(String, u32, Instant)>,
    /// The invite code was put on the clipboard.
    code_copied: bool,
    /// Since when the game has been waiting for the network (for the "Waiting for..." banner).
    stalled_since: Option<Instant>,
    /// The menu was shown for the end of the online session.
    end_shown: bool,
    started: Instant,
    quit: bool,
    /// The ports (players) this PC's controllers play, in controller order.
    my_ports: Vec<u8>,
    /// FSA_NAV="60:menu,70:down,80:accept": menu presses by frame drawn (UI tests).
    nav_script: Vec<(u64, NavStep)>,
    /// The test script pressed fast-forward / holds rewind.
    test_ff: bool,
    test_rewind: bool,
    /// FSA_PRESENT_SHOT: draws at which to save the presented picture.
    present_shots: Vec<u64>,
    draws: u64,
    ui_shot: u64,
    /// Offline: a change of players waiting for the game's menus.
    pending_mask: Option<u8>,
    /// Where config.toml and the netplay key live.
    base: std::path::PathBuf,
    rewind: crate::rewind::Rewind,
    /// Frames until the next step back while rewind is held.
    rewind_wait: u32,
    fast_forward: bool,
    /// The fast-forward button was down last frame.
    ff_held: bool,
    /// A short message at the bottom of the screen and when it goes.
    flash: Option<(String, Instant)>,
    scale: u32,
    wide: bool,
    panel_layout: gfx::PanelLayout,
}

const PLACES: [(&str, gfx::PanelPlace); 3] = [("auto", gfx::PanelPlace::Auto), ("corners", gfx::PanelPlace::Corners), ("bottom", gfx::PanelPlace::Bottom)];
const SIZES: [&str; 3] = ["small", "medium", "large"];

fn panel_layout(cfg: &Config) -> gfx::PanelLayout {
    let place = PLACES.iter().find(|p| p.0.eq_ignore_ascii_case(cfg.get("video.gba_screens"))).map(|p| p.1).unwrap_or_default();
    let size = SIZES.iter().position(|s| s.eq_ignore_ascii_case(cfg.get("video.gba_size"))).unwrap_or(1) as u8;
    gfx::PanelLayout { place, size }
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// "5 min ago" for a save slot file.
fn age(t: std::time::SystemTime) -> String {
    let s = t.elapsed().map(|d| d.as_secs()).unwrap_or(0);
    match s {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", s / 60),
        3600..=86_399 => format!("{} h ago", s / 3600),
        _ => format!("{} days ago", s / 86_400),
    }
}

/// A controller with nothing pressed (sticks centred).
fn idle_pad(connected: bool) -> hw::PadState {
    hw::PadState { connected, buttons: 0, stick_x: 128, stick_y: 128, c_x: 128, c_y: 128, trig_l: 0, trig_r: 0 }
}

/// GBAs for offline play: one player uses a controller, several use one GBA each.
fn gba_mask(players: usize) -> u8 {
    if players < 2 { 0 } else { ((1u32 << players) - 1) as u8 }
}

fn clipboard_get() -> Option<String> {
    arboard::Clipboard::new().ok()?.get_text().ok()
}
fn clipboard_set(s: &str) -> bool {
    arboard::Clipboard::new().and_then(|mut c| c.set_text(s.to_string())).is_ok()
}

/// The player's name for online games.
fn player_name(cfg: &Config) -> String {
    let n = cfg.get("online.name").trim().to_string();
    let n = if n.is_empty() { std::env::var("USERNAME").unwrap_or_default() } else { n };
    let n: String = n.chars().filter(|c| !c.is_control()).take(16).collect();
    if n.trim().is_empty() { "Player".into() } else { n }
}

impl App {
    pub fn new(mut sys: rt::System, cfg: Config, base: std::path::PathBuf) -> App {
        let audio = AudioOut::new(cfg.f32("audio.volume", 1.0).clamp(0.0, 2.0));
        let input = Input::new(&cfg);
        if !input.has_pad() {
            eprintln!("no controller found yet - plug one in or use the keyboard (arrows, X/Z/C/V, Enter)");
        }
        // Several players on this PC: they play with GBAs (unless a test chose the ports).
        if std::env::var_os("FSA_FAKE_GBA").is_none() {
            sys.hw().si.gba_mask = gba_mask(input.local_players);
        }
        App {
            menu: Menu::new(),
            canvas: Canvas::new(1, 1),
            net: None,
            note: None,
            code_copied: false,
            stalled_since: None,
            end_shown: false,
            started: Instant::now(),
            quit: false,
            my_ports: (0..4).collect(),
            nav_script: std::env::var("FSA_NAV").map(|v| parse_nav(&v)).unwrap_or_default(),
            draws: 0,
            test_ff: false,
            test_rewind: false,
            present_shots: {
                let mut v: Vec<u64> = std::env::var("FSA_PRESENT_SHOT").unwrap_or_default().split(',').filter_map(|x| x.trim().parse().ok()).collect();
                v.sort();
                v
            },
            pending_mask: None,
            ui_shot: std::env::var("FSA_UI_SHOT").ok().and_then(|v| v.parse().ok()).unwrap_or(0),
            base,
            rewind: crate::rewind::Rewind::new(),
            rewind_wait: 0,
            fast_forward: false,
            ff_held: false,
            flash: None,
            scale: cfg.u32("video.internal_scale", 4).clamp(1, 8),
            // FSA_WIDE=0/1 overrides the config (tests).
            wide: std::env::var("FSA_WIDE").map(|v| v == "1").unwrap_or_else(|_| cfg.bool("video.widescreen")),
            panel_layout: panel_layout(&cfg),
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
        // FSA_PRESENT_SHOT needs to read the presented picture back.
        let readback = !self.present_shots.is_empty() && caps.usages.contains(wgpu::TextureUsages::COPY_SRC);
        let config = wgpu::SurfaceConfiguration {
            usage: if readback { wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC } else { wgpu::TextureUsages::RENDER_ATTACHMENT },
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

        gfx::set_widescreen(self.wide);
        let r = Rc::new(RefCell::new(gfx::Renderer::new(device.clone(), queue, self.scale)));
        self.sys.hw().gx.backend = Box::new(gfx::GpuHandle(r.clone()));
        self.renderer = Some(r);
        self.gpu = Some(Gpu { window, surface, config, device });
        self.last_field = Instant::now();
    }

    /// Make a new renderer (another resolution or widescreen) and carry the game's graphics
    /// state over to it through a save state.
    fn rebuild_renderer(&mut self) {
        let Some(old) = self.renderer.clone() else { return };
        let state = self.sys.save_state();
        let (device, queue) = {
            let r = old.borrow();
            (r.tc.device.clone(), r.tc.queue.clone())
        };
        gfx::set_widescreen(self.wide);
        let r = Rc::new(RefCell::new(gfx::Renderer::new(device, queue, self.scale)));
        self.sys.hw().gx.backend = Box::new(gfx::GpuHandle(r.clone()));
        self.renderer = Some(r);
        if let Err(e) = self.sys.load_state(state) {
            eprintln!("couldn't carry the game over to the new renderer: {e}");
        }
        self.shown = None;
    }

    fn flash(&mut self, text: &str) {
        eprintln!("[field {}] {text}", self.fields);
        self.flash = Some((text.to_string(), Instant::now() + Duration::from_millis(1800)));
    }

    fn slot_path(&self, k: usize) -> std::path::PathBuf {
        self.base.join("saves").join("states").join(format!("slot{}.state", k + 1))
    }

    /// The emulator functions on buttons: fast-forward and rewind (offline only).
    /// Returns whether rewind is held (the game doesn't run on its own then).
    fn hotkeys(&mut self) -> bool {
        use crate::input::Hot;
        if self.menu.open {
            self.ff_held = self.input.hot_held(Hot::FastForward);
            return false;
        }
        let ff = self.input.hot_held(Hot::FastForward);
        let pressed = (ff && !self.ff_held) || std::mem::take(&mut self.test_ff);
        self.ff_held = ff;
        let rewind = self.input.hot_held(Hot::Rewind) || self.test_rewind;
        if self.net.is_some() {
            if pressed || rewind {
                self.flash("Fast-forward and rewind are off in online games");
            }
            self.fast_forward = false;
            return false;
        }
        if pressed {
            self.fast_forward = !self.fast_forward;
            let speed = self.cfg.u32("game.fast_forward", 3).clamp(2, 8);
            self.flash(&if self.fast_forward { format!("Fast-forward {speed}x") } else { "Normal speed".to_string() });
        }
        if rewind {
            self.fast_forward = false;
            if self.rewind_wait == 0 {
                match self.rewind.pop(self.fields) {
                    Some(raw) => {
                        if let Err(e) = self.sys.load_state(raw) {
                            eprintln!("rewind failed: {e}");
                        }
                        // One field to show where we are (quietly).
                        self.run_field_with(true);
                        self.flash(&format!("Rewinding ({} s left)", self.rewind.available().saturating_sub(1)));
                    }
                    None => self.flash("Nothing to rewind yet"),
                }
                self.rewind_wait = 6;
            } else {
                self.rewind_wait -= 1;
            }
        } else {
            self.rewind_wait = 0;
        }
        rewind
    }

    /// The window caught a button or key for the Controls menu.
    fn bind(&mut self, i: usize, pad: Option<crate::input::Src>, key: Option<KeyCode>) {
        let name = crate::input::BINDABLE[i].1;
        let (section, value) = match (pad, key) {
            (Some(s), _) => ("controller", crate::input::src_name(s).map(str::to_string)),
            (_, Some(k)) => ("keyboard", crate::input::key_name(k)),
            _ => return,
        };
        let Some(value) = value else {
            self.say("That one can't be used: pick another.", crate::ui::RED);
            return;
        };
        // Whatever used it before gets this one's old button (a swap).
        let old = self.cfg.get(&format!("{section}.{name}")).to_string();
        for (_, other) in crate::input::BINDABLE {
            if other != name && self.cfg.get(&format!("{section}.{other}")).eq_ignore_ascii_case(&value) {
                self.cfg.set(&format!("{section}.{other}"), &old);
            }
        }
        self.cfg.set(&format!("{section}.{name}"), &value);
        self.input.load_bindings(&self.cfg);
        self.menu.capture = None;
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

        let local = self.input.poll();
        self.draws += 1;
        while let Some(&(f, n)) = self.nav_script.first() {
            if f > self.draws {
                break;
            }
            match n {
                NavStep::Nav(n) => self.input.push_nav(n),
                NavStep::FastForward => self.test_ff = true,
                NavStep::Rewind(on) => self.test_rewind = on,
            }
            self.nav_script.remove(0);
        }
        let navs = self.input.take_nav();
        let info = self.info();
        let capturing = self.menu.capture;
        for a in self.menu.handle(&navs, &info) {
            self.act(a);
        }
        // Rebinding: the first button or key pressed (the menu button and Esc cancel instead).
        let pads = self.input.take_pressed();
        let keys = self.input.take_keys_pressed();
        if let (Some(i), Some(_)) = (capturing, self.menu.capture) {
            use crate::input::Src;
            use sdl3_sys::gamepad::{SDL_GAMEPAD_BUTTON_BACK, SDL_GAMEPAD_BUTTON_GUIDE};
            let pad = pads.into_iter().find(|s| !matches!(s, Src::Button(b) if *b == SDL_GAMEPAD_BUTTON_BACK || *b == SDL_GAMEPAD_BUTTON_GUIDE));
            let key = keys.into_iter().find(|k| !matches!(k, KeyCode::Escape | KeyCode::F1 | KeyCode::F11));
            if pad.is_some() || key.is_some() {
                self.bind(i, pad, key);
            }
        }
        let rewinding = self.hotkeys();
        // While the menu is open the game gets no buttons (offline it pauses).
        let local = if self.menu.open { std::array::from_fn(|k| idle_pad(k < self.input.local_players)) } else { local };

        let t_run = Instant::now();
        let mut ran = 0;
        if let Some(mut n) = self.net.take() {
            self.my_ports = if n.session.running() { n.session.slots().to_vec() } else { (0..4).collect() };
            // Run the frames that are ready; a guest that fell behind catches up a little faster.
            loop {
                let Some(rec) = n.step(&mut self.sys, &local) else { break };
                Net::apply(&mut self.sys, &rec);
                self.run_field();
                ran += 1;
                if ran >= 3 || n.session.ready_ahead() <= 2 {
                    break;
                }
            }
            if std::mem::take(&mut n.loaded) {
                self.menu.close();
            }
            if n.ended.is_some() && !self.end_shown {
                self.end_shown = true;
                self.menu.show_online();
            }
            if !self.code_copied {
                if let Some(c) = n.code.lock().unwrap().clone() {
                    self.code_copied = true;
                    if clipboard_set(&c) {
                        self.note = Some(("The invite code is on your clipboard: paste it to your friends.".into(), crate::ui::GREEN, Instant::now() + Duration::from_secs(60)));
                    }
                }
            }
            self.net = Some(n);
        } else if !self.menu.open {
            if let Some(m) = self.pending_mask {
                if crate::net::in_menus(&self.sys) {
                    self.sys.hw().si.gba_mask = m;
                    self.pending_mask = None;
                }
            }
            let scripted = self.script.last().map(|f| self.fields <= f).unwrap_or(false);
            let pads = &mut self.sys.hw().pads;
            for k in 0..4 {
                pads[k] = if k < self.input.local_players { local[k] } else { idle_pad(false) };
            }
            // A test script drives the pads until its last entry; the real controller takes over after.
            if scripted {
                self.script.apply(self.fields, &mut self.sys.hw().pads);
            }
            self.my_ports = (0..4).collect();
            if !rewinding {
                let n = if self.fast_forward { self.cfg.u32("game.fast_forward", 3).clamp(2, 8) } else { 1 };
                for _ in 0..n {
                    self.run_field_with(self.fast_forward);
                    self.rewind.tick(&mut self.sys, self.fields);
                }
            }
            ran = 1;
        }
        self.prof[0] += t_run.elapsed().as_secs_f64();
        if ran == 0 && self.net.as_ref().map(|n| n.session.running() && n.ended.is_none()).unwrap_or(false) {
            self.stalled_since.get_or_insert_with(Instant::now);
        } else if ran > 0 {
            self.stalled_since = None;
        }
        let bottom = match &self.net {
            Some(n) => n.waiting_note(&mut self.sys),
            None => self.pending_mask.map(|_| "The new number of players starts at the title screen: save, then quit to the title.".to_string()),
        };
        if self.flash.as_ref().map(|f| f.1 < Instant::now()).unwrap_or(false) {
            self.flash = None;
        }
        let bottom = match &self.flash {
            Some((t, _)) => Some(t.clone()),
            None if self.fast_forward => Some(format!("Fast-forward {}x", self.cfg.u32("game.fast_forward", 3).clamp(2, 8))),
            None => bottom,
        };
        let info = self.info();
        let Some(r) = self.renderer.clone() else { return };
        let t_end = Instant::now();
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
            // This PC's players' GBA screens.
            let mine: Vec<u8> = match &self.net {
                Some(n) if n.session.running() => n.session.slots().to_vec(),
                _ => (0..4).collect(),
            };
            let hw = self.sys.hw();
            let list: Vec<(usize, &[u32])> = hw.si.gba.iter().enumerate().filter(|(p, _)| mine.contains(&(*p as u8))).filter_map(|(p, l)| l.as_ref()?.emu.as_ref().map(|e| (p, &e.frame[..]))).collect();
            gx.panels(&mut enc, vw, &view, g.config.format, g.config.width, g.config.height, &list, self.panel_layout);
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
        // Menu and messages on top.
        let (tw, th) = (g.config.width, g.config.height);
        let scale = (th / 360).max(1);
        let (cw, ch) = (tw / scale, th / scale);
        if (self.canvas.w, self.canvas.h) != (cw, ch) {
            self.canvas = Canvas::new(cw, ch);
        }
        self.canvas.clear();
        let mut drew = self.menu.open;
        self.menu.draw(&mut self.canvas, &info);
        if !self.menu.open {
            drew |= draw_hud(&mut self.canvas, self.net.as_mut(), self.stalled_since, self.started, bottom.as_deref());
        }
        // FSA_UI_SHOT=N: save the overlay every N draws while it shows (UI tests).
        if drew && self.ui_shot > 0 && self.draws % self.ui_shot == 0 {
            let (w, h) = (self.canvas.w, self.canvas.h);
            let px: Vec<u8> = self.canvas.px.iter().flat_map(|&c| [(c >> 16) as u8, (c >> 8) as u8, c as u8, 255]).collect();
            crate::write_png(&format!("dumps/ui_{:05}.png", self.draws), w, h, &px);
        }
        if drew {
            gx.overlay(&mut enc, &view, g.config.format, tw, th, cw, ch, &self.canvas.px);
        }
        // FSA_PRESENT_SHOT=draw,draw,...: save exactly what is shown (tests).
        let shot = (self.present_shots.first() == Some(&self.draws) && g.config.usage.contains(wgpu::TextureUsages::COPY_SRC)).then(|| {
            self.present_shots.remove(0);
            let bpr = (tw * 4).div_ceil(256) * 256;
            let buf = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: (bpr * th) as u64, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
            enc.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo { texture: &tex.texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(bpr), rows_per_image: Some(th) } },
                wgpu::Extent3d { width: tw, height: th, depth_or_array_layers: 1 },
            );
            (buf, bpr)
        });
        queue.submit([enc.finish()]);
        if let Some((buf, bpr)) = shot {
            let slice = buf.slice(..);
            slice.map_async(wgpu::MapMode::Read, |_| {});
            let _ = device.poll(wgpu::PollType::wait_indefinitely());
            if let Ok(data) = slice.get_mapped_range() {
                let bgra = matches!(g.config.format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb);
                let mut px = Vec::with_capacity((tw * th * 4) as usize);
                for y in 0..th {
                    for c in data[(y * bpr) as usize..(y * bpr + tw * 4) as usize].chunks_exact(4) {
                        px.extend_from_slice(&if bgra { [c[2], c[1], c[0], 255] } else { [c[0], c[1], c[2], 255] });
                    }
                }
                crate::write_png(&format!("dumps/present_{:05}.png", self.draws), tw, th, &px);
            }
        }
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

    /// Run one field of the game, then hand its sound, rumble and picture on.
    fn run_field(&mut self) {
        self.run_field_with(false);
    }

    /// `quiet`: no sound or rumble (fast-forward, rewind).
    fn run_field_with(&mut self, quiet: bool) {
        let (xfb, w, h) = self.sys.run_field();
        self.fields += 1;
        {
            let hw = self.sys.hw();
            let rate = hw.io.audio_rate;
            let samples = std::mem::take(&mut hw.io.audio);
            if !quiet {
                self.audio.push(&samples, rate);
            }
            let rumble = hw.si.rumble();
            for (k, &port) in self.my_ports.iter().enumerate().take(4) {
                self.input.set_rumble(k, rumble[port as usize & 3] && !quiet);
            }
        }
        let Some(r) = self.renderer.clone() else { return };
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
    }

    fn info(&mut self) -> Info {
        let binds = crate::input::BINDABLE
            .iter()
            .map(|(what, name)| {
                let get = |s: &str| {
                    let v = self.cfg.get(&format!("{s}.{name}"));
                    if v.is_empty() { "-".to_string() } else { v.to_string() }
                };
                (what.to_string(), get("controller"), get("keyboard"))
            })
            .collect();
        // Save slots are only read while their screen can show.
        let slots = if self.menu.open {
            (0..crate::ui::SLOTS).map(|k| std::fs::metadata(self.slot_path(k)).and_then(|m| m.modified()).map(|t| format!("saved {}", age(t))).unwrap_or_default()).collect()
        } else {
            Vec::new()
        };
        Info {
            online: self.net.as_ref().map(online_info),
            local_players: self.input.local_players,
            controllers: self.input.slot_names(),
            volume: self.audio.volume(),
            fullscreen: self.gpu.as_ref().map(|g| g.window.fullscreen().is_some()).unwrap_or(false),
            note: self.note.as_ref().filter(|x| x.2 > Instant::now()).map(|x| (x.0.clone(), x.1)),
            binds,
            scale: self.scale,
            wide: self.wide,
            gba_layout: capitalise(PLACES.iter().find(|p| p.1 == self.panel_layout.place).map(|p| p.0).unwrap_or("auto")),
            gba_size: capitalise(SIZES[self.panel_layout.size.min(2) as usize]),
            ff_speed: self.cfg.u32("game.fast_forward", 3).clamp(2, 8),
            slots,
            rewind_secs: self.rewind.available(),
        }
    }

    fn say(&mut self, text: &str, colour: u32) {
        eprintln!("{text}");
        self.note = Some((text.to_string(), colour, Instant::now() + Duration::from_secs(20)));
    }

    fn act(&mut self, a: crate::ui::Action) {
        use crate::ui::Action;
        match a {
            Action::Host => {
                let name = player_name(&self.cfg);
                let key = crate::net::host_key(&self.base);
                let local = self.input.local_players as u8;
                self.net = Some(Net::host(&mut self.sys, &name, local, key, self.fields as u32));
                self.code_copied = false;
                self.end_shown = false;
                self.note = None;
            }
            Action::JoinFromClipboard => {
                let Some(code) = clipboard_get() else {
                    self.say("Nothing on the clipboard: copy the invite code your host sent you first.", crate::ui::RED);
                    return;
                };
                let name = player_name(&self.cfg);
                let local = self.input.local_players as u8;
                match Net::join(&mut self.sys, &name, local, &code) {
                    Ok(n) => {
                        self.net = Some(n);
                        self.rewind.clear();
                        self.fast_forward = false;
                        self.end_shown = false;
                        self.note = None;
                    }
                    Err(e) => self.say(&e, crate::ui::RED),
                }
            }
            Action::CopyCode => {
                let code = self.net.as_ref().and_then(|n| n.code.lock().unwrap().clone());
                match code {
                    Some(c) if clipboard_set(&c) => self.say("Copied! Paste the code to your friends.", crate::ui::GREEN),
                    Some(_) => self.say("Couldn't use the clipboard.", crate::ui::RED),
                    None => self.say("No code yet: still getting online.", crate::ui::GOLD),
                }
            }
            Action::Leave => {
                if let Some(n) = self.net.take() {
                    let guest = !n.session.is_host() && n.session.running();
                    drop(n);
                    if guest {
                        self.say("You left. You're still in the host's game here: restart to play your own save file.", crate::ui::GOLD);
                    } else {
                        self.note = None;
                    }
                }
                self.end_shown = false;
            }
            Action::LocalPlayers(k) => {
                if self.net.is_some() {
                    self.say("Leave the online game to change the players on this PC.", crate::ui::GOLD);
                    return;
                }
                self.input.set_local_players(k);
                self.cfg.set("players.local", &k.to_string());
                if std::env::var_os("FSA_FAKE_GBA").is_none() {
                    let m = gba_mask(k);
                    if crate::net::in_menus(&self.sys) {
                        self.sys.hw().si.gba_mask = m;
                        self.pending_mask = None;
                    } else {
                        self.pending_mask = (m != self.sys.hw().si.gba_mask).then_some(m);
                    }
                }
            }
            Action::Fullscreen => self.toggle_fullscreen(),
            Action::Volume(v) => {
                let v = (v * 10.0).round() / 10.0;
                self.audio.set_volume(v);
                self.cfg.set("audio.volume", &format!("{v:.1}"));
            }
            Action::Quit => self.quit = true,
            Action::SaveState(k) => {
                let path = self.slot_path(k);
                let data = crate::write_state_file(&mut self.sys, self.fields as u32);
                let ok = path.parent().map(|d| std::fs::create_dir_all(d).is_ok()).unwrap_or(false) && std::fs::write(&path, data).is_ok();
                if ok {
                    self.say(&format!("Saved to slot {}.", k + 1), crate::ui::GREEN);
                } else {
                    self.say(&format!("Couldn't write {}.", path.display()), crate::ui::RED);
                }
            }
            Action::LoadState(k) => {
                if self.net.is_some() {
                    self.say("Save states can't be loaded in an online game.", crate::ui::GOLD);
                    return;
                }
                let Ok(data) = std::fs::read(self.slot_path(k)) else {
                    self.say(&format!("Slot {} is empty.", k + 1), crate::ui::GOLD);
                    return;
                };
                match crate::read_state_file(&mut self.sys, &data) {
                    Ok(_) => {
                        self.menu.close();
                        self.fast_forward = false;
                        self.flash(&format!("Loaded slot {}", k + 1));
                    }
                    Err(e) => self.say(&format!("Couldn't load slot {}: {e}", k + 1), crate::ui::RED),
                }
            }
            Action::StartBind(_) => {
                self.input.take_pressed();
                self.input.take_keys_pressed();
            }
            Action::ResetControls => {
                let defaults = Config::defaults();
                for (_, name) in crate::input::BINDABLE {
                    for s in ["controller", "keyboard"] {
                        let k = format!("{s}.{name}");
                        self.cfg.set(&k, defaults.get(&k));
                    }
                }
                self.input.load_bindings(&self.cfg);
                self.say("Controls are back to the defaults.", crate::ui::GREEN);
            }
            Action::Scale(s) => {
                if s != self.scale {
                    self.scale = s;
                    self.cfg.set("video.internal_scale", &s.to_string());
                    self.rebuild_renderer();
                }
            }
            Action::Widescreen => {
                self.wide = !self.wide;
                self.cfg.set("video.widescreen", if self.wide { "true" } else { "false" });
                self.rebuild_renderer();
            }
            Action::GbaLayout(d) => {
                let i = PLACES.iter().position(|p| p.1 == self.panel_layout.place).unwrap_or(0) as i32;
                let i = (i + d).rem_euclid(PLACES.len() as i32) as usize;
                self.panel_layout.place = PLACES[i].1;
                self.cfg.set("video.gba_screens", PLACES[i].0);
            }
            Action::GbaSize(d) => {
                let i = (self.panel_layout.size as i32 + d).rem_euclid(SIZES.len() as i32) as usize;
                self.panel_layout.size = i as u8;
                self.cfg.set("video.gba_size", SIZES[i]);
            }
            Action::FastForwardSpeed(s) => self.cfg.set("game.fast_forward", &s.to_string()),
        }
    }

    pub fn done(&self) -> bool {
        self.quit || self.exit_at.map(|n| self.fields >= n).unwrap_or(false)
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
                drop(self.net.take());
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
                        self.input.key_down(k);
                        match k {
                            KeyCode::F11 => self.toggle_fullscreen(),
                            KeyCode::Enter if self.mods.alt_key() => {
                                self.toggle_fullscreen();
                                return;
                            }
                            KeyCode::KeyV if self.mods.control_key() && self.menu.open && self.net.is_none() => self.act(crate::ui::Action::JoinFromClipboard),
                            _ => self.input.key_nav(k),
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

/// A step of an FSA_NAV test script.
#[derive(Clone, Copy, Debug, PartialEq)]
enum NavStep {
    Nav(crate::input::Nav),
    /// Press the fast-forward button.
    FastForward,
    /// Start / stop holding rewind.
    Rewind(bool),
}

fn parse_nav(s: &str) -> Vec<(u64, NavStep)> {
    use crate::input::Nav;
    let mut v: Vec<(u64, NavStep)> = s
        .split(',')
        .filter_map(|it| {
            let (f, k) = it.split_once(':')?;
            let n = match k.trim() {
                "up" => NavStep::Nav(Nav::Up),
                "down" => NavStep::Nav(Nav::Down),
                "left" => NavStep::Nav(Nav::Left),
                "right" => NavStep::Nav(Nav::Right),
                "accept" | "a" => NavStep::Nav(Nav::Accept),
                "back" | "b" => NavStep::Nav(Nav::Back),
                "menu" => NavStep::Nav(Nav::Menu),
                "ff" => NavStep::FastForward,
                "rw+" => NavStep::Rewind(true),
                "rw-" => NavStep::Rewind(false),
                _ => return None,
            };
            Some((f.trim().parse().ok()?, n))
        })
        .collect();
    v.sort_by_key(|x| x.0);
    v
}

fn online_info(n: &Net) -> OnlineInfo {
    let s = &n.session;
    OnlineInfo {
        hosting: s.is_host(),
        code: n.code.lock().unwrap().clone(),
        status: n.status.lock().unwrap().clone(),
        roster: s.roster().into_iter().map(|p| (p.slot, p.name, p.online)).collect(),
        my_slots: s.slots().to_vec(),
        ping: s.ping(),
        delay: s.delay(),
        running: s.running(),
        ended: n.ended.clone(),
    }
}

/// Messages over the game: who joined or left, waiting for the network, the menu hint.
/// Returns whether anything was drawn.
fn draw_hud(c: &mut Canvas, net: Option<&mut Net>, stalled: Option<Instant>, started: Instant, bottom: Option<&str>) -> bool {
    use crate::ui::{DIM, GOLD, WHITE};
    let mut drew = false;
    let now = Instant::now();
    let w = c.w as i32;
    if let Some(t) = bottom {
        let tw = Canvas::text_width(t, 1);
        let y = c.h as i32 - 22;
        c.panel(w / 2 - tw / 2 - 8, y - 4, tw + 16, 16, 0xC0_10_14_20, 0xC0_50_60_80);
        c.text_centered(w / 2, y, t, 1, GOLD);
        drew = true;
    }
    if started.elapsed() < Duration::from_secs(8) {
        let t = "Menu: View / Back button or Esc";
        let tw = Canvas::text_width(t, 1);
        c.panel(w - tw - 20, 6, tw + 12, 16, 0xC0_10_14_20, 0xC0_50_60_80);
        c.text(w - tw - 14, 10, t, 1, DIM);
        drew = true;
    }
    let Some(n) = net else { return drew };
    n.toasts.retain(|t| t.until > now);
    let mut y = 8;
    for t in &n.toasts {
        let tw = Canvas::text_width(&t.text, 1);
        c.panel(w / 2 - tw / 2 - 8, y - 4, tw + 16, 16, 0xD0_10_14_20, 0xD0_50_60_80);
        c.text_centered(w / 2, y, &t.text, 1, WHITE);
        y += 18;
        drew = true;
    }
    if let Some(t) = stalled {
        if t.elapsed() > Duration::from_millis(600) {
            let who = n.session.waiting_for();
            let sending = n.session.sending_to();
            let msg = if !sending.is_empty() {
                format!("Sending the game to {}...", sending.join(", "))
            } else if !n.session.is_host() {
                "Waiting for the host...".to_string()
            } else if who.is_empty() {
                "Waiting...".to_string()
            } else {
                format!("Waiting for {}...", who.join(", "))
            };
            let tw = Canvas::text_width(&msg, 2);
            let y = c.h as i32 / 2 - 10;
            c.panel(w / 2 - tw / 2 - 12, y - 8, tw + 24, 32, 0xE0_10_14_20, 0xFF_50_60_80);
            c.text_centered(w / 2, y, &msg, 2, GOLD);
            drew = true;
        }
    }
    if !n.session.running() && n.ended.is_none() {
        let msg = n.status.lock().unwrap().clone();
        c.text(8, c.h as i32 - 14, &msg, 1, GOLD);
        drew = true;
    }
    drew
}

pub fn run(sys: rt::System, cfg: Config, base: std::path::PathBuf) {
    let el = EventLoop::new().expect("event loop");
    el.set_control_flow(ControlFlow::Poll);
    let mut app = App::new(sys, cfg, base);
    el.run_app(&mut app).expect("run");
}
