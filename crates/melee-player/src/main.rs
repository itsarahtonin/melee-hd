//! `melee-hd` executable wrapper over the `melee-player` library.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::process::ExitCode;

/// Read by NVIDIA's Optimus driver from the executable's exports: 1 puts the program on the
/// discrete GPU of a laptop with two. A binary exports nothing by default, so build.rs has the
/// linker export it (`/EXPORT:NvOptimusEnablement,DATA`).
#[cfg(windows)]
#[used]
#[unsafe(no_mangle)]
#[allow(non_upper_case_globals)]
pub static NvOptimusEnablement: u32 = 1;

/// AMD's PowerXpress (switchable graphics) counterpart of [`NvOptimusEnablement`], exported
/// the same way.
#[cfg(windows)]
#[used]
#[unsafe(no_mangle)]
#[allow(non_upper_case_globals)]
pub static AmdPowerXpressRequestHighPerformance: u32 = 1;

fn main() -> ExitCode {
    melee_player::run(
        melee_player::Brand::melee_hd(),
        Box::new(melee_player::NoopExtension),
    )
}
