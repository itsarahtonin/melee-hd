# Third party provenance

melee-hd is offered under GPL-3.0-or-later; [LICENSE](LICENSE) contains that license. Files ported from or following other projects say so in their headers, and copied files keep their SPDX notices. The project license doesn't replace upstream terms or grant rights to Nintendo's and HAL's original code or data: the game's models, textures, sounds and music are read from the player's own disc at run time and are never in the repository.

## ssbm-rs

[ssbm-rs](https://github.com/itsarahtonin/ssbm-rs) (GPL-3.0-or-later, same author) is the reference the simulation is checked against, at its [`melee-hd-base`](https://github.com/itsarahtonin/ssbm-rs/releases/tag/melee-hd-base) tag. Its crates (`gekko-fp`, `ssbm-disc`, `ssbm-game`, `ssbm-rt`, `ssbm-slippi`, `ssbm-types`) are git dependencies of the checking tools only; `crates/melee-player/tests/runtime_deps.rs` keeps them out of the player. Code ported or copied from it at that tag:

- `crates/gekko-fp`: a copy of ssbm-rs's `gekko-fp`, changed for speed; `tests/upstream` holds the unchanged source it is compared with.
- `crates/melee-ax`, `crates/melee-gx`, `crates/melee-gpu`: ported from ssbm-rs's `ssbm-ax`, `ssbm-gx` and `ssbm-render`.
- `crates/melee-slippi/src/{replay,denylist}.rs`: from ssbm-rs's `ssbm-slippi`.
- `crates/melee-input/src/adapter.rs`: the controller calibration, from ssbm-rs's player.

## Melee decompilation

Names, structure, type layouts and the generated tables (`tools/structgen`, `tools/tables`) follow [doldecomp/melee](https://github.com/doldecomp/melee). The decompilation states no license for the original game code. The tables transcribed from the game's executable (`crates/melee-sim/src/game/ft/motion_tables.rs`, `kind_tables.rs`, `co/kind_callbacks.rs`, `it/tables_gen.rs`) hold function addresses, flags and file names, the kind of data the decompilation's C source carries.

## Dolphin

Floating-point behavior, the DSP's AX mixing and the GPU's formats and rendering follow or are ported from [Dolphin](https://github.com/dolphin-emu/dolphin) (GPL-2.0-or-later), mostly by way of ssbm-rs:

- `crates/gekko-fp`: the interpreter's float semantics, paired singles and the estimate tables (`src/lib.rs`, `src/paired.rs`, `src/estimate.rs`, and the same in `tests/upstream`); the test vectors in `tests/estimate.rs` come from Dolphin's UnitTests.
- `crates/melee-ax`: the AX microcode's DSP HLE and the DSP accelerator (`src/lib.rs`, `src/accelerator.rs`), the parameter block's layout (`src/pb.rs`) and the free DSP ROM's coefficient generator (`src/coefs.rs`).
- `crates/melee-gx`: command formats and register layouts (`src/lib.rs`, `src/tev.rs`), texture and vertex formats (`src/texture.rs`, `src/vertex.rs`), the FIFO log format (`src/dff.rs`) and the software renderer's transform unit (`src/xform.rs`).
- `crates/melee-gpu`: the software renderer's TEV, sampler, rasterizer, texture encoder and XFB encoding (`src/lib.rs`, `src/encode.rs`, `src/xfb.rs`, `src/gx.wgsl`, `src/xfb.wgsl`).

## Slippi

- [slippi-ssbm-asm](https://github.com/project-slippi/slippi-ssbm-asm) (GPL-3.0): the Slippi ruleset's codes, UCF 0.84 and the determinism fixes (`crates/melee-sim/src/game/ucf.rs`, `game/slippi.rs`), and the playback codes (`game/playback.rs`), are ported from these codes' machine code. `tools/bench` embeds its Boot to Playback Scene, Init Player Data, Init Stage Data and ExtendPlayerBlock codes (`src/matches.rs`, `src/gecko_words.rs`).
- [project-slippi/dolphin](https://github.com/project-slippi/dolphin) (GPL-2.0-or-later): the replay format follows its `SlippiGame`, and the playback denylist is generated from its injection lists at `41a7a3a1` (`crates/melee-slippi`); the playback codes are the set it ships.
- [@slippi/slippi-js](https://github.com/project-slippi/slippi-js) (LGPL-3.0-or-later, v9.1.3): `crates/melee-slippi/src/stats/` ports its match-statistics calculators (inputs, actions, stocks, combos, conversions, overall metrics), Melee move table, and aerial landing-lag data under GPL-3.0-or-later.

## slpz

[slpz](https://github.com/AlexanderHarrison/slpz) (MIT OR Apache-2.0, Copyright (c) 2018 Alex Harrison) defines the `.slpz` format Slippi's community tools write. `crates/melee-slippi/src/slpz.rs` is ported from its library at 1.3.0 (used under MIT; its header carries the notice), so melee-hd's `.slpz` files equal the slpz tool's byte for byte. It links zstd through the `zstd` crate, as the rest of melee-hd does, rather than depending on `slpz`, whose `thin` zstd feature Cargo would unify into every build's zstd.

## PhobGCC

[PhobGCC-SW](https://github.com/PhobGCC/PhobGCC-SW) (GPL version 3, no "or later"; its contributors are listed in its `CONTRIBUTORS.md`): `crates/melee-phob` is ported from its `PhobGCC/common` (`stick.h`, `filter.h`, `curveFitting.h`, and the stick pipeline, calibration steps and trigger output of `phobGCC.h`) and the RP2040 board's trigger reads, at `b4f175ea` (v0.31). That crate is GPL-3.0-only, as each of its files says, and the rest of melee-hd only calls into it; builds that include it are distributed under GPL-3.0. `curveFitting.h` is itself by Rowan Easter-Robinson, released into the public domain. `tools/phob-check` builds PhobGCC-SW's own source from a checkout at that commit into its tests only, as the oracle melee-phob is compared with; nothing of it is in the repository or the player.

## HayBox

[HayBox](https://github.com/JonnyHaystack/HayBox) (GPL version 3, no "or later"; by Jonathan Haylett, with the contributors its history lists): `crates/melee-phob/src/haybox.rs` is ported from its Melee mode (`src/modes/Melee20Button.cpp` and its header), the SOCD resolution of `src/core/socd.cpp` and `src/core/InputMode.cpp`, `ControllerMode::UpdateDirections`, the input and output state of `include/core/state.hpp` and the Melee mode's defaults in `HAL/pico/include/config_defaults.hpp`, at `2cffcd23` (firmware 3.1.0). It plays the keyboard's box layout. It's GPL-3.0-only, as its header says, inside the same GPL-3.0-only crate as PhobGCC's port. `crates/melee-input/src/boxes.rs` is melee-hd's own: it recognizes HayBox's USB ids and reads its DInput and XInput reports, whose formats come from HayBox's backends (`HAL/pico/src/comms/DInputBackend.cpp`, `XInputBackend.cpp`) and the MIT-licensed `TUGamepad` report it builds on; no code is taken from those.

## NKit

[NKit](https://github.com/Nanook/NKit) (MIT, Copyright (c) 2018 Nanook) defines the GameCube NKit image format. `crates/melee-data/src/nkit.rs` follows its reader (`NKit/Containers/NKitAsIso.cs`) at v3.2.2 (`35208957`): the header's fields, the gaps' encodings and NKit's rules for the zeros a gap starts with, so the disc restored is the one NKit's own reader restores (used under MIT; its header carries the notice). The junk between files is nod's GameCube junk generator (`nod::util::lfg`, a dependency). NKit's tool itself is in no build: its release made the test image from the disc, outside the repository.

## Aurora

[Aurora](https://github.com/encounter/aurora) (MIT) is a design reference for the renderer's pipeline cache (`crates/melee-player/src/pipelines.rs`). No code is taken from it.

## librashader

[librashader](https://github.com/SnowflakePowered/librashader) (MPL-2.0 OR GPL-3.0-only, by Ronny Chan and its contributors) draws the Screen filter's RetroArch presets (`.slangp`) at the player's present (`crates/melee-gpu/src/preset.rs`, the `presets` feature, on in the player and `melee-render-check`; milestone 7's task 18). It's a crates.io dependency at 0.12.1, used unchanged under MPL-2.0: its crates (`librashader-runtime-wgpu`, `-runtime`, `-common`, `-presets`, `-preprocess`, `-reflect`, `-pack`, `-cache`) keep their own license, and a binary release offers their source as MPL-2.0 asks (crates.io's, at that version). It compiles a preset's shaders with glslang and SPIRV-Cross, C++ the `glslang-sys` and `spirv-cross-sys` crates vendor and build with the `cc` crate (both MIT OR Apache-2.0 crates; glslang itself is BSD-3-Clause, BSD-2-Clause, MIT and Apache-2.0 by file, SPIRV-Cross Apache-2.0 and MIT with Khronos's free-use notice), so building the player needs a C++ compiler (MSVC, GCC or Clang). One preset is shipped, crt-royale (below); for others the player points the panel at a folder of their own, such as libretro's [slang-shaders](https://github.com/libretro/slang-shaders), whose files' licenses vary.

## crt-royale

The Screen filter's CRT (royale) is crt-royale from libretro's [slang-shaders](https://github.com/libretro/slang-shaders) at commit [`02bf134555c4595bd6b69be89feaff923da83754`](https://github.com/libretro/slang-shaders/tree/02bf134555c4595bd6b69be89feaff923da83754) (2026-11-20; Sarah approved bundling it on 2026-11-29). `crates/melee-gpu/slang-shaders/` holds `crt/crt-royale.slangp` and every file it pulls in (its 12 passes, their `#include`s and its 6 mask images) at their upstream paths, byte for byte (`melee_gpu::royale::FILES` lists each one's git blob id at that commit, which `royale::tests::upstream_files_are_unchanged` checks), with crt-royale's `LICENSE.TXT` (the GPL-2 text). They're built into the player and written into its cache folder as the preset loads (`crates/melee-gpu/src/royale.rs`, whose header names the source, commit and authors). Each file's license, read file by file on 2026-11-29:

- `crt/shaders/crt-royale/src/` (17 files with a notice): Copyright (C) 2014 TroggleMonkey, GPL-2.0-or-later ("either version 2 of the License, or any later version"), used under GPL-3.0. `geometry-functions.h`'s `get_border_dim_factor` follows cgwg's crt-geom (Copyright (C) 2010-2012 cgwg), also GPL-2.0-or-later.
- `crt/crt-royale.slangp`, the three two-line pass wrappers (`crt-royale-bloom-approx.slang`, `crt-royale-geometry-aa-last-pass.slang`, `crt-royale-scanlines-horizontal-apply-mask.slang`), `src/user-cgp-constants.h`, `user-settings.h` and the six `Tileable*.png` masks carry no notice of their own; they're crt-royale's, in its folder, which its `LICENSE.TXT` covers, and are taken as GPL-2.0-or-later with the rest of crt-royale.
- `blurs/shaders/royale/` (`blur9fast-vertical.slang`, `blur9fast-horizontal.slang`, `vertex-shader-blur-fast-vertical.h`, `vertex-shader-blur-fast-horizontal.h`) and `include/` (`blur-functions.h`, `gamma-management.h`, `quad-pixel-communication.h`, `special-functions.h`): Copyright (C) 2014 TroggleMonkey, MIT, the notice in each file.
- `include/compat_macros.inc` is **melee-hd's own** (GPL-3.0-or-later), not slang-shaders': slang-shaders' file of that name (by hunterk, 2017-2019) states no license and the repository has none, so it isn't shipped. melee-hd's file defines only the HLSL-to-GLSL names the bundled passes use, so the upstream files that include it build unchanged; its header says it stands in for slang-shaders' include.

crt-royale was written by TroggleMonkey, ported to slang by hunterk, with changes by Hyllian, BearOso, Bennett Rennier and Stuart Carnie (slang-shaders' history).

## Cargo dependencies

`Cargo.lock` records the crates and versions built; their licenses apply to them. All are compatible with GPL-3.0: most are MIT, Apache-2.0 or both, and the rest are permissive (Zlib, ISC, BSD-2-Clause, BSD-3-Clause, BSL-1.0, Unicode-3.0, Unlicense alternatives) or offer one of those alongside a copyleft choice. The player bundles egui's default fonts (`epaint_default_fonts`): Hack (MIT, with the Bitstream Vera License for the Vera glyphs it builds on), Noto Emoji (OFL-1.1), Ubuntu Light (Ubuntu Font Licence 1.0) and emoji-icon-font (MIT). The update notice's HTTPS request (`crates/melee-player/src/update.rs`) adds `ureq` and `ureq-proto` (MIT OR Apache-2.0), `rustls` (Apache-2.0 OR ISC OR MIT), `rustls-webpki` and `untrusted` (ISC), `ring` (Apache-2.0 AND ISC), `webpki-roots` (Mozilla's root certificates, CDLA-Permissive-2.0), `subtle` (BSD-3-Clause), and `base64`, `getrandom`, `http`, `httparse`, `itoa`, `rustls-pki-types`, `utf8-zero`, `wasi` and `zeroize` (MIT OR Apache-2.0, `wasi` with Apache-2.0 WITH LLVM-exception too). A binary release must ship these crates' license notices beside the GPL text (`cargo about` or `cargo deny` can list and check them).

librashader (above) adds, with the crates already named: `librashader-*` (MPL-2.0 OR GPL-3.0-only), `persy` and `smartstring` (MPL-2.0; no file of theirs is marked incompatible with secondary licenses), `blake3` (CC0-1.0 OR Apache-2.0 OR Apache-2.0 WITH LLVM-exception), `constant_time_eq` (CC0-1.0 OR MIT-0 OR Apache-2.0), `rspirv` (Apache-2.0), `foldhash` (Zlib), `moxcms` and `pxfm` (BSD-3-Clause OR Apache-2.0), `zune-core` and `zune-jpeg` (MIT OR Apache-2.0 OR Zlib), `aho-corasick` and `byteorder-lite` (Unlicense OR MIT), `array-concat`, `bincode`, `bincode_derive`, `data-encoding`, `nom`, `nom_locate`, `platform-dirs`, `redox_users`, `strumbra`, `unsigned-varint`, `vec_extract_if_polyfill`, `virtue` and `zigzag` (MIT), and `arc-swap`, `bit-set`, `bit-vec`, `bytecount`, `chacha20`, `crc`, `crc-catalog`, `dirs-next`, `dirs-sys-next`, `fixedbitset`, `fs2`, `glob`, `glslang`, `glslang-sys`, `halfbrown`, `hashbrown` 0.15, `image`, `linked-hash-map`, `petgraph`, `rand` 0.10, `rand_core` 0.10, `regex`, `regex-automata`, `regex-syntax`, `spirv-cross-sys`, `spirv-cross2`, `spirv-cross2-derive`, `unty`, `winapi` and its two `-gnu` crates (MIT OR Apache-2.0).
