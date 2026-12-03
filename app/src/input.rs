//! Xbox controller (via gilrs / Windows.Gaming.Input) and keyboard -> GameCube pad.

use crate::config::Config;
use gilrs::ff::{BaseEffect, BaseEffectType, Effect, EffectBuilder, Repeat, Replay, Ticks};
use gilrs::{Axis, Button, GamepadId, Gilrs};
use hw::PadState;
use std::collections::HashSet;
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
const MAPPABLE: [(&str, u16); 8] = [("A", GC_A), ("B", GC_B), ("X", GC_X), ("Y", GC_Y), ("Z", GC_Z), ("Start", GC_START), ("L", GC_L), ("R", GC_R)];

fn xbox_button(name: &str) -> Option<Button> {
    Some(match name.to_ascii_lowercase().as_str() {
        "a" => Button::South,
        "b" => Button::East,
        "x" => Button::West,
        "y" => Button::North,
        "lb" => Button::LeftTrigger,
        "rb" => Button::RightTrigger,
        "lt" => Button::LeftTrigger2,
        "rt" => Button::RightTrigger2,
        "back" | "view" | "select" => Button::Select,
        "start" | "menu" => Button::Start,
        "ls" => Button::LeftThumb,
        "rs" => Button::RightThumb,
        "dpadup" => Button::DPadUp,
        "dpaddown" => Button::DPadDown,
        "dpadleft" => Button::DPadLeft,
        "dpadright" => Button::DPadRight,
        _ => return None,
    })
}

fn key(name: &str) -> Option<KeyCode> {
    let n = name.to_ascii_lowercase();
    if n.len() == 1 {
        let c = n.as_bytes()[0];
        if c.is_ascii_lowercase() {
            use KeyCode::*;
            const L: [KeyCode; 26] = [
                KeyA, KeyB, KeyC, KeyD, KeyE, KeyF, KeyG, KeyH, KeyI, KeyJ, KeyK, KeyL, KeyM, KeyN, KeyO, KeyP, KeyQ, KeyR, KeyS, KeyT, KeyU,
                KeyV, KeyW, KeyX, KeyY, KeyZ,
            ];
            return Some(L[(c - b'a') as usize]);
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

/// Menu navigation from any controller or the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nav {
    Up,
    Down,
    Left,
    Right,
    Accept,
    Back,
    /// The menu button (View/Back on a controller, Esc on the keyboard).
    Menu,
}

pub struct Input {
    gilrs: Option<Gilrs>,
    /// Which controller plays each player slot on this PC.
    slots: [Option<GamepadId>; 4],
    /// How many players play on this PC (1 = whichever controller was used last is player 1).
    pub local_players: usize,
    pad_map: Vec<(Button, u16)>,
    key_map: Vec<(KeyCode, u16)>,
    pub keys: HashSet<KeyCode>,
    deadzone: f32,
    rumble_enabled: bool,
    rumble: [Option<(GamepadId, Effect)>; 4],
    rumbling: [bool; 4],
    /// Navigation events since the last `take_nav`.
    nav: Vec<Nav>,
    /// Stick direction last seen per controller (for one Nav event per push).
    stick_dir: Vec<(GamepadId, Option<Nav>)>,
}

impl Input {
    pub fn new(cfg: &Config) -> Input {
        let gilrs = match Gilrs::new() {
            Ok(g) => Some(g),
            Err(e) => {
                eprintln!("controller support unavailable: {e}");
                None
            }
        };
        let mut pad_map = Vec::new();
        let mut key_map = Vec::new();
        for (name, bit) in MAPPABLE {
            for alt in cfg.get(&format!("controller.{name}")).split(',') {
                if let Some(b) = xbox_button(alt.trim()) {
                    pad_map.push((b, bit));
                }
            }
            for alt in cfg.get(&format!("keyboard.{name}")).split(',') {
                if let Some(k) = key(alt.trim()) {
                    key_map.push((k, bit));
                }
            }
        }
        let mut s = Input {
            gilrs,
            slots: [None; 4],
            local_players: cfg.u32("players.local", 1).clamp(1, 4) as usize,
            pad_map,
            key_map,
            keys: HashSet::new(),
            deadzone: cfg.f32("controller.deadzone", 0.12).clamp(0.0, 0.9),
            rumble_enabled: cfg.bool("controller.rumble"),
            rumble: Default::default(),
            rumbling: [false; 4],
            nav: Vec::new(),
            stick_dir: Vec::new(),
        };
        s.fill_slots();
        s
    }

    /// Give empty player slots to connected controllers that have none (in connection order).
    fn fill_slots(&mut self) {
        let Some(g) = &self.gilrs else { return };
        for k in 0..4 {
            if let Some(id) = self.slots[k] {
                if g.connected_gamepad(id).is_none() {
                    self.slots[k] = None;
                    self.rumble[k] = None;
                }
            }
        }
        for (id, p) in g.gamepads() {
            if !p.is_connected() || self.slots.contains(&Some(id)) {
                continue;
            }
            if let Some(k) = (0..self.local_players).find(|&k| self.slots[k].is_none()) {
                eprintln!("controller {}: player {}", p.name(), k + 1);
                self.slots[k] = Some(id);
            }
        }
    }

    /// Names of the controllers playing each local slot (for the menu).
    pub fn slot_names(&self) -> [Option<String>; 4] {
        let mut out: [Option<String>; 4] = Default::default();
        if let Some(g) = &self.gilrs {
            for k in 0..4 {
                out[k] = self.slots[k].and_then(|id| g.connected_gamepad(id)).map(|p| p.name().to_string());
            }
        }
        out
    }

    pub fn set_local_players(&mut self, n: usize) {
        self.local_players = n.clamp(1, 4);
        for k in self.local_players..4 {
            self.slots[k] = None;
            self.rumble[k] = None;
        }
        self.fill_slots();
    }

    /// Swap two players' controllers (menu).
    pub fn swap_slots(&mut self, a: usize, b: usize) {
        self.slots.swap(a, b);
        self.rumble.swap(a, b);
    }

    /// A force-feedback effect exists for player 1's controller (rumble works).
    pub fn rumble_active(&self) -> bool {
        self.rumble[0].is_some()
    }

    pub fn has_pad(&self) -> bool {
        self.slots[0].is_some()
    }

    pub fn take_nav(&mut self) -> Vec<Nav> {
        std::mem::take(&mut self.nav)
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
        if let Some(g) = &mut self.gilrs {
            let mut changed = false;
            while let Some(ev) = g.next_event() {
                match ev.event {
                    gilrs::EventType::Connected | gilrs::EventType::Disconnected => changed = true,
                    gilrs::EventType::ButtonPressed(b, _) => {
                        let n = match b {
                            Button::DPadUp => Some(Nav::Up),
                            Button::DPadDown => Some(Nav::Down),
                            Button::DPadLeft => Some(Nav::Left),
                            Button::DPadRight => Some(Nav::Right),
                            Button::South => Some(Nav::Accept),
                            Button::East => Some(Nav::Back),
                            Button::Select => Some(Nav::Menu),
                            _ => None,
                        };
                        self.nav.extend(n);
                        // With one local player, the controller used last plays.
                        if self.local_players == 1 && self.slots[0] != Some(ev.id) {
                            self.slots[0] = Some(ev.id);
                            self.rumble[0] = None;
                        } else if !self.slots.contains(&Some(ev.id)) {
                            if let Some(k) = (0..self.local_players).find(|&k| self.slots[k].is_none()) {
                                self.slots[k] = Some(ev.id);
                            }
                        }
                    }
                    _ => {}
                }
            }
            if changed {
                self.fill_slots();
            }
        }
        // Stick pushes navigate menus too.
        if let Some(g) = &self.gilrs {
            for (id, gp) in g.gamepads() {
                let (x, y) = (gp.value(Axis::LeftStickX), gp.value(Axis::LeftStickY));
                let d = if y > 0.6 {
                    Some(Nav::Up)
                } else if y < -0.6 {
                    Some(Nav::Down)
                } else if x < -0.6 {
                    Some(Nav::Left)
                } else if x > 0.6 {
                    Some(Nav::Right)
                } else {
                    None
                };
                let prev = match self.stick_dir.iter_mut().find(|(i, _)| *i == id) {
                    Some(e) => std::mem::replace(&mut e.1, d),
                    None => {
                        self.stick_dir.push((id, d));
                        None
                    }
                };
                if d.is_some() && d != prev {
                    self.nav.push(d.unwrap());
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
        if let (Some(g), Some(id)) = (&self.gilrs, self.slots[slot]) {
            if let Some(gp) = g.connected_gamepad(id) {
                for &(b, bit) in &self.pad_map {
                    if gp.is_pressed(b) {
                        p.buttons |= bit;
                    }
                }
                let dz = |v: f32| -> f32 {
                    if v.abs() < self.deadzone {
                        0.0
                    } else {
                        v.signum() * (v.abs() - self.deadzone) / (1.0 - self.deadzone)
                    }
                };
                sx = dz(gp.value(Axis::LeftStickX));
                sy = dz(gp.value(Axis::LeftStickY));
                cx = dz(gp.value(Axis::RightStickX));
                cy = dz(gp.value(Axis::RightStickY));
                let trig = |b: Button| gp.button_data(b).map(|d| d.value()).unwrap_or(0.0);
                // Analog L/R follow whichever buttons are mapped to L and R.
                for &(b, bit) in &self.pad_map {
                    if bit == GC_L {
                        tl = tl.max(trig(b));
                    }
                    if bit == GC_R {
                        tr = tr.max(trig(b));
                    }
                }
                for (b, bit) in [(Button::DPadUp, GC_UP), (Button::DPadDown, GC_DOWN), (Button::DPadLeft, GC_LEFT), (Button::DPadRight, GC_RIGHT)] {
                    if gp.is_pressed(b) {
                        p.buttons |= bit;
                    }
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
        } else if self.pad_map.iter().any(|&(b, bit)| bit == GC_L && matches!(b, Button::LeftTrigger2 | Button::RightTrigger2)) {
            p.buttons &= !GC_L;
        }
        if tr > 0.85 {
            p.buttons |= GC_R;
        } else if self.pad_map.iter().any(|&(b, bit)| bit == GC_R && matches!(b, Button::LeftTrigger2 | Button::RightTrigger2)) {
            p.buttons &= !GC_R;
        }
        // Square-ish Xbox stick range -> GameCube's octagonal gate (about +-100 around 128).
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

    pub fn set_rumble(&mut self, slot: usize, on: bool) {
        let on = on && self.rumble_enabled;
        if on == self.rumbling[slot] {
            return;
        }
        self.rumbling[slot] = on;
        let (Some(g), Some(id)) = (&mut self.gilrs, self.slots[slot]) else { return };
        if self.rumble[slot].as_ref().map(|(i, _)| *i != id).unwrap_or(true) {
            let supported = g.connected_gamepad(id).map(|p| p.is_ff_supported()).unwrap_or(false);
            if !supported {
                return;
            }
            let effect = EffectBuilder::new()
                .add_effect(BaseEffect {
                    kind: BaseEffectType::Strong { magnitude: 40_000 },
                    scheduling: Replay { after: Ticks::from_ms(0), play_for: Ticks::from_ms(50), with_delay: Ticks::from_ms(0) },
                    ..Default::default()
                })
                .add_effect(BaseEffect {
                    kind: BaseEffectType::Weak { magnitude: 30_000 },
                    scheduling: Replay { after: Ticks::from_ms(0), play_for: Ticks::from_ms(50), with_delay: Ticks::from_ms(0) },
                    ..Default::default()
                })
                .repeat(Repeat::Infinitely)
                .gamepads(&[id])
                .finish(g);
            match effect {
                Ok(e) => self.rumble[slot] = Some((id, e)),
                Err(_) => return,
            }
        }
        if let Some((_, e)) = &self.rumble[slot] {
            let _ = if on { e.play() } else { e.stop() };
        }
    }
}
