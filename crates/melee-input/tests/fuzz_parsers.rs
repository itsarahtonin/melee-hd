//! Deterministic negative and fuzz-style tests for `melee-input`: `Config::restore_line`,
//! `DeviceId::parse`, `Source::parse`, `Bindings::restore`, `BoxKeys::restore`,
//! `BoxOptions::restore`, and numeric conversion helpers.

use melee_input::bindings::{self, Bindings, Source};
use melee_input::boxes::{self, BoxKeys, BoxOptions, Platform, Raw, XInput};
use melee_input::ports::{Config, DeviceId};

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

    fn utf8_string(&mut self, max_chars: usize) -> String {
        const POOL: &[char] = &[
            'a', 'z', '0', '9', ':', '=', ' ', '\t', '\n', '\r', '-', '+', ',', '_', '/', '\\',
            '\0', 'é', 'ü', '日', '本', '🎮', '🦀', '\u{200D}', '\u{FFFD}', 'A', 'f', 'F',
        ];
        let len = self.usize(max_chars + 1);
        let mut s = String::with_capacity(len * 2);
        for _ in 0..len {
            s.push(POOL[self.usize(POOL.len())]);
        }
        s
    }
}

#[test]
fn fuzz_config_source_and_bindings_parsing() {
    let keys = [
        "port",
        "bindings",
        "exact",
        "box-layout",
        "box-reading",
        "box-options",
        "",
        "unknown",
        "port=extra",
        "🎮",
    ];

    let tricky_values = [
        "",
        "   ",
        "adapter:0 1 name",
        "adapter:1 0 name",
        "adapter:1 5 name",
        "adapter:256 1 name",
        "adapter:999999999999999999999999 1",
        "adapter:-1 1",
        "adapter:1 none 🎮日本語\0\r\n",
        "gamepad:00112233445566778899aabbccddeeff:0 1 pad",
        "gamepad:🎮🎮🎮🎮🎮🎮🎮🎮:0 1", // 32 UTF-8 bytes, non-ASCII!
        "gamepad:éééééééééééééééé:0",   // 32 UTF-8 bytes, 2-byte chars!
        "gamepad:zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz:0",
        "gamepad:00112233445566778899aabbccddeeff:999",
        "box:éé:000a:0", // 4 UTF-8 bytes, non-ASCII!
        "box:2e8a:éé:0",
        "box:ffff:ffff:255 off",
        "box:2e8a:000a:0 on extra",
        "keyboard a=key:KeyX b=none c=bad",
        "keyboard a=key: b=key:Key🎮 up=axis:LeftStickX+ down=axis:LeftStickX-",
        "keyboard up=axis:+ down=axis:- left=axis:🎮+",
        "keyboard a=gc:modifier b=gc:a z=button:South",
        "keyboard lf1=key:KeyA lf2=none lf3=key: lf4=bad",
        "keyboard crouch-walk-os=on ledgedash-override=off airdodge=80,80 socd=2ip",
        "keyboard airdodge=81,0 airdodge=255,255 airdodge=-1,0 airdodge=1,2,3",
        "keyboard socd=unknown crouch-walk-os=maybe",
    ];

    let mut cfg = Config::default();
    for &k in &keys {
        for &v in &tricky_values {
            let _ = cfg.restore_line(k, v);
        }
    }
    for &v in &tricky_values {
        let _ = DeviceId::parse(v);
        let _ = Source::parse(v);
        let _ = Bindings::keyboard().restore(v);
        let _ = Bindings::gamepad().restore(v);
        let _ = Bindings::gamecube().restore(v);
        let _ = BoxKeys::restore(v);
        let _ = BoxOptions::restore(v);
        let _ = bindings::key_name(v);
    }

    // Huge strings (64 KiB) with and without delimiters.
    let huge_spaces = "a=key:KeyX ".repeat(6000);
    assert!(Bindings::keyboard().restore(&huge_spaces).is_some());
    let huge_token = "x".repeat(65_536);
    assert!(DeviceId::parse(&huge_token).is_none());
    assert!(Source::parse(&huge_token).is_none());
    let _ = cfg.restore_line("port", &huge_token);
    let _ = cfg.restore_line("bindings", &huge_token);
    let _ = cfg.restore_line("box-layout", &huge_token);
    let _ = cfg.restore_line("box-options", &huge_token);

    // Random UTF-8 fuzzing across all parsers.
    let mut rng = Rng::new(0x1490_7F02);
    for _ in 0..1500 {
        let s = rng.utf8_string(64);
        let k = keys[rng.usize(keys.len())];
        let _ = cfg.restore_line(k, &s);
        let _ = DeviceId::parse(&s);
        let _ = Source::parse(&s);
        let _ = Bindings::keyboard().restore(&s);
        let _ = BoxKeys::restore(&s);
        let _ = BoxOptions::restore(&s);
        let _ = bindings::key_name(&s);
    }
}

#[test]
fn fuzz_box_numeric_conversions_handle_non_finite_floats() {
    let weird = [
        0.0f32,
        -0.0,
        1.0,
        -1.0,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::MAX,
        f32::MIN,
        f32::MIN_POSITIVE,
        1e30,
        -1e30,
    ];
    for &v in &weird {
        let _ = boxes::byte_of_fraction(f64::from(v));
        let _ = boxes::stick_of_xinput(v);
        let _ = boxes::exact_stick(v);
        let x = XInput {
            left: (v, -v),
            right: (v, v),
            triggers: (v, v),
            ..Default::default()
        };
        let _ = x.haybox_status();
        for plat in [Platform::Wgi, Platform::Evdev, Platform::Other] {
            let h = boxes::hid(
                plat,
                [
                    (
                        0x0001_0000,
                        Raw::Axis {
                            value: v,
                            turned: true,
                        },
                    ),
                    (0x0003_0001, Raw::Travel(v)),
                    (
                        0x0002_0000,
                        Raw::Axis {
                            value: v,
                            turned: false,
                        },
                    ),
                    (0x0000_0020, Raw::Pressed(true)),
                    (u32::MAX, Raw::Pressed(true)),
                ],
            );
            let _ = h.haybox_status();
        }
    }
}
