//! `config.toml` next to the executable (a small key = value subset of TOML).

use std::collections::HashMap;
use std::path::Path;

pub const DEFAULT: &str = r#"# Four Swords Adventures - settings

[video]
fullscreen = false       # borderless fullscreen (F11 or Alt+Enter toggles)
internal_scale = 4       # render at N x 640x528 (4 = 2560x2112, supersampled to your screen)
widescreen = false       # experimental 16:9 (more world at the sides; map edges can show gaps)
vsync = true

[audio]
volume = 1.0

[controller]
# GameCube button = Xbox controller button.
# Xbox names: A B X Y LB RB LT RT Back Start LS RS DPadUp DPadDown DPadLeft DPadRight
A = "A"
B = "B"
X = "X"
Y = "Y"
Z = "RB"
Start = "Start"
L = "LT"
R = "RT"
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
"#;

pub struct Config {
    pub v: HashMap<String, String>,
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
        c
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
        Config { v }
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
