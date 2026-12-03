# Multiplayer research spike: how the game talks to Game Boy Advances

Status: route 1 (native fake GBA) chosen and in progress. The game boots, links and starts a
four-player Hyrulean Adventure with four fake GBAs; sub-screens are not drawn yet.

## What the game does

- **Port probing.** From boot, the game probes every controller port with JOY BUS commands
  `0x00` (status) and `0xFF` (reset) from the SDK's SI code (`80074xxx`, run from interrupt
  callbacks). A port that answers as a GBA (`00 04 <status>`) shows as a connected GBA in the
  menus.
- **Menu flow.**
  1. Hyrulean Adventure, then a player-count screen ("Single-Player Game" … "Four-Player Game").
     The screen notes "P1: GBA or controller, P2–P4: GBA only".
  2. A connection screen with one slot per player and a GBA icon per port.
  3. With fake GBAs on ports 1 and 2, both icons show as connected, and the game keeps polling them
     with `00`/`FF`.
- **Status byte.** The third byte of the status reply is JOYSTAT.
  - With the "GBA has data" bit (`0x08`) plus `0x02` or `0x20`, the game starts reading the GBA
    (`0x14`, JOY_TRANS). This is the start of the SDK's JoyBoot handshake.
  - JoyBoot computes its session key on the DSP (`GBAKey.c`, "GBA - unexpected dsp call" in the
    DOL). Our DSP runs the real microcode, so that part works.
- **The program sent to each GBA.** It is `GC4Sword_usa/Agb/client_thread.arc`, a RARC holding
  `client_thread.bin`.
  - It is a 33,436-byte GBA multiboot image: ARM/Thumb code, sprite and sine tables, game codes
    `g4sj01`/`g4se01`.
  - It is a real client. It draws each player's sub-screen (houses, caves) on the GBA from data
    the GameCube streams to it, and it sends the player's buttons back.
- **Related assets.**
  - TV-side GBA overlay layouts: `main_gba_window.blo/.btk`, used in single player for the
    "GAME BOY ADVANCE SP" window.
  - Per-player "GBA unplugged" images: `kk_gbaOut{1..4}P_*.bti`.
  - Player-coloured GBA strings: `P1agb01` … `P4agb01`.

## Routes to multiplayer

1. **Native fake GBA (no emulator).**
   - Answer JoyBoot like the GBA BIOS: the key exchange and program upload, with the program
     discarded.
   - Then speak the client's own protocol in Rust: decode the screen data the game streams into a
     per-player sub-screen image, and encode each player's controller into the client's input
     packets.
   - Requires reverse engineering the 33 KB client and the game's GBA manager. Largest effort and
     uncertainty. Self-contained result: no GBA BIOS, nothing extra to supply.
2. **Embedded GBA emulation**, as Dolphin does with mGBA. Run four instances of the client and
   wire them to the SI ports.
   - Each instance draws its player's sub-screen, which we show as a panel.
   - Each player's controller drives their GBA instance.
   - Much less reverse engineering, and proven to work in Dolphin.
   - Needs an emulator dependency (mGBA is MPL-2.0, a C library). JoyBoot may need a GBA BIOS file
     supplied by the user; booting the client image directly with a faked handshake would avoid
     that.
   - Deterministic, so it works with lockstep netplay.
3. **Hook the game's GBA manager (PowerPC side).**
   - Replace "GBA connected / booted / sent input / receive screen" with native functions.
   - Draw sub-screens with the game's own single-player overlay renderer, once per player.
   - Needs the game-side manager mapped (readable with our PowerPC tools). The per-player overlay
     reuse is unproven.

Netplay (lockstep, invites, lobby, overlay UI) is independent of which route is chosen.

## Tools added for this research

- `FSA_FAKE_GBA=0,1` makes ports answer as GBAs and logs their traffic.
  - `FSA_GBA_STAT=hex` sets the status byte.
  - The serve-mode command `gba MASK` switches ports at run time.
- Serve-mode commands `save FILE` and `load FILE`. `tools/serve_cmd.py` sends one command.
- `--extract DISC_PATH OUT` copies a file from the disc image. `--state-raw` decompresses a save
  state.

## Native fake GBA: progress

Run with `FSA_FAKE_GBA=0,1,2,3` (ports that act as GBAs); `FSA_LOG_GBA=1` logs the link traffic
and every packet. Each fake GBA takes its buttons from the controller on the same port.

1. **JoyBoot (done).** `crates/hw/src/gba.rs` answers like the GBA BIOS: key exchange, encrypted
   upload with CRC check, check value, game-code echo. The DSP half of the key exchange is emulated
   in `crates/dsp` (the SDK's key task, detected by hash, also when the task manager switches to it
   again for the next port).
2. **Client link layer (done).** The uploaded program is a stub that unpacks the real client (LZ77)
   to `0x02025800` (`tools/gbadis.py unpack`). Its link protocol, reimplemented in `gba.rs`:
   - JOY reset: the client offers its game code (status `0x28`); the game echoes it (`0x30`),
     writes 4 and reads an 8-word info block. A fresh client reports zeros; the game then assigns
     one with a block exchange (word `2` + 8 words, read back) and re-handshakes, after which the
     game writes a word that the client echoes.
   - Data phase: packets of 26/24/16/12 words (header bits 25..24); type in bits 31..28, sequence
     in 23..22, checksum (byte sum of words 2..) in the low byte. After each packet the game reads
     one reply word: `crc8(keys) << 24 | keys << 8 | status` (keys: A B Select Start Right Left Up
     Down R L; status 1, or 2/3 to acknowledge bulk/stream ends; CRC-8 polynomial 0xCD).
   - Types: 5 per-frame sprites/state, 6/7/8 bulk transfer to a target (palette, BG maps, VRAM,
     optionally LZ-compressed), 9 flags, 10/11/12 a 256-byte stream, 13 scene switch.
3. **Built-in GBA (done).** Instead of reimplementing the client's drawing, `crates/gba` runs the
   uploaded program itself: an ARM7TDMI interpreter, GBA memory, DMA, interrupts, the display and
   the JOY BUS registers, with BIOS calls done in Rust. Once the upload finishes, the link hands
   every JOY command to it (header byte `0xC4` = 1, the JOY BUS boot mode the BIOS sets) and
   clocks it from the GameCube's time base, so it stays deterministic and is part of save states.
   `FSA_GBA_LINK_ONLY=1` uses the protocol reimplementation above instead (no picture).
4. **Panels (done).** The window draws each GBA's screen in the side bars, or in the corners when
   there is no room. `FSA_GBA_SHOT=N` writes `dumps/gba{port}_{frame}.ppm` every N GBA frames.
5. **Verified in play.** A 4-player Hyrulean Adventure game reaches Level 1. When P1 leads the
   group into a house, P1's GBA draws the interior (room, NPC, the four Links, hearts and Force
   Gem count) while the other GBAs show "Look at the TV screen". Input scripts can drive every
   pad: `FSA_INPUT="100:2/a,106:2/"` presses A on pad 2.
