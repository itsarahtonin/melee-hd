# melee-hd

melee-hd is a native Rust rewrite of Super Smash Bros. Melee NTSC 1.02 (`GALE01` revision 2) for Windows, macOS (Apple Silicon), and Linux, with a simulation verified bit for bit, tick by tick against [ssbm-rs](https://github.com/itsarahtonin/ssbm-rs), real Slippi replays, and recorded play sessions.

It is built with two goals:

1. **A clean, verified, documented foundation.** Everything in the workspace — from the isolated `melee-sim` engine to the renderer (`melee-render`/`melee-gpu`), audio (`melee-audio`), input/Phob/box (`melee-input`/`melee-phob`), and Slippi (`melee-slippi`) crates and player shell — is structured so downstream projects (netplay, training packs, mods, research) can cleanly build on it, whether by depending on its crates or forking a low-churn base that is easy to keep up to date. To preserve that foundation, this repository draws a clear boundary around gameplay scope: faithful NTSC 1.02 Melee (Vanilla and Slippi rulesets), without gameplay mods, custom modes, or Slippi matchmaking.
2. **A polished standalone player and Slippi replay viewer.** Out of the box, it boots the full game from your own disc image, renders natively at high refresh rates (120 / 144 / 240+ Hz) with low input/audio latency, and serves as a fast, interactive `.slp`/`.slpz` replay viewer with full match stats.

No game data is included; all models, textures, sounds, and music are read from your own disc image when you play.

## Download and play

Grab the latest build from [Releases](https://github.com/itsarahtonin/melee-hd/releases). You need your own disc image of **Super Smash Bros. Melee NTSC 1.02** (game ID `GALE01`, revision 2) in **ISO, RVZ, CISO, GCZ, or NKit** format; other revisions are refused.

- **Windows:** Download `melee-hd.exe` and double-click it. Windows may warn about an unknown publisher while code signing is pending; choose *More info* → *Run anyway*.
- **macOS (Apple Silicon):** Download `melee-hd-macos-arm64.zip`, unpack it, and open `melee-hd.app` (targets macOS 11.0+ on Apple Silicon). Because the app is ad-hoc signed rather than notarized, allow it on first launch via *System Settings → Privacy & Security → Open Anyway* (macOS 15+) or *Control-click → Open* (macOS 14).
- **Linux:** Download `melee-hd-linux-x86_64.tar.gz`, unpack it, and run `melee-hd` in its folder. Requires a 64-bit distribution from 2022 or newer (Ubuntu 22.04+, glibc 2.35+), Vulkan or OpenGL 4.3 graphics drivers, and `zenity` for file dialogs.

On first launch, melee-hd asks for your disc image, remembers it, and boots straight into Melee. Press **Esc** at any time (or the controller shortcut) to open melee-hd's settings overlay over the game; press **Esc** again to return.

## Highlights

- **High-frame-rate rendering (120 / 144 / 240+ Hz):** Renders smoothly at your display's native refresh rate while keeping Melee's simulation strictly at 60 Hz — using **Extrapolate** (predicts the next tick on a clean state copy for high-refresh motion with zero added input latency), **Interpolate** (blends between ticks for smooth visuals), or **Off** (classic 60 Hz presentation).
- **Interactive Slippi replay viewer and match stats:** Supports both Vanilla Melee and the Slippi ruleset (including Slippi 3.20 and Frozen Pokémon Stadium 3.19+), records VS matches under the Slippi ruleset to `.slp` or compressed `.slpz`, and opens `.slp`/`.slpz` files directly by double-click, drag-and-drop, or the Replays tab. Playback includes an interactive video-player seek bar with KO stock-loss markers and hover tooltips, Slippi-style player name plates, optional *Click video to pause*, frame-stepping, speed control, and `@slippi/slippi-js`-compatible match stats (**Overall**, **Kills**, and singles **Openings & Conversions**) with clickable timestamps.
- **The complete game:** Boots from power-on through the memory card scene, opening movie, title screen, and every menu; plays all VS modes (Melee, Special Melee, Tournament, Camera Mode, etc.) across all 29 stages with items and CPUs, plus every single-player mode (Classic, Adventure, All-Star with intros, bosses, bonus stages, endings and staff roll, all 51 Event Matches, Target Test, Home-Run Contest, all six Multi-Man Melee modes, and Training) with trophies, records, and unlocks saved to a Dolphin-compatible memory card file.
- **Low latency across input, pacing, and audio:** Polls controllers just before each tick, starts each tick just in time for the display refresh (including per-monitor DXGI VBlank pacing on Windows Vulkan and opt-in NVIDIA Reflex on Windows DX12), and mixes audio sample-exact with low-latency push-woken WASAPI and opt-in ASIO output on Windows (plus optional *Early sound effects* to start SFX up to 5 ms sooner). Minimum latency is the default; an optional added-delay setting is available for CRT-like timing.
- **Visuals and disc speed:** Arbitrary resolution scaling, MSAA, widescreen and custom aspect ratios, texture filtering, sharpening, CRT filters and RetroArch presets, Vulkan/Metal/DX12/OpenGL backends (Vulkan-first with automatic DX12 fallback on Windows), and configurable disc speed (`Fast` by default, or `Console` for original drive timing).
- **Controllers, PhobGCC, and box support:** Direct GameCube adapter support, native Windows Raw Input HID polling (DualShock 4, DualSense, Switch Pro) and standard gamepads, full port assignment and rebinding in the **Controllers** tab, PhobGCC-style processing for stock controllers, USB HayBox recognition (DInput/XInput) with exact GameCube coordinates, and a built-in B0XX keyboard layout with HayBox Melee options (crouch-walk option select, ledgedash override, custom air-dodge angle, SOCD resolution).
- **Clean local storage & localization:** Nothing is written beside the executable, so melee-hd runs cleanly from read-only folders. Settings, saves, replays, session recordings, captures, and logs live in `%APPDATA%\melee-hd` (Windows), `~/Library/Application Support/melee-hd` (macOS), or `~/.config/melee-hd` (Linux); shader/pipeline caches live in `%LOCALAPPDATA%\melee-hd`, `~/Library/Caches/melee-hd`, or `~/.cache/melee-hd`. The settings UI is available in nine languages (eight machine-drafted).

## Controllers

- **GameCube adapter (Nintendo official or Mayflash in Wii U mode):** Controllers take their adapter ports directly.
  - **Windows:** Install the WinUSB driver with [Zadig](https://zadig.akeo.ie).
  - **Linux:** Copy `51-melee-hd-gcadapter.rules` (included in the Linux archive and in `crates/melee-player/linux`) to `/etc/udev/rules.d/`, run `sudo udevadm control --reload-rules`, then replug the adapter.
  - **macOS:** Works out of the box through macOS's HID driver (or directly when a driver such as `GCAdapterDriver` claims the adapter).
- **Standard gamepads & box controllers:** Standard gamepads and the keyboard take the first free ports, and unplugged controllers keep their port. USB HayBox controllers are recognized automatically (disable *Read as a box controller* if another gamepad shares their USB IDs), and any gamepad can be switched to *No deadzone, exact* in the **Controllers** tab. Pass `--no-adapter` to ignore GameCube adapters.
- **Default keyboard controls:** Arrow keys = Control Stick, `IJKL` = C-Stick, `X`/`Z`/`C`/`S` = A/B/X/Y, `D` = Z, `Q`/`W` = L/R, `Enter` = Start, `Left Shift` = stick modifier (or switch to *Layout: Box layout (B0XX)* in the Controllers tab).

## Design, scope, and other native ports

Several native Melee projects exist with different goals: [melee-pc](https://github.com/999sian/melee-pc), [YAMPP](https://github.com/sonsegajp/YAMPP), and [melee-unlocked](https://github.com/Hero88go/melee-unlocked) build on the decompilation's C source (some adding new gameplay features and expansions), and [nikhilunni/melee](https://github.com/nikhilunni/melee) is another Rust port.

melee-hd is not trying to compete on feature count with modded ports. Its focus is being as clean, exact, and well-documented a base as possible — while shipping a fast, polished player and replay viewer on top of it. Gameplay mods, netplay, and training suites belong in downstream projects built on melee-hd ([architecture](docs/architecture.md#netplay-and-other-features)), and melee-hd will not connect to Slippi's matchmaking servers.

melee-hd is the next stage of [ssbm-rs](https://github.com/itsarahtonin/ssbm-rs). Where ssbm-rs keeps the GameCube's memory layout and checks Rust functions call by call against original machine code, melee-hd rewrites the game from the [Melee decompilation](https://github.com/doldecomp/melee) and ssbm-rs into idiomatic Rust data structures, using ssbm-rs (at its [`melee-hd-base`](https://github.com/itsarahtonin/ssbm-rs/releases/tag/melee-hd-base) tag) as its behavioral and verification reference. No ssbm-rs code runs in the player.

- **Checked against a reference:** After every engine tick of whole matches and full power-on play sessions, the simulation state is compared bit for bit (including floats) against ssbm-rs. Any difference is either fixed or documented as a known divergence.
- **Plain-data, rollback-ready state:** Game state lives in plain arenas and index handles with no references, closures, or trait objects. A rollback snapshot is ~1.0–1.4 MB, and restoring a snapshot and replaying ticks allocates nothing (verified by counting-allocator tests and 7-tick rollback sync tests).
- **Isolated simulation crate:** `melee-sim` advances purely from state, controller inputs, and explicit ruleset toggles — with zero dependence on host clocks, frame rate, window size, GPU, audio, or disc timing.
- **Fast on CPU and GPU:** With SIMD/AVX2 hot-path kernels and PGO release builds, single-core headless simulation runs at ~1,700–3,900+ frames per second depending on hardware and match complexity (7.5–9.7× headless Dolphin on the worker and 8.8–14.0× on desktop against the 12× PGO target, with 8-tick rollback windows completing in ~0.4–3.5 ms; see [performance](docs/performance.md)).

## Verification

Every function in ssbm-rs's symbol table is accounted for in the [port ledger](docs/port-ledger.md): **17,995** ported and checked, **1,007** replaced by native subsystems, and **825** proven dead out of **19,827** (`0` unaccounted).

Accuracy is verified across five levels ([the oracle](docs/oracle.md)):

- **Sessions (`melee-oracle session`):** Boots from power-on with recorded play-session inputs and compares the entire game state with ssbm-rs every tick across menus, single-player modes, and memory card saves.
- **Full state (`melee-oracle diff`):** Replays matches and compares full simulation state against ssbm-rs traces every tick.
- **Replay events (`melee-oracle record` / `compare`):** Plays Slippi replays with melee-hd's recorder active and compares emitted events against the original `.slp`.
- **Rollback (`melee-oracle sync-test`):** Restores an earlier snapshot and replays 7 ticks on every tick, failing on any bit difference from a straight run.
- **Captured states & leaf functions (`leaf-check`):** Runs ported functions against mid-match ssbm-rs captures and randomized/edge-case inputs in both hardware-FMA and portable float modes.

Presentation is checked the same way: `melee-render-check` compares frames draw by draw against ssbm-rs, and `melee-audio-check` verifies sample-exact audio mixes. Every check is mutation-tested so deliberate regressions fail it. Disc-backed checks require `SSBM_DISC`; trace/capture checks also require local ssbm-rs data kept out of the repository (the six CPU-played benchmark replays in `data/bench` are included so anyone with a disc and ssbm-rs can regenerate benchmark traces).

## Building from source and CLI

Requirements:

- Rust via [rustup](https://rustup.rs) ([rust-toolchain.toml](rust-toolchain.toml) pins the exact toolchain).
- **Windows:** Visual Studio C++ build tools.
- **macOS:** Xcode Command Line Tools (`xcode-select --install`).
- **Linux:** `pkg-config`, `libasound2-dev`, and `libudev-dev` (Debian/Ubuntu equivalents).

Build a distributable player into `dist/`:

```sh
cargo run --locked -p dist                  # builds dist/melee-hd (or dist/melee-hd.exe); add -- --shortcut on Windows
cargo run --locked -p dist -- --app         # builds dist/melee-hd.app on macOS
```

For development or terminal logging, `cargo build --locked --release -p melee-player` produces `target/release/melee-hd`. You can pass `--disc path/to/melee.iso` (or set `SSBM_DISC`) to override the remembered disc, and launch matches or replays directly from the CLI:

```sh
melee-hd game.slp                           # open a Slippi replay (.slp or .slpz) directly
melee-hd --p1 fox --p2 marth --stage bf --stocks 4 --minutes 8
melee-hd --widescreen --scale 3 --msaa 4    # or --aspect 21:9; F11 or Alt+Enter for fullscreen
```

Run `melee-hd --help` for the full list of options, character names, and stage names, and see [the player docs](docs/player.md) for open issues and advanced settings.

## Contributing

Read [AGENTS.md](AGENTS.md), [the porting guide](docs/porting.md), [architecture](docs/architecture.md), and [engine notes](docs/engine.md) before making changes. [Melee's own bugs](docs/melee-bugs.md) catalogs original game defects preserved for exactness, and [Slippi's bugs](docs/slippi-bugs.md) documents Slippi quirks reproduced for exact `.slp` recordings.

Two rules matter most: never commit disc images, extracted assets, captures, or replays (the CPU-played benchmark replays in `data/bench` are the only exception), and never port from `nikhilunni/melee`'s source, which has no license.

## Code signing policy

Official Windows release binaries are built on GitHub-hosted runners from this public repository. Free code signing provided by [SignPath.io](https://signpath.io), certificate by [SignPath Foundation](https://signpath.org).

- **Roles:** The repository owner (`itsarahtonin`) serves as Author, Reviewer and Approver for all changes and release signing requests.
- **Privacy policy:** This program will not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it. The only optional network request is the GitHub Releases update check (`Settings -> Advanced -> Check for updates`, which can be turned off at any time); it performs a read-only request for the latest release tag and transmits no personal, system or telemetry data.

## License and legal

melee-hd's code is offered under GPL-3.0-or-later; see [LICENSE](LICENSE). Parts are ported from or follow Dolphin (GPL-2.0-or-later) and `@slippi/slippi-js` (LGPL-3.0-or-later), as listed in [THIRD_PARTY.md](THIRD_PARTY.md).

Builds that include PhobGCC's processing and HayBox's Melee mode (`crates/melee-phob`, ported from PhobGCC-SW and HayBox, GPL-3.0-only) are distributed under GPL-3.0.

melee-hd is ported from ssbm-rs and the Melee decompilation. The decompilation has no stated license for the original game code, and porting it does not establish ownership of that code. Super Smash Bros. Melee and its assets belong to Nintendo and HAL Laboratory. This is an unofficial project, not affiliated with or endorsed by them. The repository contains no disc image, extracted assets or captured memory, and no replays beyond the benchmark matches' CPU-played inputs; you need your own copy of the game. The project's license grants no rights to the game's assets and does not resolve the original code's licensing.
