//! The game's PowerPC code, statically recompiled to Rust by `recomp` into `src/gen/`
//! (generated locally from your disc image; never committed).

#[path = "gen/mod.rs"]
mod gen;

pub use gen::ENTRIES;
