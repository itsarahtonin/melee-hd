// SPDX-License-Identifier: GPL-3.0-or-later

//! The float mode and the fused multiply-add path are per thread, though they're read without
//! a thread-local while no thread has changed them. Alone in its own process, so no other
//! test's threads are counted.

use gekko_fp::{FpMode, hw_fma_fast, set_fp_mode, set_portable_fma, set_wide_lanes, wide_lanes};

/// One thread's mode and fused multiply-add path don't reach another's: while a thread is in
/// Slippi's mode on the portable path, a new thread computes as the hardware does, on the
/// hardware path, and the first keeps its own until it sets them back.
#[test]
fn modes_are_per_thread() {
    // When invoked as a child probe by `hw_fma_fast_honors_env_overrides`, verify env vars directly
    // and return immediately so `modes_are_per_thread` doesn't collide with overridden env state.
    if let Some(kind) = std::env::var_os("GEKKO_TEST_ENV_PROBE") {
        let kind = kind.to_string_lossy();
        match kind.as_ref() {
            "scalar" => {
                assert!(!wide_lanes(), "GEKKO_SCALAR_LANES must disable wide_lanes");
                assert!(
                    !hw_fma_fast(),
                    "GEKKO_SCALAR_LANES must disable hw_fma_fast"
                );
            }
            "portable" => {
                assert!(
                    gekko_fp::portable_fma(),
                    "GEKKO_PORTABLE_FMA must enable portable_fma"
                );
                assert!(!wide_lanes(), "GEKKO_PORTABLE_FMA must disable wide_lanes");
                assert!(
                    !hw_fma_fast(),
                    "GEKKO_PORTABLE_FMA must disable hw_fma_fast"
                );
            }
            other => panic!("unexpected probe kind: {other}"),
        }
        return;
    }

    // A sum whose sign of zero differs between the modes: -(1 * 1 - 1).
    let ours = || gekko_fp::fnmsubs(1.0, 1.0, 1.0).to_bits();
    set_fp_mode(FpMode::Slippi);
    set_portable_fma(true);
    assert!(gekko_fp::portable_fma());
    assert!(!hw_fma_fast());
    let slippi = ours();
    std::thread::spawn(move || {
        assert_eq!(gekko_fp::fp_mode(), FpMode::Hardware);
        #[cfg(target_arch = "x86_64")]
        assert_eq!(
            gekko_fp::portable_fma(),
            !std::arch::is_x86_feature_detected!("fma")
        );
        #[cfg(target_arch = "x86_64")]
        assert_eq!(
            hw_fma_fast(),
            std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma")
        );
        assert_ne!(ours(), slippi);
        set_fp_mode(FpMode::Slippi);
        assert!(!hw_fma_fast());
        assert_eq!(ours(), slippi);
        set_fp_mode(FpMode::Hardware);
    })
    .join()
    .unwrap();
    assert_eq!(gekko_fp::fp_mode(), FpMode::Slippi);
    assert!(gekko_fp::portable_fma());
    assert_eq!(ours(), slippi);
    set_portable_fma(false);
    set_fp_mode(FpMode::Hardware);
    assert_ne!(ours(), slippi);

    // `set_wide_lanes(false)` disables `hw_fma_fast()` as well as `wide_lanes()`, and
    // `set_wide_lanes(true)` re-enables both where AVX2+FMA3 exist.
    set_wide_lanes(false);
    assert!(!wide_lanes());
    assert!(!hw_fma_fast());
    set_wide_lanes(true);
    #[cfg(target_arch = "x86_64")]
    {
        let has_isa = std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma");
        assert_eq!(wide_lanes(), has_isa);
        assert_eq!(hw_fma_fast(), has_isa);
    }

    // Verify fresh-process `GEKKO_SCALAR_LANES=1` and `GEKKO_PORTABLE_FMA=1` env overrides.
    let exe = std::env::current_exe().expect("current test executable");
    for (probe, var) in [
        ("scalar", "GEKKO_SCALAR_LANES"),
        ("portable", "GEKKO_PORTABLE_FMA"),
    ] {
        let status = std::process::Command::new(&exe)
            .arg("--exact")
            .arg("modes_are_per_thread")
            .env_remove("GEKKO_SCALAR_LANES")
            .env_remove("GEKKO_PORTABLE_FMA")
            .env(var, "1")
            .env("GEKKO_TEST_ENV_PROBE", probe)
            .status()
            .expect("spawn child probe");
        assert!(status.success(), "env probe {probe} ({var}=1) failed");
    }
}
