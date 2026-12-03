# 4sword-recomp

A native PC port of **The Legend of Zelda: Four Swords Adventures** (GameCube, USA, `G4SE01`), made by
statically recompiling the game's PowerPC code to Rust and running it on a Rust re-implementation of the
GameCube hardware.

**This repository contains no game code or data.** You need your own copy of the game as a disc image.
The recompiler turns that image into Rust source on your machine. The generated code, the built
executable and your saves stay local and are git-ignored.

## How it works

| Crate | What it does |
|---|---|
| `crates/disc` | Reads the disc image (`.ciso`/`.iso`/`.gcm`) and exposes `main.dol` and the file system. |
| `crates/recomp` | The static recompiler: translates every PowerPC instruction in `main.dol` to Rust, grouped into functions with a block dispatcher. |
| `crates/game_code` | Generated output of `recomp` (`src/gen/`, never committed). |
| `crates/cpu` | Gekko CPU state, big-endian memory and a full interpreter, which serves as the fallback for code entered at unexpected addresses and as the reference for testing the recompiled code. |
| `crates/hw` | The console hardware at register level: interrupts, video timing, controllers, disc drive, memory card, audio streaming and the GX command FIFO. The game's own SDK code runs unchanged. |
| `crates/gfx` | GX graphics on `wgpu` (Direct3D 12 / Vulkan / Metal): vertex loading, transform and lighting, TEV shaders generated as WGSL, all texture formats, EFB copies, and rendering at a multiple of the native resolution. Drawing runs on its own thread. |
| `crates/dsp`, `crates/dsp_code` | The audio DSP, running the game's own microcode. `dsp_code` optionally holds handlers specialised to that microcode (generated locally, never committed). |
| `crates/rt` | Boots the system: loads the DOL, sets up low memory and ties CPU, hardware and timing together. |
| `app` | The `fsa` program: window, frame pacing, audio output (`cpal`), controller input (`gilrs`), config and saves. |

Timing is deterministic: each recompiled block advances a cycle counter, and interrupts, video retrace
and audio fire at exact guest times.

## Platforms

| Platform | Status |
|---|---|
| **Windows 10/11, x86-64** | Supported and tested (RTX 4070 Ti SUPER, 144 Hz display). Direct3D 12 or Vulkan GPU required. |
| Linux, x86-64 | Not tested. The code is portable (wgpu, cpal, gilrs, winit), so it may build and run. |
| macOS | Not tested. It should build in principle (wgpu uses Metal); controller support is unverified. |

A fairly fast CPU is needed: the emulated audio DSP and the game itself share about 16 ms per frame on
the emulation thread.

## Building

Requirements: Rust (stable, MSVC toolchain on Windows), Python 3 only for the optional DSP step, and a
Four Swords Adventures (USA) disc image.

```powershell
# 1. Generate the game code from your disc image (writes crates/game_code/src/gen/)
cargo run --release -p recomp -- --disc "path\to\Four Swords Adventures (USA).ciso"

# 2. Build the game
cargo build --release -p fsa
```

The first build of the generated code takes a long time; later builds are incremental.

Optional, for faster audio: run the game once, dump the DSP microcode (`dumps/dsp_iram.bin`, written by
the DSP debug dump), then `python tools/gen_dsp.py` and rebuild. Without it the DSP runs on the plain
interpreter.

## Running

Put the disc image next to `target\release\fsa.exe` (or in the current folder), or pass its path:

```powershell
.\target\release\fsa.exe "path\to\Four Swords Adventures (USA).ciso"
```

On first run, `config.toml` is created next to the program with video, audio, controller and keyboard
settings. Saves go to `saves\MemoryCardA.raw` next to the program.

### Controls

| GameCube | Xbox controller | Keyboard |
|---|---|---|
| Control stick | Left stick | Arrow keys |
| C-stick | Right stick | I J K L |
| A / B / X / Y | A / B / X / Y | X / Z / C / V |
| Z | RB | Space |
| L / R | LT / RT | Q / E |
| Start | Start | Enter |
| D-pad | D-pad | — |

All bindings and the stick deadzone can be changed in `config.toml`. Rumble is passed through.
F11 or Alt+Enter toggles borderless fullscreen; the game starts in a window.

### Widescreen (experimental)

Set `widescreen = true` under `[video]` in `config.toml` for a 16:9 picture. The renderer draws the
game's 608x448 picture 796 pixels wide, so you see more of the world at the sides. Menus, text, the
HUD and the Game Boy Advance overlay keep their original positions, and fades stretch to the new
edges. Cutscenes and menus look right. In the field, the game only streams in the map tiles that a
4:3 screen needs, so the extra strip (mostly on the right) often shows the background instead of the
map. Fixing that needs a patch to the game's tile streaming, so widescreen is off by default.

## Current status

Playable single-player, with no known emulation bugs at the time of writing.

**Verified working**
- Boot, intro, title screen, file select, the Four Sword cutscene and the level map.
- Level 1 (Lake Hylia), played through most of the stage: sword, boomerang and Fire Rod (including
  spreading grass fires), lifting and throwing, all four formations, single-Link control, swimming,
  dialogue and signs, Game Boy Advance overlay sections, switches and bridges, enemies, and the
  Shadow Link encounter.
- Death, Game Over, saving to the memory card, continuing and restarting a stage.
- A steady 60 frames per second with no audio underruns in the heaviest scenes tested.
- Deterministic runs: 6,000-frame RAM/register hashes reproduce exactly, and the recompiled code
  matched the interpreter bit for bit for about 17,000 frames.

**Partly working**
- Widescreen: correct in cutscenes and menus. In the field, map tiles are missing at the sides
  (see above).

**Not yet verified**
- The rest of Level 1 (waterfall caves, boss) and Levels 2–8.
- Stick feel and rumble on a physical Xbox controller (tested with a virtual pad).
- Platforms other than Windows.

**Not supported**
- Multiplayer. The original needs a Game Boy Advance per player; this would need GBA link emulation.

## Development tools

- `FSA_FIXED_TIME=1` makes runs bit-identical; `FSA_HASH=N` prints RAM/register hashes every N frames.
- `FSA_INTERP=2` runs the interpreter with the recompiled code's timing, as a reference.
- `--headless N` runs N frames without a window; `--dump-from`/`--dump-every` write frames to PNG.
- `FSA_INPUT` takes a scripted input string (`field:buttons,...`); `tools/route.py` builds routes.
- `FSA_SERVE=1` with `tools/play.py` drives a running headless instance step by step, saving frames
  and logging every input to `dumps/play_log.txt`.
- `tools/vpad.py` drives a virtual Xbox 360 pad (ViGEmBus) and logs rumble.
- `FSA_CARD=path` uses a scratch memory card file instead of the real save.

## Legal

This project is not affiliated with or endorsed by Nintendo. It contains no copyrighted game code or
assets; you must supply a disc image of a game you own.
