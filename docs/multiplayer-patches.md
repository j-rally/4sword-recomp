# Multiplayer research spike: how the game talks to Game Boy Advances

Status: research. Decision needed (see the end).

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
