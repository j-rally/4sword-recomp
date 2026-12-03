//! Controllers (through SDL3: Xbox, PlayStation, Switch, GameCube adapters, most USB and
//! Bluetooth pads) and the keyboard -> GameCube pad.

use crate::config::Config;
use hw::PadState;
use sdl3_sys::gamepad::*;
use sdl3_sys::joystick::SDL_JoystickID;
use std::collections::HashSet;
use std::ffi::CStr;
use winit::keyboard::KeyCode;

const GC_LEFT: u16 = 0x0001;
const GC_RIGHT: u16 = 0x0002;
const GC_DOWN: u16 = 0x0004;
const GC_UP: u16 = 0x0008;
const GC_Z: u16 = 0x0010;
const GC_R: u16 = 0x0020;
const GC_L: u16 = 0x0040;
const GC_A: u16 = 0x0100;
const GC_B: u16 = 0x0200;
const GC_X: u16 = 0x0400;
const GC_Y: u16 = 0x0800;
const GC_START: u16 = 0x1000;

/// GameCube buttons that can be remapped, with their config names.
pub const MAPPABLE: [(&str, u16); 8] = [("A", GC_A), ("B", GC_B), ("X", GC_X), ("Y", GC_Y), ("Z", GC_Z), ("Start", GC_START), ("L", GC_L), ("R", GC_R)];

/// Emulator functions on a button: fast-forward (press to switch on/off) and rewind (hold).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hot {
    FastForward,
    Rewind,
}

/// Everything that can be bound in the Controls menu: (label, config name).
pub const BINDABLE: [(&str, &str); 10] = [
    ("A", "A"),
    ("B", "B"),
    ("X", "X"),
    ("Y", "Y"),
    ("Z", "Z"),
    ("Start", "Start"),
    ("L", "L"),
    ("R", "R"),
    ("Fast-forward", "fast_forward"),
    ("Rewind (hold)", "rewind"),
];

/// A controller input that can play a GameCube button (named the Xbox way: A is the bottom face
/// button on every controller, Cross on a PlayStation pad, B on a Switch pad).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Src {
    Button(SDL_GamepadButton),
    LeftTrigger,
    RightTrigger,
}

const SRC_NAMES: [(&str, Src); 16] = [
    ("A", Src::Button(SDL_GAMEPAD_BUTTON_SOUTH)),
    ("B", Src::Button(SDL_GAMEPAD_BUTTON_EAST)),
    ("X", Src::Button(SDL_GAMEPAD_BUTTON_WEST)),
    ("Y", Src::Button(SDL_GAMEPAD_BUTTON_NORTH)),
    ("LB", Src::Button(SDL_GAMEPAD_BUTTON_LEFT_SHOULDER)),
    ("RB", Src::Button(SDL_GAMEPAD_BUTTON_RIGHT_SHOULDER)),
    ("LT", Src::LeftTrigger),
    ("RT", Src::RightTrigger),
    ("Back", Src::Button(SDL_GAMEPAD_BUTTON_BACK)),
    ("Start", Src::Button(SDL_GAMEPAD_BUTTON_START)),
    ("LS", Src::Button(SDL_GAMEPAD_BUTTON_LEFT_STICK)),
    ("RS", Src::Button(SDL_GAMEPAD_BUTTON_RIGHT_STICK)),
    ("DPadUp", Src::Button(SDL_GAMEPAD_BUTTON_DPAD_UP)),
    ("DPadDown", Src::Button(SDL_GAMEPAD_BUTTON_DPAD_DOWN)),
    ("DPadLeft", Src::Button(SDL_GAMEPAD_BUTTON_DPAD_LEFT)),
    ("DPadRight", Src::Button(SDL_GAMEPAD_BUTTON_DPAD_RIGHT)),
];

/// The config name of a controller input (None: it can't be bound).
pub fn src_name(s: Src) -> Option<&'static str> {
    SRC_NAMES.iter().find(|(_, x)| *x == s).map(|(n, _)| *n)
}

pub fn src(name: &str) -> Option<Src> {
    let n = name.to_ascii_lowercase();
    let n = match n.as_str() {
        "view" | "select" => "back",
        "menu" => "start",
        other => other,
    };
    SRC_NAMES.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, s)| *s)
}

pub fn key(name: &str) -> Option<KeyCode> {
    let n = name.to_ascii_lowercase();
    if n.len() == 1 {
        let c = n.as_bytes()[0];
        if c.is_ascii_lowercase() {
            return Some(LETTERS[(c - b'a') as usize]);
        }
        if c.is_ascii_digit() {
            return Some(DIGITS[(c - b'0') as usize]);
        }
    }
    Some(match n.as_str() {
        "space" => KeyCode::Space,
        "enter" | "return" => KeyCode::Enter,
        "shift" | "lshift" => KeyCode::ShiftLeft,
        "rshift" => KeyCode::ShiftRight,
        "ctrl" | "lctrl" => KeyCode::ControlLeft,
        "tab" => KeyCode::Tab,
        "backspace" => KeyCode::Backspace,
        _ => return None,
    })
}

const LETTERS: [KeyCode; 26] = {
    use KeyCode::*;
    [KeyA, KeyB, KeyC, KeyD, KeyE, KeyF, KeyG, KeyH, KeyI, KeyJ, KeyK, KeyL, KeyM, KeyN, KeyO, KeyP, KeyQ, KeyR, KeyS, KeyT, KeyU, KeyV, KeyW, KeyX, KeyY, KeyZ]
};

const DIGITS: [KeyCode; 10] = {
    use KeyCode::*;
    [Digit0, Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9]
};

/// The config name of a key that can be bound (letters, digits and a few others).
pub fn key_name(k: KeyCode) -> Option<String> {
    if let Some(i) = LETTERS.iter().position(|&l| l == k) {
        return Some(((b'A' + i as u8) as char).to_string());
    }
    if let Some(i) = DIGITS.iter().position(|&l| l == k) {
        return Some(((b'0' + i as u8) as char).to_string());
    }
    Some(
        match k {
            KeyCode::Space => "Space",
            KeyCode::Enter => "Enter",
            KeyCode::ShiftLeft => "Shift",
            KeyCode::ShiftRight => "RShift",
            KeyCode::ControlLeft => "Ctrl",
            KeyCode::Tab => "Tab",
            KeyCode::Backspace => "Backspace",
            _ => return None,
        }
        .to_string(),
    )
}

/// Menu navigation from any controller or the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nav {
    Up,
    Down,
    Left,
    Right,
    Accept,
    Back,
    /// The menu button (View/Back/Share/Minus on a controller, Esc on the keyboard).
    Menu,
}

/// An open SDL gamepad.
struct Pad {
    id: SDL_JoystickID,
    gp: *mut SDL_Gamepad,
    name: String,
    /// A GameCube controller (on an adapter): its buttons play by their printed names.
    gamecube: bool,
    /// Buttons down last poll (bit per SDL button), for presses.
    held: u32,
    trig_held: [bool; 2],
    stick_dir: Option<Nav>,
}

impl Pad {
    fn button(&self, b: SDL_GamepadButton) -> bool {
        unsafe { SDL_GetGamepadButton(self.gp, b) }
    }
    fn axis(&self, a: SDL_GamepadAxis) -> f32 {
        let v = unsafe { SDL_GetGamepadAxis(self.gp, a) } as f32;
        (v / 32767.0).clamp(-1.0, 1.0)
    }
    /// The SDL button with this printed label (for GameCube controllers).
    fn labelled(&self, l: SDL_GamepadButtonLabel) -> Option<SDL_GamepadButton> {
        [SDL_GAMEPAD_BUTTON_SOUTH, SDL_GAMEPAD_BUTTON_EAST, SDL_GAMEPAD_BUTTON_WEST, SDL_GAMEPAD_BUTTON_NORTH]
            .into_iter()
            .find(|&b| unsafe { SDL_GetGamepadButtonLabel(self.gp, b) } == l)
    }
}

impl Drop for Pad {
    fn drop(&mut self) {
        unsafe { SDL_CloseGamepad(self.gp) }
    }
}

/// SDL's gamepad subsystem, started once.
fn sdl_init() -> bool {
    use sdl3_sys::hints::*;
    unsafe {
        let set = |k: *const std::ffi::c_char, v: &CStr| {
            sdl3_sys::hints::SDL_SetHint(k, v.as_ptr());
        };
        // The window and its message loop are winit's: SDL only reads controllers.
        set(SDL_HINT_WINDOWS_ENABLE_MESSAGELOOP, c"0");
        set(SDL_HINT_JOYSTICK_ALLOW_BACKGROUND_EVENTS, c"1");
        set(SDL_HINT_JOYSTICK_HIDAPI_GAMECUBE, c"1");
        sdl3_sys::init::SDL_Init(sdl3_sys::init::SDL_INIT_GAMEPAD)
    }
}

pub struct Input {
    sdl: bool,
    pads: Vec<Pad>,
    /// Which controller plays each player slot on this PC.
    slots: [Option<SDL_JoystickID>; 4],
    /// How many players play on this PC (1 = whichever controller was used last is player 1).
    pub local_players: usize,
    pub pad_map: Vec<(Src, u16)>,
    pub key_map: Vec<(KeyCode, u16)>,
    hot_map: Vec<(Src, Hot)>,
    hot_keys: Vec<(KeyCode, Hot)>,
    pub keys: HashSet<KeyCode>,
    /// Keys pressed since the last `take_keys_pressed` (for rebinding).
    keys_pressed: Vec<KeyCode>,
    deadzone: f32,
    rumble_enabled: bool,
    rumbling: [bool; 4],
    /// Navigation events since the last `take_nav`.
    nav: Vec<Nav>,
    /// Controller inputs pressed since the last `take_pressed` (for rebinding).
    pressed: Vec<Src>,
}

impl Input {
    pub fn new(cfg: &Config) -> Input {
        let sdl = sdl_init();
        if !sdl {
            let e = unsafe { CStr::from_ptr(sdl3_sys::error::SDL_GetError()) };
            eprintln!("controller support unavailable: {}", e.to_string_lossy());
        }
        let mut s = Input {
            sdl,
            pads: Vec::new(),
            slots: [None; 4],
            local_players: cfg.u32("players.local", 1).clamp(1, 4) as usize,
            pad_map: Vec::new(),
            key_map: Vec::new(),
            hot_map: Vec::new(),
            hot_keys: Vec::new(),
            keys: HashSet::new(),
            keys_pressed: Vec::new(),
            deadzone: cfg.f32("controller.deadzone", 0.12).clamp(0.0, 0.9),
            rumble_enabled: cfg.bool("controller.rumble"),
            rumbling: [false; 4],
            nav: Vec::new(),
            pressed: Vec::new(),
        };
        s.load_bindings(cfg);
        s.refresh();
        s
    }

    /// Read the button bindings from the config.
    pub fn load_bindings(&mut self, cfg: &Config) {
        self.pad_map.clear();
        self.key_map.clear();
        self.hot_map.clear();
        self.hot_keys.clear();
        for (name, h) in [("fast_forward", Hot::FastForward), ("rewind", Hot::Rewind)] {
            for alt in cfg.get(&format!("controller.{name}")).split(',') {
                if let Some(b) = src(alt.trim()) {
                    self.hot_map.push((b, h));
                }
            }
            for alt in cfg.get(&format!("keyboard.{name}")).split(',') {
                if let Some(k) = key(alt.trim()) {
                    self.hot_keys.push((k, h));
                }
            }
        }
        for (name, bit) in MAPPABLE {
            for alt in cfg.get(&format!("controller.{name}")).split(',') {
                if let Some(b) = src(alt.trim()) {
                    self.pad_map.push((b, bit));
                }
            }
            for alt in cfg.get(&format!("keyboard.{name}")).split(',') {
                if let Some(k) = key(alt.trim()) {
                    self.key_map.push((k, bit));
                }
            }
        }
    }

    /// Open newly connected controllers, drop unplugged ones, and give empty player slots to
    /// controllers that have none (in connection order).
    fn refresh(&mut self) {
        if !self.sdl {
            return;
        }
        let mut ids = Vec::new();
        unsafe {
            let mut n = 0;
            let p = SDL_GetGamepads(&mut n);
            if !p.is_null() {
                ids.extend_from_slice(std::slice::from_raw_parts(p, n.max(0) as usize));
                sdl3_sys::stdinc::SDL_free(p as *mut _);
            }
        }
        self.pads.retain(|p| ids.contains(&p.id));
        for &id in &ids {
            if self.pads.iter().any(|p| p.id == id) {
                continue;
            }
            let gp = unsafe { SDL_OpenGamepad(id) };
            if gp.is_null() {
                continue;
            }
            let name = unsafe {
                let n = SDL_GetGamepadName(gp);
                if n.is_null() { "Controller".to_string() } else { CStr::from_ptr(n).to_string_lossy().into_owned() }
            };
            let gamecube = unsafe { SDL_GetGamepadType(gp) } == SDL_GAMEPAD_TYPE_GAMECUBE || name.to_ascii_lowercase().contains("gamecube");
            eprintln!("controller connected: {name}");
            self.pads.push(Pad { id, gp, name, gamecube, held: 0, trig_held: [false; 2], stick_dir: None });
        }
        for k in 0..4 {
            if let Some(id) = self.slots[k] {
                if !self.pads.iter().any(|p| p.id == id) {
                    self.slots[k] = None;
                    self.rumbling[k] = false;
                }
            }
        }
        for p in &self.pads {
            if self.slots.contains(&Some(p.id)) {
                continue;
            }
            if let Some(k) = (0..self.local_players).find(|&k| self.slots[k].is_none()) {
                eprintln!("controller {}: player {}", p.name, k + 1);
                self.slots[k] = Some(p.id);
            }
        }
    }

    fn slot_pad(&self, slot: usize) -> Option<&Pad> {
        let id = self.slots[slot]?;
        self.pads.iter().find(|p| p.id == id)
    }

    /// Names of the controllers playing each local slot (for the menu).
    pub fn slot_names(&self) -> [Option<String>; 4] {
        std::array::from_fn(|k| self.slot_pad(k).map(|p| p.name.clone()))
    }

    pub fn set_local_players(&mut self, n: usize) {
        self.local_players = n.clamp(1, 4);
        for k in self.local_players..4 {
            self.slots[k] = None;
        }
        self.refresh();
    }

    pub fn has_pad(&self) -> bool {
        self.slots[0].is_some()
    }

    /// Queue a navigation event (tests drive the menu with FSA_NAV).
    pub fn push_nav(&mut self, n: Nav) {
        self.nav.push(n);
    }

    pub fn take_nav(&mut self) -> Vec<Nav> {
        std::mem::take(&mut self.nav)
    }

    /// Controller inputs pressed since the last call (any controller).
    pub fn take_pressed(&mut self) -> Vec<Src> {
        std::mem::take(&mut self.pressed)
    }

    /// Keys pressed since the last call.
    pub fn take_keys_pressed(&mut self) -> Vec<KeyCode> {
        std::mem::take(&mut self.keys_pressed)
    }

    /// A key went down (window events, not repeats).
    pub fn key_down(&mut self, k: KeyCode) {
        if self.keys_pressed.len() < 32 {
            self.keys_pressed.push(k);
        }
    }

    /// An emulator function's button is held on any controller or the keyboard.
    pub fn hot_held(&self, h: Hot) -> bool {
        self.hot_keys.iter().any(|&(k, x)| x == h && self.keys.contains(&k))
            || self.pads.iter().any(|p| {
                !p.gamecube
                    && self.hot_map.iter().any(|&(s, x)| {
                        x == h
                            && match s {
                                Src::Button(b) => p.button(b),
                                Src::LeftTrigger => p.trig_held[0],
                                Src::RightTrigger => p.trig_held[1],
                            }
                    })
            })
    }

    /// A key went down (window events): menu keys become navigation.
    pub fn key_nav(&mut self, k: KeyCode) {
        let n = match k {
            KeyCode::ArrowUp => Nav::Up,
            KeyCode::ArrowDown => Nav::Down,
            KeyCode::ArrowLeft => Nav::Left,
            KeyCode::ArrowRight => Nav::Right,
            KeyCode::Enter | KeyCode::Space => Nav::Accept,
            KeyCode::Backspace => Nav::Back,
            KeyCode::Escape | KeyCode::F1 => Nav::Menu,
            _ => return,
        };
        self.nav.push(n);
    }

    /// Read every controller: the pads of the local players (slot 0 also takes the keyboard).
    pub fn poll(&mut self) -> [PadState; 4] {
        if self.sdl {
            unsafe { SDL_UpdateGamepads() };
            self.refresh();
        }
        if self.pressed.len() > 32 {
            self.pressed.clear();
        }
        let mut used = Vec::new();
        for p in &mut self.pads {
            let mut held = 0u32;
            for b in 0..SDL_GAMEPAD_BUTTON_MISC1.0.min(31) {
                if p.button(SDL_GamepadButton(b)) {
                    held |= 1 << b;
                }
            }
            let down = held & !p.held;
            p.held = held;
            let is = |b: SDL_GamepadButton| down & (1 << b.0) != 0;
            for (b, n) in [
                (SDL_GAMEPAD_BUTTON_DPAD_UP, Nav::Up),
                (SDL_GAMEPAD_BUTTON_DPAD_DOWN, Nav::Down),
                (SDL_GAMEPAD_BUTTON_DPAD_LEFT, Nav::Left),
                (SDL_GAMEPAD_BUTTON_DPAD_RIGHT, Nav::Right),
                (SDL_GAMEPAD_BUTTON_BACK, Nav::Menu),
                (SDL_GAMEPAD_BUTTON_GUIDE, Nav::Menu),
            ] {
                if is(b) {
                    self.nav.push(n);
                }
            }
            // Accept/back: the button where A/B are on this controller's own face.
            let (acc, back) = if p.gamecube {
                (p.labelled(SDL_GAMEPAD_BUTTON_LABEL_A).unwrap_or(SDL_GAMEPAD_BUTTON_SOUTH), p.labelled(SDL_GAMEPAD_BUTTON_LABEL_B).unwrap_or(SDL_GAMEPAD_BUTTON_WEST))
            } else {
                (SDL_GAMEPAD_BUTTON_SOUTH, SDL_GAMEPAD_BUTTON_EAST)
            };
            if is(acc) {
                self.nav.push(Nav::Accept);
            }
            if is(back) {
                self.nav.push(Nav::Back);
            }
            for b in 0..31 {
                if down & (1 << b) != 0 {
                    self.pressed.push(Src::Button(SDL_GamepadButton(b)));
                }
            }
            let mut trig_down = false;
            for (k, a, s) in [(0, SDL_GAMEPAD_AXIS_LEFT_TRIGGER, Src::LeftTrigger), (1, SDL_GAMEPAD_AXIS_RIGHT_TRIGGER, Src::RightTrigger)] {
                let v = p.axis(a);
                let now = if p.trig_held[k] { v > 0.3 } else { v > 0.6 };
                if now && !p.trig_held[k] {
                    self.pressed.push(s);
                    trig_down = true;
                }
                p.trig_held[k] = now;
            }
            // Stick pushes navigate menus too.
            let (x, y) = (p.axis(SDL_GAMEPAD_AXIS_LEFTX), p.axis(SDL_GAMEPAD_AXIS_LEFTY));
            let d = if y < -0.6 {
                Some(Nav::Up)
            } else if y > 0.6 {
                Some(Nav::Down)
            } else if x < -0.6 {
                Some(Nav::Left)
            } else if x > 0.6 {
                Some(Nav::Right)
            } else {
                None
            };
            if d.is_some() && d != p.stick_dir {
                self.nav.push(d.unwrap());
            }
            p.stick_dir = d;
            if down != 0 || trig_down {
                used.push(p.id);
            }
        }
        for id in used {
            // With one local player, the controller used last plays.
            if self.local_players == 1 && self.slots[0] != Some(id) {
                if let Some(old) = self.slots[0] {
                    self.stop_rumble(old);
                }
                self.slots[0] = Some(id);
                self.rumbling[0] = false;
            } else if !self.slots.contains(&Some(id)) {
                if let Some(k) = (0..self.local_players).find(|&k| self.slots[k].is_none()) {
                    self.slots[k] = Some(id);
                }
            }
        }
        let mut out = [PadState::default(); 4];
        for k in 0..self.local_players {
            out[k] = self.pad(k);
        }
        out
    }

    fn pad(&self, slot: usize) -> PadState {
        let mut p = PadState { connected: true, ..PadState::default() };
        let mut sx = 0.0f32;
        let mut sy = 0.0f32;
        let mut cx = 0.0f32;
        let mut cy = 0.0f32;
        let mut tl = 0.0f32;
        let mut tr = 0.0f32;
        let mut digital_l = false;
        let mut digital_r = false;
        if let Some(gp) = self.slot_pad(slot) {
            let dz = |v: f32| -> f32 {
                if v.abs() < self.deadzone {
                    0.0
                } else {
                    v.signum() * (v.abs() - self.deadzone) / (1.0 - self.deadzone)
                }
            };
            sx = dz(gp.axis(SDL_GAMEPAD_AXIS_LEFTX));
            sy = -dz(gp.axis(SDL_GAMEPAD_AXIS_LEFTY));
            cx = dz(gp.axis(SDL_GAMEPAD_AXIS_RIGHTX));
            cy = -dz(gp.axis(SDL_GAMEPAD_AXIS_RIGHTY));
            let lt = gp.axis(SDL_GAMEPAD_AXIS_LEFT_TRIGGER).max(0.0);
            let rt = gp.axis(SDL_GAMEPAD_AXIS_RIGHT_TRIGGER).max(0.0);
            if gp.gamecube {
                // A real GameCube controller: every button is itself.
                for (l, bit) in [(SDL_GAMEPAD_BUTTON_LABEL_A, GC_A), (SDL_GAMEPAD_BUTTON_LABEL_B, GC_B), (SDL_GAMEPAD_BUTTON_LABEL_X, GC_X), (SDL_GAMEPAD_BUTTON_LABEL_Y, GC_Y)] {
                    if gp.labelled(l).map(|b| gp.button(b)).unwrap_or(false) {
                        p.buttons |= bit;
                    }
                }
                if gp.button(SDL_GAMEPAD_BUTTON_RIGHT_SHOULDER) {
                    p.buttons |= GC_Z;
                }
                if gp.button(SDL_GAMEPAD_BUTTON_START) {
                    p.buttons |= GC_START;
                }
                tl = lt;
                tr = rt;
                digital_l = true;
                digital_r = true;
            } else {
                for &(s, bit) in &self.pad_map {
                    let v = match s {
                        Src::Button(b) => gp.button(b) as u8 as f32,
                        Src::LeftTrigger => lt,
                        Src::RightTrigger => rt,
                    };
                    if v > 0.5 && matches!(s, Src::Button(_)) {
                        p.buttons |= bit;
                    }
                    // Analog L/R follow whichever inputs are mapped to L and R.
                    if bit == GC_L {
                        tl = tl.max(v);
                        digital_l |= matches!(s, Src::LeftTrigger | Src::RightTrigger);
                    }
                    if bit == GC_R {
                        tr = tr.max(v);
                        digital_r |= matches!(s, Src::LeftTrigger | Src::RightTrigger);
                    }
                    if matches!(s, Src::LeftTrigger | Src::RightTrigger) && v > 0.85 && bit != GC_L && bit != GC_R {
                        p.buttons |= bit;
                    }
                }
            }
            for (b, bit) in [(SDL_GAMEPAD_BUTTON_DPAD_UP, GC_UP), (SDL_GAMEPAD_BUTTON_DPAD_DOWN, GC_DOWN), (SDL_GAMEPAD_BUTTON_DPAD_LEFT, GC_LEFT), (SDL_GAMEPAD_BUTTON_DPAD_RIGHT, GC_RIGHT)] {
                if gp.button(b) {
                    p.buttons |= bit;
                }
            }
        }
        if slot == 0 {
            for &(k, bit) in &self.key_map {
                if self.keys.contains(&k) {
                    p.buttons |= bit;
                    if bit == GC_L {
                        tl = 1.0;
                    }
                    if bit == GC_R {
                        tr = 1.0;
                    }
                }
            }
            let kd = |a: KeyCode, b: KeyCode| -> f32 { (self.keys.contains(&b) as i32 - self.keys.contains(&a) as i32) as f32 };
            let (kx, ky) = (kd(KeyCode::ArrowLeft, KeyCode::ArrowRight), kd(KeyCode::ArrowDown, KeyCode::ArrowUp));
            if kx != 0.0 || ky != 0.0 {
                let n = (kx * kx + ky * ky).sqrt();
                sx = kx / n;
                sy = ky / n;
            }
            let (kx, ky) = (kd(KeyCode::KeyJ, KeyCode::KeyL), kd(KeyCode::KeyK, KeyCode::KeyI));
            if kx != 0.0 || ky != 0.0 {
                cx = kx;
                cy = ky;
            }
        }
        // Digital L/R click at the end of the trigger travel, like the real controller.
        if tl > 0.85 {
            p.buttons |= GC_L;
        } else if digital_l {
            p.buttons &= !GC_L;
        }
        if tr > 0.85 {
            p.buttons |= GC_R;
        } else if digital_r {
            p.buttons &= !GC_R;
        }
        // Square-ish stick range -> GameCube's octagonal gate (about +-100 around 128).
        let gate = |x: f32, y: f32| -> (f32, f32) {
            let m = (x * x + y * y).sqrt();
            if m > 1.0 { (x / m, y / m) } else { (x, y) }
        };
        let (sx, sy) = gate(sx, sy);
        let (cx, cy) = gate(cx, cy);
        let ax = |v: f32, r: f32| (128.0 + v * r).round().clamp(0.0, 255.0) as u8;
        p.stick_x = ax(sx, 100.0);
        p.stick_y = ax(sy, 100.0);
        p.c_x = ax(cx, 90.0);
        p.c_y = ax(cy, 90.0);
        p.trig_l = (tl * 255.0) as u8;
        p.trig_r = (tr * 255.0) as u8;
        p
    }

    fn stop_rumble(&self, id: SDL_JoystickID) {
        if let Some(p) = self.pads.iter().find(|p| p.id == id) {
            unsafe { SDL_RumbleGamepad(p.gp, 0, 0, 0) };
        }
    }

    /// Player 1's controller can rumble.
    pub fn rumble_active(&self) -> bool {
        self.slot_pad(0)
            .map(|p| unsafe { sdl3_sys::properties::SDL_GetBooleanProperty(SDL_GetGamepadProperties(p.gp), SDL_PROP_GAMEPAD_CAP_RUMBLE_BOOLEAN, false) })
            .unwrap_or(false)
    }

    pub fn set_rumble(&mut self, slot: usize, on: bool) {
        let on = on && self.rumble_enabled;
        if on == self.rumbling[slot] {
            return;
        }
        self.rumbling[slot] = on;
        if let Some(p) = self.slot_pad(slot) {
            // Long enough to last until the game turns it off (SDL stops it then).
            let (lo, hi, ms) = if on { (40_000, 30_000, 10_000) } else { (0, 0, 0) };
            unsafe { SDL_RumbleGamepad(p.gp, lo, hi, ms) };
        }
    }
}
