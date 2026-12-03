//! First run and errors for people who just double-click the program: find the disc image (asking
//! for it once if needed), and show problems in a message box instead of vanishing silently.

use std::path::{Path, PathBuf};

pub const GAME_ID: &str = "G4SE01";

/// A message box (release builds have no console to print to).
pub fn message(title: &str, text: &str, error: bool) {
    eprintln!("{title}: {text}");
    #[cfg(windows)]
    {
        let _ = rfd::MessageDialog::new()
            .set_title(title)
            .set_description(text)
            .set_level(if error { rfd::MessageLevel::Error } else { rfd::MessageLevel::Info })
            .set_buttons(rfd::MessageButtons::Ok)
            .show();
    }
    #[cfg(not(windows))]
    let _ = error;
}

/// A crash shows a message and leaves crash.log next to the program.
pub fn install_panic_hook(base: PathBuf) {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default(info);
        let text = format!("{info}\n\n{}", std::backtrace::Backtrace::force_capture());
        let _ = std::fs::write(base.join("crash.log"), &text);
        message("Four Swords Adventures crashed", &format!("{info}\n\nDetails were saved to crash.log next to the program."), true);
    }));
}

/// Why this file can't be used, if it can't.
fn check(p: &Path) -> Result<(), String> {
    let d = disc::Disc::open(p).map_err(|e| format!("Couldn't read {}: {e}", p.display()))?;
    if d.game_id != GAME_ID {
        return Err(format!(
            "{} is game {:?}, not The Legend of Zelda: Four Swords Adventures (USA, {GAME_ID}).",
            p.display(),
            d.game_id
        ));
    }
    Ok(())
}

/// The disc image: the command line, then config.toml's game.disc, then any image in the current
/// folder or the program's folder; otherwise ask (and remember the answer).
pub fn find_disc(arg: Option<PathBuf>, cfg: &mut crate::config::Config, exe_dir: &Path) -> Option<PathBuf> {
    let saved = Some(cfg.get("game.disc")).filter(|s| !s.is_empty()).map(PathBuf::from);
    for p in [arg, saved, disc::find_image("."), disc::find_image(exe_dir)].into_iter().flatten() {
        match check(&p) {
            Ok(()) => return Some(p),
            Err(e) => eprintln!("{e}"),
        }
    }
    message(
        "Four Swords Adventures",
        "Pick your Four Swords Adventures disc image (USA, .iso / .gcm / .ciso).\n\nYou need your own copy of the game: dump your disc with a Wii or a homebrew-enabled GameCube. It's remembered after this, or put it next to the program.",
        false,
    );
    loop {
        let p = pick_file()?;
        match check(&p) {
            Ok(()) => {
                cfg.set("game.disc", &p.to_string_lossy());
                return Some(p);
            }
            Err(e) => message("That isn't the right disc image", &e, true),
        }
    }
}

#[cfg(windows)]
fn pick_file() -> Option<PathBuf> {
    rfd::FileDialog::new().set_title("Your Four Swords Adventures disc image").add_filter("GameCube disc image", &["iso", "gcm", "ciso"]).add_filter("All files", &["*"]).pick_file()
}

#[cfg(not(windows))]
fn pick_file() -> Option<PathBuf> {
    eprintln!("Pass the disc image's path, or put it next to the program.");
    None
}
