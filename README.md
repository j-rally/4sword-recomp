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
| `crates/gba` | A built-in Game Boy Advance (ARM7 interpreter, video, link port) that runs the client program the game uploads, one per player. |
| `crates/netplay` | Online play: lockstep sessions with a host, the wire protocol, and the iroh transport (invite codes, hole punching, relays). |
| `crates/snap` | Save-state serialisation, used to send the game to players who join. |
| `crates/rt` | Boots the system: loads the DOL, sets up low memory and ties CPU, hardware and timing together. |
| `app` | The `fsa` program: window, in-game menu, frame pacing, audio output (`cpal`), controller input (SDL3), online play, rewind, config and saves. |

Timing is deterministic: each recompiled block advances a cycle counter, and interrupts, video retrace
and audio fire at exact guest times.

## Platforms

| Platform | Status |
|---|---|
| **Windows 10/11, x86-64** | Supported and tested (RTX 4070 Ti SUPER, 144 Hz display). Direct3D 12 or Vulkan GPU required. |
| Linux, x86-64 | Not tested. The code is portable (wgpu, cpal, SDL3, winit), so it may build and run. |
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

Controllers go through [SDL3](https://libsdl.org) (built into the program, no DLLs): Xbox,
PlayStation (DualShock 4, DualSense), Switch Pro and Joy-Cons, GameCube controllers on a USB adapter
(official or Mayflash in Wii U mode), 8BitDo and most other gamepads. Buttons go by position, so the
bottom face button is A whatever its label; GameCube controllers on an adapter play as themselves.

| GameCube | Xbox layout | Keyboard |
|---|---|---|
| Control stick | Left stick | Arrow keys |
| C-stick | Right stick | I J K L |
| A / B / X / Y | A / B / X / Y | X / Z / C / V |
| Z | RB | Space |
| L / R | LT / RT | Q / E |
| Start | Start | Enter |
| D-pad | D-pad | — |
| *Fast-forward* | RS (click) | Tab |
| *Rewind (hold)* | LB | Backspace |

Rebind any of these in Menu → *Controls* (choose a line, then press the new button or key), or in
`config.toml`. Rumble is passed through. F11 or Alt+Enter toggles borderless fullscreen.

The **menu** opens with the controller's Back (View) button or Esc. It's driven by the D-pad or
stick, A to choose and B to go back:
- **Play online**, **Players on this PC**, **Volume**, **Quit**.
- **Save states:** 8 slots. Save the game exactly as it is and come back to it later (the game's own
  saves work as usual).
- **Controls:** rebinding, and *Reset to defaults*.
- **Video:** resolution (1x–8x, 528p–4224p; anything above the window's size is supersampled, which
  smooths edges), widescreen, where the GBA screens go (*Auto*, *Corners* or *Bottom row*) and their
  size, fast-forward speed (2x–8x) and fullscreen.

**Rewind** keeps the last minute (a snapshot a second, compressed in the background, about 100 MB):
hold LB or Backspace to step back through it. **Fast-forward** runs the game 2–8 times faster with
the sound muted. Both are for playing alone or on one PC; online games turn them off, and loading a
save state is the host's job there.

## Multiplayer

Up to four players, each with their own Link and their own Game Boy Advance screen, in any mix of
players on one PC and online.

**On one PC:** Menu → *Players on this PC* (1–4), one controller each. Each player's GBA screen is
drawn in a corner of the window.

**Online:** one person hosts, and the others join with an invite code. No port forwarding and no
server to run.
1. The host: Menu → *Play online* → *Host a game*. The invite code goes on the clipboard (it's also
   shown in the menu). Send it to your friends.
2. Everyone else: copy the code, then Menu → *Play online* → *Join a game*. The host's game arrives in
   a few seconds.
3. Start the adventure together from the title screen.

Everyone must run the identical program: the host refuses a different build. `tools/package.sh`
builds `dist/FourSwords.zip` with the program and a plain-language guide
([docs/PLAYING.txt](docs/PLAYING.txt)). The program contains code translated from the game, so share
it only privately, with people who own the game; each player needs their own disc image.

How it works:
- **The GBAs.** The original game needs a Game Boy Advance per player in multiplayer. Each PC runs
  every player's GBA on the built-in emulator, with the client program the game uploads, and shows
  only its own players' screens.
- **Lockstep.** Every PC runs the whole game; only controller input crosses the network. The host
  merges everyone's input into one record per frame, and every PC runs exactly those records, so all
  machines stay identical. The input delay adapts to the ping: two frames on a good connection.
- **Checks.** Every two seconds each guest's machine hash is compared with the host's. If they ever
  differ, the host sends its game again and play continues.
- **Joining and leaving.** A joining player gets the host's game as a save state, so they can join
  late. If a connection drops, play goes on and that player can rejoin into the same slot.
- **When new players get a Link.** The game only takes a change in the number of players in its
  menus: plugging in a GBA mid-adventure makes it return to the title screen. So a player who joins
  mid-adventure watches until the host is back at the title screen.
- **Saves.** The host's memory card is the one that counts; a guest never writes to their own.
- **Network.** [iroh](https://iroh.computer) (QUIC) connects by key rather than IP, punches through
  home routers, and falls back to public relays. Traffic is encrypted end to end. The invite code is
  the host's public key, kept in `netplay_key.bin`, so it stays the same between sessions.

### Widescreen

Menu → *Video* → *Widescreen 16:9* (or `widescreen = true` under `[video]`). The renderer draws the
game's 608x448 picture 796 pixels wide, so you see more of the world at the sides. Menus, text, the
HUD and the Game Boy Advance overlay keep their original positions, and fades stretch to the new
edges. The game draws each area's whole map and its camera stops at the area's edge, so near an edge
the wider view would show what lies beyond it. There the field is moved sideways (on screen only)
so the view stays on the map. It changes nothing in the game itself, so it is safe online.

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

**Not yet verified**
- The rest of Level 1 (waterfall caves, boss) and Levels 2–8.
- PlayStation, Switch and GameCube-adapter controllers on real hardware (the Xbox Series controller
  is tested, stick and rumble).
- Platforms other than Windows.

**Multiplayer**
- 2–4 players on one PC and online, with per-player GBA screens, in Hyrulean Adventure and Shadow
  Battle.
- Tested with real-game sessions between processes over iroh, with every hash matching:
  - thousands of frames;
  - late joins and rejoins;
  - joins at the title screen and mid-adventure;
  - 4 players, one of them forced through a relay (`FSA_NET_RELAY_ONLY=1`), as between two strict
    home routers.
- Between two computers: Windows (this repo's main machine) hosting a Linux build on a second PC,
  with `FSA_NET_ANY_BUILD=1` so the two builds can play together.
  - The Linux build reproduces the Windows 6,000-frame hash baseline exactly.
  - Online through a relay: 27,500 frames from boot into Level 1, every one of 459 hashes matching.
  - A mid-level join through a relay: 11 MB of state in about 90 s, then in step.
- Across networks: the `netplay` GitHub Actions workflow joins a host on another network with
  `toy_peer` (the real session and transport, with a toy machine instead of the game).
  - Home PC to GitHub's servers: joined in 1.4 s, 60 ms ping, every hash matching.
  - The same through a relay: 45 ms ping, every hash matching. The 7 MB state took about a minute
    to arrive, because the public relays are slow.

## Development tools

- `FSA_FIXED_TIME=1` makes runs bit-identical; `FSA_HASH=N` prints RAM/register hashes every N frames.
- `FSA_INTERP=2` runs the interpreter with the recompiled code's timing, as a reference.
- `--headless N` runs N frames without a window; `--dump-from`/`--dump-every` write frames to PNG.
- `FSA_INPUT` takes a scripted input string (`field:buttons,...`); `tools/route.py` builds routes.
- `FSA_SERVE=1` with `tools/play.py` drives a running headless instance step by step, saving frames
  and logging every input to `dumps/play_log.txt`.
- `tools/vpad.py` drives a virtual Xbox 360 pad (ViGEmBus) and logs rumble.
- `FSA_CARD=path` uses a scratch memory card file instead of the real save.
- `--host` / `--join CODE` with `--headless N` run a headless online session, printing hashes to
  compare (`FSA_NET_WAIT`, `FSA_NET_LOCAL`, `FSA_NET_NAME`).
- `FSA_NAV="frame:menu,frame:down,..."` drives the menu; `FSA_UI_SHOT=N` saves the overlay to PNG.
- `cargo test -p netplay` runs sessions of 2–4 players over a simulated lossy network.

## Legal

This project is not affiliated with or endorsed by Nintendo. It contains no copyrighted game code or
assets; you must supply a disc image of a game you own.
