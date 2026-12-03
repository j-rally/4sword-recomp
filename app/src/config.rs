//! `config.toml` next to the executable (a small key = value subset of TOML).

use std::collections::HashMap;
use std::path::Path;

pub const DEFAULT: &str = r#"# Four Swords Adventures - settings

[game]
disc = ""                # your disc image (empty: look next to the program, else ask)
fast_forward = 3         # fast-forward speed (2-8 x)

[video]
fullscreen = false       # borderless fullscreen (F11 or Alt+Enter toggles)
internal_scale = 4       # render at N x 640x528 (4 = 2560x2112, supersampled to your screen)
widescreen = false       # experimental 16:9 (more world at the sides; map edges can show gaps)
vsync = true
gba_screens = "auto"     # where Game Boy Advance screens go: auto (beside the picture if there's room), corners, bottom
gba_size = "medium"      # small, medium, large

[audio]
volume = 1.0

[players]
local = 1                # players on this PC, each with their own controller (1-4)

[online]
name = ""                # your name in online games (empty: your Windows user name)

[controller]
# GameCube button = controller button (or change them in the menu: Controls).
# Names are the Xbox ones, by position: A = bottom face button (Cross on PlayStation, B on
# Switch), B = right, X = left, Y = top. Also LB RB LT RT Back Start LS RS DPadUp DPadDown
# DPadLeft DPadRight. GameCube controllers on an adapter always play as themselves.
A = "A"
B = "B"
X = "X"
Y = "Y"
Z = "RB"
Start = "Start"
L = "LT"
R = "RT"
fast_forward = "RS"      # press to switch fast-forward on/off (offline)
rewind = "LB"            # hold to go back in time (offline)
deadzone = 0.12
rumble = true

[keyboard]
# Arrows = control stick, IJKL = C-stick
A = "X"
B = "Z"
X = "C"
Y = "V"
Z = "Space"
Start = "Enter"
L = "Q"
R = "E"
fast_forward = "Tab"
rewind = "Backspace"
"#;

pub struct Config {
    pub v: HashMap<String, String>,
    path: Option<std::path::PathBuf>,
}

impl Config {
    pub fn load(path: &Path) -> Config {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(_) => {
                let _ = std::fs::write(path, DEFAULT);
                DEFAULT.to_string()
            }
        };
        let mut c = Config::parse(DEFAULT);
        c.v.extend(Config::parse(&text).v);
        c.path = Some(path.to_path_buf());
        c
    }

    /// The default settings (not tied to a file).
    pub fn defaults() -> Config {
        Config::parse(DEFAULT)
    }

    fn parse(text: &str) -> Config {
        let mut v = HashMap::new();
        let mut section = String::new();
        for line in text.lines() {
            let line = match line.find('#') {
                Some(i) if !line[..i].contains('"') || line[..i].matches('"').count() % 2 == 0 => &line[..i],
                _ => line,
            }
            .trim();
            if line.starts_with('[') && line.ends_with(']') {
                section = line[1..line.len() - 1].trim().to_string();
            } else if let Some((k, val)) = line.split_once('=') {
                let val = val.trim().trim_matches('"').to_string();
                v.insert(format!("{}.{}", section, k.trim()), val);
            }
        }
        Config { v, path: None }
    }

    /// Change a setting and write it to the file (keeping the file's comments and layout).
    pub fn set(&mut self, k: &str, val: &str) {
        self.v.insert(k.to_string(), val.to_string());
        let Some(path) = &self.path else { return };
        let Some((section, key)) = k.split_once('.') else { return };
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let quoted = if val.parse::<f64>().is_ok() || val == "true" || val == "false" { val.to_string() } else { format!("\"{val}\"") };
        let mut out: Vec<String> = Vec::new();
        let mut cur = String::new();
        let mut done = false;
        let mut section_end: Option<usize> = None;
        for line in text.lines() {
            let t = line.trim();
            if t.starts_with('[') && t.ends_with(']') {
                if cur == section && !done {
                    section_end = Some(out.len());
                }
                cur = t[1..t.len() - 1].trim().to_string();
            } else if cur == section && !done {
                if let Some((lk, _)) = t.split_once('=') {
                    if lk.trim() == key {
                        let comment = line.find('#').filter(|&i| line[..i].matches('"').count() % 2 == 0).map(|i| format!("  {}", line[i..].trim())).unwrap_or_default();
                        out.push(format!("{key} = {quoted}{comment}"));
                        done = true;
                        continue;
                    }
                }
            }
            out.push(line.to_string());
        }
        if !done {
            match section_end {
                Some(i) => out.insert(i, format!("{key} = {quoted}")),
                None if cur == section => out.push(format!("{key} = {quoted}")),
                None => {
                    out.push(String::new());
                    out.push(format!("[{section}]"));
                    out.push(format!("{key} = {quoted}"));
                }
            }
        }
        let _ = std::fs::write(path, out.join("\n") + "\n");
    }

    pub fn get(&self, k: &str) -> &str {
        self.v.get(k).map(|s| s.as_str()).unwrap_or("")
    }
    pub fn bool(&self, k: &str) -> bool {
        matches!(self.get(k), "true" | "1" | "yes")
    }
    pub fn f32(&self, k: &str, d: f32) -> f32 {
        self.get(k).parse().unwrap_or(d)
    }
    pub fn u32(&self, k: &str, d: u32) -> u32 {
        self.get(k).parse().unwrap_or(d)
    }
}
