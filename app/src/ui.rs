//! The in-game menu and on-screen messages, drawn on the CPU into a small picture that the GPU
//! scales up with sharp pixels. Everything works with a controller (D-pad/stick, A, B, View) or
//! the keyboard (arrows, Enter, Backspace, Esc).

use crate::input::Nav;

pub const PANEL: u32 = 0xF0_1C_22_30;
pub const WHITE: u32 = 0xFF_FF_FF_FF;
pub const DIM: u32 = 0xFF_A0_A8_B8;
pub const GOLD: u32 = 0xFF_FF_D0_40;
pub const GREEN: u32 = 0xFF_60_E0_70;
pub const RED: u32 = 0xFF_FF_70_60;
/// Player colours: green, red, blue, purple.
pub const PLAYER: [u32; 4] = [0xFF_50_D8_50, 0xFF_F0_50_40, 0xFF_50_80_F8, 0xFF_C0_60_F0];

/// A picture to draw on (0xAARRGGBB).
pub struct Canvas {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u32>,
}

impl Canvas {
    pub fn new(w: u32, h: u32) -> Canvas {
        Canvas { w, h, px: vec![0; (w * h) as usize] }
    }
    pub fn clear(&mut self) {
        self.px.fill(0);
    }
    pub fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, c: u32) {
        for yy in y.max(0)..(y + h).min(self.h as i32) {
            for xx in x.max(0)..(x + w).min(self.w as i32) {
                self.px[(yy as u32 * self.w + xx as u32) as usize] = c;
            }
        }
    }
    /// A filled box with a 1-pixel border.
    pub fn panel(&mut self, x: i32, y: i32, w: i32, h: i32, fill: u32, border: u32) {
        self.fill(x, y, w, h, border);
        self.fill(x + 1, y + 1, w - 2, h - 2, fill);
    }
    pub fn text_width(s: &str, scale: i32) -> i32 {
        s.chars().count() as i32 * 8 * scale
    }
    /// Text in the 8x8 font at `scale`, with a 1-pixel shadow.
    pub fn text(&mut self, x: i32, y: i32, s: &str, scale: i32, c: u32) {
        self.text_raw(x + scale.max(1) / 2 + 1, y + 1, s, scale, 0xC0_00_00_00);
        self.text_raw(x, y, s, scale, c);
    }
    fn text_raw(&mut self, x: i32, y: i32, s: &str, scale: i32, c: u32) {
        for (i, ch) in s.chars().enumerate() {
            let g = font8x8::legacy::BASIC_LEGACY.get(ch as usize).copied().unwrap_or(font8x8::legacy::BASIC_LEGACY[b'?' as usize]);
            for (row, bits) in g.iter().enumerate() {
                for col in 0..8 {
                    if bits & (1 << col) != 0 {
                        self.fill(x + (i as i32 * 8 + col) * scale, y + row as i32 * scale, scale, scale, c);
                    }
                }
            }
        }
    }
    pub fn text_centered(&mut self, cx: i32, y: i32, s: &str, scale: i32, c: u32) {
        self.text(cx - Canvas::text_width(s, scale) / 2, y, s, scale, c);
    }
}

/// What the menu shows about online play.
#[derive(Clone, Default)]
pub struct OnlineInfo {
    pub hosting: bool,
    pub code: Option<String>,
    pub status: String,
    /// (slot, name, connected)
    pub roster: Vec<(u8, String, bool)>,
    pub my_slots: Vec<u8>,
    pub ping: u64,
    pub delay: u32,
    pub running: bool,
    /// The session is over (the reason).
    pub ended: Option<String>,
}

#[derive(Clone, Default)]
pub struct Info {
    pub online: Option<OnlineInfo>,
    pub local_players: usize,
    pub controllers: [Option<String>; 4],
    pub volume: f32,
    pub fullscreen: bool,
    /// A message for the online screen (text, colour).
    pub note: Option<(String, u32)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Host,
    /// Join with the invite code on the clipboard.
    JoinFromClipboard,
    CopyCode,
    /// Leave or stop the online game.
    Leave,
    LocalPlayers(usize),
    Fullscreen,
    Volume(f32),
    Quit,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Screen {
    Main,
    Online,
    Quit,
}

pub struct Menu {
    pub open: bool,
    screen: Screen,
    sel: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Item {
    Resume,
    Online,
    Players,
    Fullscreen,
    Volume,
    Quit,
    Host,
    Join,
    Copy,
    Leave,
    Back,
    QuitYes,
}

impl Menu {
    pub fn new() -> Menu {
        Menu { open: false, screen: Screen::Main, sel: 0 }
    }

    fn items(&self, info: &Info) -> Vec<(Item, String)> {
        match self.screen {
            Screen::Main => {
                let online = match &info.online {
                    Some(o) if o.ended.is_none() => if o.hosting { "Online game (hosting)" } else { "Online game (joined)" },
                    _ => "Play online",
                };
                vec![
                    (Item::Resume, "Resume".into()),
                    (Item::Online, online.into()),
                    (Item::Players, format!("Players on this PC: < {} >", info.local_players)),
                    (Item::Fullscreen, format!("Fullscreen: {}", if info.fullscreen { "On" } else { "Off" })),
                    (Item::Volume, format!("Volume: < {}% >", (info.volume * 100.0).round())),
                    (Item::Quit, "Quit".into()),
                ]
            }
            Screen::Online => match &info.online {
                Some(o) if o.ended.is_some() => vec![(Item::Leave, "OK".into())],
                Some(o) if o.hosting => vec![(Item::Copy, "Copy invite code".into()), (Item::Leave, "Stop hosting".into()), (Item::Back, "Back".into())],
                Some(_) => vec![(Item::Leave, "Leave the game".into()), (Item::Back, "Back".into())],
                None => vec![(Item::Host, "Host a game".into()), (Item::Join, "Join a game (paste code)".into()), (Item::Back, "Back".into())],
            },
            Screen::Quit => vec![(Item::QuitYes, "Quit the game".into()), (Item::Back, "Keep playing".into())],
        }
    }

    pub fn show(&mut self) {
        self.open = true;
        self.screen = Screen::Main;
        self.sel = 0;
    }

    /// Open straight onto the online screen (e.g. when a session ends).
    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn show_online(&mut self) {
        self.open = true;
        self.screen = Screen::Online;
        self.sel = 0;
    }

    /// Handle navigation; returns what to do.
    pub fn handle(&mut self, navs: &[Nav], info: &Info) -> Vec<Action> {
        let mut out = Vec::new();
        for &n in navs {
            if !self.open {
                if n == Nav::Menu {
                    self.show();
                }
                continue;
            }
            let items = self.items(info);
            self.sel = self.sel.min(items.len().saturating_sub(1));
            let item = items[self.sel].0;
            match n {
                Nav::Menu => self.open = false,
                Nav::Up => self.sel = (self.sel + items.len() - 1) % items.len(),
                Nav::Down => self.sel = (self.sel + 1) % items.len(),
                Nav::Back => {
                    if self.screen == Screen::Main {
                        self.open = false;
                    } else {
                        self.screen = Screen::Main;
                        self.sel = 1;
                    }
                }
                Nav::Left | Nav::Right => {
                    let d = if n == Nav::Left { -1i32 } else { 1 };
                    match item {
                        Item::Players => out.push(Action::LocalPlayers(((info.local_players as i32 - 1 + d).rem_euclid(4) + 1) as usize)),
                        Item::Volume => out.push(Action::Volume((info.volume + d as f32 * 0.1).clamp(0.0, 2.0))),
                        _ => {}
                    }
                }
                Nav::Accept => match item {
                    Item::Resume => self.open = false,
                    Item::Online => {
                        self.screen = Screen::Online;
                        self.sel = 0;
                    }
                    Item::Players => out.push(Action::LocalPlayers(info.local_players % 4 + 1)),
                    Item::Fullscreen => out.push(Action::Fullscreen),
                    Item::Volume => out.push(Action::Volume(if info.volume >= 1.0 { 0.0 } else { (info.volume + 0.25).min(1.0) })),
                    Item::Quit => {
                        self.screen = Screen::Quit;
                        self.sel = 1;
                    }
                    Item::QuitYes => out.push(Action::Quit),
                    Item::Host => {
                        out.push(Action::Host);
                        self.sel = 0;
                    }
                    Item::Join => {
                        out.push(Action::JoinFromClipboard);
                        self.sel = 0;
                    }
                    Item::Copy => out.push(Action::CopyCode),
                    Item::Leave => {
                        out.push(Action::Leave);
                        self.sel = 0;
                    }
                    Item::Back => {
                        self.screen = Screen::Main;
                        self.sel = 1;
                    }
                },
            }
        }
        out
    }

    /// Draw the menu (when open) into `c`.
    pub fn draw(&self, c: &mut Canvas, info: &Info) {
        if !self.open {
            return;
        }
        c.fill(0, 0, c.w as i32, c.h as i32, 0x90_00_00_00);
        let (w, h) = (c.w as i32, c.h as i32);
        let pw = 560.min(w - 16);
        let px = (w - pw) / 2;
        let items = self.items(info);
        let mut body: Vec<(String, u32)> = Vec::new();
        let title = match self.screen {
            Screen::Main => "Four Swords Adventures",
            Screen::Online => "Play online",
            Screen::Quit => "Quit?",
        };
        if self.screen == Screen::Online {
            match &info.online {
                None => {
                    body.push(("Play with friends over the internet, up to 4".into(), WHITE));
                    body.push(("players. No setup needed.".into(), WHITE));
                    body.push(("".into(), WHITE));
                    body.push(("Host: you get an invite code to send them.".into(), DIM));
                    body.push(("Join: copy the code you were sent, then".into(), DIM));
                    body.push(("pick Join. Everyone needs this same program".into(), DIM));
                    body.push(("and the game disc image.".into(), DIM));
                }
                Some(o) => {
                    if let Some(e) = &o.ended {
                        for l in wrap(e, 52) {
                            body.push((l, RED));
                        }
                    } else {
                        if o.hosting {
                            match &o.code {
                                Some(_) => body.push(("Invite code (send it to your friends):".into(), WHITE)),
                                None => body.push((o.status.clone(), GOLD)),
                            }
                        } else {
                            body.push((if o.running { "Connected!".to_string() } else { o.status.clone() }, if o.running { GREEN } else { GOLD }));
                        }
                    }
                }
            }
        }
        if self.screen == Screen::Main && info.local_players > 1 {
            for k in 0..info.local_players {
                let name = info.controllers[k].clone().unwrap_or_else(|| if k == 0 { "keyboard (or press a button on a controller)".into() } else { "press a button on a controller".into() });
                let name: String = name.chars().take(40).collect();
                body.push((format!("Player {}: {name}", k + 1), if info.controllers[k].is_some() || k == 0 { WHITE } else { DIM }));
            }
        }
        if let Some((n, col)) = &info.note {
            if self.screen == Screen::Online {
                for l in wrap(n, 52) {
                    body.push((l, *col));
                }
            }
        }
        let code_lines = match &info.online {
            Some(o) if self.screen == Screen::Online && o.hosting && o.ended.is_none() => o.code.as_ref().map(|c| split_code(c, ((pw - 16) / Canvas::text_width("0", 2)).max(4) as usize)).unwrap_or_default(),
            _ => Vec::new(),
        };
        let roster: Vec<(u8, String, bool)> = match &info.online {
            Some(o) if self.screen == Screen::Online && o.ended.is_none() => o.roster.clone(),
            _ => Vec::new(),
        };
        let ph = 40 + body.len() as i32 * 12 + code_lines.len() as i32 * 20 + if roster.is_empty() { 0 } else { 14 + roster.len() as i32 * 14 } + items.len() as i32 * 22 + 24;
        let py = ((h - ph) / 2).max(4);
        c.panel(px, py, pw, ph, PANEL, 0xFF_50_60_80);
        c.text_centered(w / 2, py + 10, title, 2, GOLD);
        let mut y = py + 36;
        for (l, col) in &body {
            c.text(px + 16, y, l, 1, *col);
            y += 12;
        }
        for l in &code_lines {
            c.text_centered(w / 2, y + 2, l, 2, WHITE);
            y += 20;
        }
        if !roster.is_empty() {
            y += 4;
            let me = info.online.as_ref().map(|o| o.my_slots.clone()).unwrap_or_default();
            for (slot, name, on) in &roster {
                let col = PLAYER[*slot as usize & 3];
                c.fill(px + 16, y, 8, 8, col);
                let you = if me.contains(slot) { " (you)" } else { "" };
                let state = if *on { "" } else { " - left" };
                c.text(px + 30, y, &format!("P{} {name}{you}{state}", slot + 1), 1, if *on { WHITE } else { DIM });
                y += 14;
            }
            if let Some(o) = &info.online {
                if o.ping > 0 {
                    let t = format!("ping {} ms, delay {}", o.ping, o.delay);
                    c.text(px + pw - 16 - Canvas::text_width(&t, 1), y - 14, &t, 1, DIM);
                }
            }
            y += 10;
        }
        y += 6;
        for (i, (_, label)) in items.iter().enumerate() {
            let selected = i == self.sel.min(items.len() - 1);
            if selected {
                c.fill(px + 8, y - 3, pw - 16, 20, 0xFF_30_3C_58);
                c.text(px + 14, y, ">", 2, GOLD);
            }
            c.text(px + 34, y, label, 2, if selected { WHITE } else { DIM });
            y += 22;
        }
        let hint = "A / Enter: choose    B / Backspace: back    View / Esc: close";
        c.text_centered(w / 2, (py + ph + 6).min(h - 10), hint, 1, DIM);
    }
}

/// The invite code in as few balanced lines as fit `width` characters (groups of 4 stay whole).
fn split_code(c: &str, width: usize) -> Vec<String> {
    let groups: Vec<&str> = c.split('-').collect();
    let per = ((width + 1) / 5).max(1);
    let lines = groups.len().div_ceil(per);
    let per = groups.len().div_ceil(lines);
    groups.chunks(per).map(|g| g.join("-")).collect()
}

pub fn wrap(s: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut line = String::new();
    for w in s.split_whitespace() {
        if !line.is_empty() && line.len() + 1 + w.len() > width {
            out.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(w);
    }
    if !line.is_empty() {
        out.push(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_navigation() {
        let mut m = Menu::new();
        let info = Info { local_players: 1, volume: 1.0, ..Default::default() };
        assert!(m.handle(&[Nav::Accept], &info).is_empty() && !m.open);
        m.handle(&[Nav::Menu], &info);
        assert!(m.open);
        // Players on this PC: right goes 1 -> 2, left wraps 1 -> 4.
        assert_eq!(m.handle(&[Nav::Down, Nav::Down, Nav::Right], &info), [Action::LocalPlayers(2)]);
        assert_eq!(m.handle(&[Nav::Left], &info), [Action::LocalPlayers(4)]);
        // Online -> Host.
        assert_eq!(m.handle(&[Nav::Up, Nav::Accept, Nav::Accept], &info), [Action::Host]);
        // Back out and quit (asks first).
        m.handle(&[Nav::Back], &info);
        assert!(m.handle(&[Nav::Up, Nav::Up, Nav::Accept], &info).is_empty());
        assert_eq!(m.handle(&[Nav::Up, Nav::Accept], &info), [Action::Quit]);
        let mut c = Canvas::new(640, 360);
        m.draw(&mut c, &info);
        assert!(c.px.iter().any(|&p| p == GOLD));
    }

    #[test]
    fn code_splits_in_two_lines() {
        let c = "abcd-efgh-ijkm-npqr-stuv-wxyz-2345-6789-abcd-efgh-ijkm-npqr-stuv";
        let l = split_code(c, 34);
        assert_eq!(l.len(), 2);
        assert_eq!(l.join("-"), c);
        let l = split_code(c, 31);
        assert_eq!(l.len(), 3);
        assert_eq!(l.join("-"), c);
        assert!(l.iter().all(|x| x.len() <= 31));
    }
}
