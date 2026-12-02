//! Deterministic negative and fuzz-style tests for `melee-phob`: `Profile::from_text`,
//! `curve_fit::fit_curve`, `stick::params_from`, `Sticks::read`, and `Processor::process`.

use melee_phob::curve_fit::{self, FitError, MAX_ORDER};
use melee_phob::filter::recompute_gains;
use melee_phob::profile::{Profile, StickCal};
use melee_phob::settings::{GAINS, Settings, WhichStick};
use melee_phob::stick::{
    self, CAL_POINTS, NOTCH_ANGLE_DEFAULTS, NOTCHES, StickParams, notch_remap, params_from,
};
use melee_phob::sticks::Sticks;
use melee_phob::{Input, Processor};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn usize(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }

    fn f32(&mut self) -> f32 {
        f32::from_bits(self.next_u64() as u32)
    }

    fn f64(&mut self) -> f64 {
        f64::from_bits(self.next_u64())
    }
}

#[test]
fn fuzz_profile_from_text_and_derived_params() {
    let weird_tokens = [
        "NaN",
        "-NaN",
        "inf",
        "-inf",
        "infinity",
        "-infinity",
        "-0.0",
        "0.0",
        "3.4028235e38",
        "-3.4028235e38",
        "1e39",
        "-1e39",
        "1e-45",
        "1e-38",
        "999999999999999999999999999999999999999",
        "not_a_float",
        "",
    ];

    // Non-finite tokens must always reject calibration, while finite tokens must yield finite
    // derived StickParams that never poison `Sticks::read`.
    for &tok in &weird_tokens {
        let pts32 = std::iter::repeat_n(tok, CAL_POINTS)
            .collect::<Vec<_>>()
            .join(" ");
        let pts16 = std::iter::repeat_n(tok, NOTCHES)
            .collect::<Vec<_>>()
            .join(" ");
        let text = format!(
            "x-snapback = 999999\ny-snapback = -999999\nl-mode = -1\n\
             a-points-x = {pts32}\na-points-y = {pts32}\na-notch-angles = {pts16}\n\
             c-points-x = {pts32}\nc-points-y = {pts32}\nc-notch-angles = {pts16}\n"
        );
        let p = Profile::from_text(&text);
        assert_eq!(p.settings, p.settings.legalized());
        for cal in [p.a, p.c].into_iter().flatten() {
            let (params, _) = cal.params();
            assert!(
                params.fit_coeffs_x.iter().all(|v| v.is_finite()),
                "token {tok}: non-finite fit_coeffs_x: {:?}",
                params.fit_coeffs_x
            );
            assert!(
                params.fit_coeffs_y.iter().all(|v| v.is_finite()),
                "token {tok}: non-finite fit_coeffs_y: {:?}",
                params.fit_coeffs_y
            );
            assert!(
                params.affine_coeffs.iter().flatten().all(|v| v.is_finite()),
                "token {tok}: non-finite affine_coeffs: {:?}",
                params.affine_coeffs
            );
            assert!(
                params.boundary_angles.iter().all(|v| v.is_finite()),
                "token {tok}: non-finite boundary_angles: {:?}",
                params.boundary_angles
            );
        }
        let mut proc = Processor::new(p);
        let _ = proc.process(&Input::default(), 1.0);
        let _ = proc.process(
            &Input {
                buttons: 0xFFFF,
                sticks: [255, 0, 128, 255],
                sliders: [255, 128],
                origin: [128, 128, 128, 128],
            },
            8.0,
        );
    }

    // Wrong counts, malformed sections, duplicate lines, non-ASCII, extreme integers.
    let base_text = Profile {
        a: Some(StickCal::default()),
        c: Some(StickCal::default()),
        ..Profile::default()
    }
    .to_text();
    let mut rng = Rng::new(0x90B0_7E57);
    let pool = [
        "a-points-x",
        "a-points-y",
        "a-notch-angles",
        "c-points-x",
        "c-points-y",
        "c-notch-angles",
        "x-snapback",
        "ax-smoothing",
        "l-mode",
        "unknown-key",
        "🎮",
        "",
    ];
    for _ in 0..500 {
        let mut text = String::new();
        let lines = 1 + rng.usize(12);
        for _ in 0..lines {
            let k = pool[rng.usize(pool.len())];
            let sep = if rng.next_u64() & 3 == 0 { "" } else { " = " };
            let count = rng.usize(36);
            text.push_str(k);
            text.push_str(sep);
            for j in 0..count {
                if j > 0 {
                    text.push(' ');
                }
                let tok = weird_tokens[rng.usize(weird_tokens.len())];
                text.push_str(tok);
            }
            text.push('\n');
        }
        let p = Profile::from_text(&text);
        assert_eq!(p.settings, p.settings.legalized());
        let _ = Processor::new(p).process(&Input::default(), 1.0);
    }

    // Mutate valid profile text directly.
    for _ in 0..300 {
        let mut bytes = base_text.as_bytes().to_vec();
        let flips = 1 + rng.usize(8);
        for _ in 0..flips {
            let idx = rng.usize(bytes.len());
            bytes[idx] = (rng.next_u64() % 95 + 32) as u8;
        }
        let s = String::from_utf8_lossy(&bytes);
        let p = Profile::from_text(&s);
        assert_eq!(p.settings, p.settings.legalized());
    }
}

#[test]
fn fuzz_curve_fit_and_sticks_pipeline() {
    // Boundary errors and overflow safety in `fit_curve`.
    let mut coeffs = [0.0f64; 4];
    assert_eq!(
        curve_fit::fit_curve(usize::MAX, &[0.0, 1.0], &[0.0, 1.0], 0, &mut coeffs),
        Err(FitError::OrderAndNCoeffsDoNotMatch)
    );
    assert_eq!(
        curve_fit::fit_curve(3, &[0.0, 1.0, 2.0, 3.0], &[0.0, 1.0, 2.0, 3.0], 4, &mut []),
        Err(FitError::OrderAndNCoeffsDoNotMatch)
    );
    assert_eq!(
        curve_fit::fit_curve(0, &[0.0], &[0.0], 1, &mut coeffs),
        Err(FitError::OrderIncorrect)
    );
    let mut big = [0.0f64; MAX_ORDER + 1];
    assert_eq!(
        curve_fit::fit_curve(MAX_ORDER, &[0.0], &[0.0], MAX_ORDER + 1, &mut big),
        Err(FitError::OrderIncorrect)
    );
    assert_eq!(
        curve_fit::fit_curve(1, &[], &[], 2, &mut coeffs),
        Err(FitError::NPointsIncorrect)
    );
    assert_eq!(
        curve_fit::fit_curve(1, &[0.0, 1.0], &[], 2, &mut coeffs),
        Err(FitError::NPointsIncorrect)
    );

    // Degenerate / singular / non-finite / extreme `fit_curve` inputs must never panic or yield NaN on Ok.
    let mut rng = Rng::new(0xC087_EF17);
    let specials = [
        0.0f64,
        -0.0,
        1.0,
        -1.0,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::MAX,
        f64::MIN,
        1e150,
        1e-150,
    ];
    for _ in 0..800 {
        let order = 1 + rng.usize(5);
        let n_coeffs = order + 1;
        let n_pts = 1 + rng.usize(8);
        let mut px = Vec::with_capacity(n_pts);
        let mut py = Vec::with_capacity(n_pts);
        for _ in 0..n_pts {
            let x = if rng.next_u64() & 1 == 0 {
                specials[rng.usize(specials.len())]
            } else {
                rng.f64()
            };
            let y = if rng.next_u64() & 1 == 0 {
                specials[rng.usize(specials.len())]
            } else {
                rng.f64()
            };
            px.push(x);
            py.push(y);
        }
        let mut out = [42.0f64; MAX_ORDER];
        let res = curve_fit::fit_curve(order, &px, &py, n_coeffs, &mut out[..n_coeffs]);
        match res {
            Ok(()) => assert!(out[..n_coeffs].iter().all(|v| v.is_finite())),
            Err(_) => assert!(
                out[..n_coeffs].iter().all(|&v| v == 42.0),
                "coeffs mutated on Err: {:?}",
                &out[..n_coeffs]
            ),
        }
    }

    // Degenerate and extreme calibration inputs through `params_from`, `notch_remap`, `Sticks::read`.
    let settings = Settings::default();
    let mut base_gains = GAINS;
    let gains = recompute_gains(&settings, &mut base_gains, 1.0);
    let mut sticks = Sticks::default();
    let special_f32 = [
        0.0f32,
        -0.0,
        0.5,
        1.0,
        -1.0,
        f32::MAX,
        f32::MIN,
        1e38,
        -1e38,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
    ];

    for case in 0..200 {
        let mut px = [0.0f32; CAL_POINTS];
        let mut py = [0.0f32; CAL_POINTS];
        let mut angles = NOTCH_ANGLE_DEFAULTS;
        for i in 0..CAL_POINTS {
            px[i] = if case < 50 {
                special_f32[rng.usize(special_f32.len())]
            } else {
                rng.f32()
            };
            py[i] = if case < 50 {
                special_f32[rng.usize(special_f32.len())]
            } else {
                rng.f32()
            };
        }
        if case % 3 == 0 {
            for a in &mut angles {
                *a = special_f32[rng.usize(special_f32.len())];
            }
        }
        let mut p = StickParams::default();
        let _ = params_from(&px, &py, &angles, &mut p);
        assert!(p.fit_coeffs_x.iter().all(|v| v.is_finite()));
        assert!(p.fit_coeffs_y.iter().all(|v| v.is_finite()));
        assert!(p.affine_coeffs.iter().flatten().all(|v| v.is_finite()));
        assert!(p.boundary_angles.iter().all(|v| v.is_finite()));

        for &x in &special_f32[..6] {
            let _ = notch_remap(x, -x, &p, -1, &settings, WhichStick::A);
        }
        let raw = [
            special_f32[rng.usize(special_f32.len())],
            special_f32[rng.usize(special_f32.len())],
            special_f32[rng.usize(special_f32.len())],
            special_f32[rng.usize(special_f32.len())],
        ];
        let _ = sticks.read(raw, true, true, &settings, &gains, &p, &p, -1, false);
        let _ = sticks.read(raw, true, true, &settings, &gains, &p, &p, -1, true);
        stick::legalize_notch(rng.usize(NOTCHES), &angles, &mut angles.clone());
    }
}
