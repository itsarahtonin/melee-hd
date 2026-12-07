//! The display settings, applied as they change (Sarah, 2026-11-28: "display settings should try
//! to update live, the user should be able to see the change happen right as they toggle
//! settings"). While the settings panel shows, the game paused behind it, each change to a
//! display setting reaches the picture at once: the present's own (Sharpening and its strength,
//! the Screen filter, Present, Fullscreen) at the panel's next frame, which presents the paused
//! frame through them; the rest (Resolution, Antialiasing, Texture filtering, Supersampling, the
//! renderer, the aspect ratio, Slippi's cosmetic codes) by drawing the paused frame again with
//! them, the latest tick's draws on the state it left (`App::draw_still`). A change of
//! Antialiasing or the renderer makes a renderer anew, on a thread of its own ([`Rebuild`]) while
//! the panel goes on drawing, with a meter once that's slow ([`crate::progress`]); a change made
//! meanwhile waits for it. Low-spec mode's switch is the settings it changes, all at once.
//!
//! Nothing here reaches the simulation but the aspect's one cosmetic toggle, which the panel's
//! closing set before (`Session::set_aspect`, `cosmetic_tests`); drawing the paused frame again
//! reads the state and writes the frame builder's and renderer's own, as a paced frame does
//! (`display_tests`). High refresh and the latency settings change nothing a paused picture
//! shows: they take effect as the panel closes, as do the audio and the recording; the ruleset
//! and the debug level at Melee's next start (their help lines say so).

use std::time::Instant;

use crate::front::Settings;
use crate::present::{Aspect, Present};
use crate::progress::{self, View};

/// What of the settings the picture shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Display {
    /// The internal resolution's scale asked for (0: the window's).
    pub scale: u32,
    /// The renderer's kind: its samples a pixel and whether it's the fast one.
    pub kind: Kind,
    pub anisotropy: melee_gpu::Anisotropy,
    /// The present's filters: Supersampling's factor (which the internal scale multiplies),
    /// Sharpening and the Screen filter.
    pub filters: melee_gpu::post::Filters,
    pub aspect: Aspect,
    pub no_screen_shake: bool,
    pub pal_stock_icons: bool,
    pub fod_reflection_ratio: Option<f32>,
    pub stadium_screen_ratio: Option<f32>,
    pub present: Present,
    pub fullscreen: bool,
}

impl Display {
    /// What `s` asks the picture for, drawn with OpenGL when `opengl` ([`Kind::on`]).
    pub fn of(s: &Settings, opengl: bool) -> Display {
        Display {
            scale: s.scale,
            kind: Kind::on(if s.msaa { 4 } else { 1 }, s.fast_renderer, opengl),
            anisotropy: s.anisotropy,
            filters: s.filters(),
            aspect: s.aspect,
            no_screen_shake: s.no_screen_shake,
            pal_stock_icons: s.pal_stock_icons,
            fod_reflection_ratio: s.fod_reflection_ratio(),
            stadium_screen_ratio: s.stadium_screen_ratio(),
            present: s.present,
            fullscreen: s.fullscreen,
        }
    }
}

/// What a renderer is made as: its samples a pixel (1, or 4 for MSAA) and whether it's the fast
/// renderer. Either changed, a renderer is made anew: its pipelines take the sample count, and
/// the fast renderer is one of its own (`melee_render::gpu::Gpu::fast`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kind {
    pub msaa: u32,
    pub fast: bool,
}

impl Kind {
    /// The renderer drawn with `msaa` samples and the fast renderer when `fast`, as it is with
    /// OpenGL when `opengl`: one sample a pixel (`melee_gpu::Renderer::with_device_efb`), so an
    /// Antialiasing change there makes no renderer anew.
    pub fn on(msaa: u32, fast: bool, opengl: bool) -> Kind {
        Kind {
            msaa: if !opengl && msaa >= 4 { 4 } else { 1 },
            fast,
        }
    }
}

/// What a change of the display settings does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Change {
    /// Texture filtering, for every renderer from its next draw.
    pub texture_filtering: bool,
    /// The present's filters: Supersampling's factor, Sharpening and its strength, the Screen
    /// filter and its preset.
    pub filters: bool,
    /// The aspect ratio: the frames' widening, the session's fighters drawn in the added
    /// sides, the present's ratio.
    pub aspect: bool,
    /// Presentation frame settings (`cosmetic_frames`: Slippi's cosmetic codes and corner-copy
    /// resolution ratios), which the frames do.
    pub cosmetic: bool,
    /// The internal resolution: the scale asked for, Supersampling's factor or the aspect,
    /// which the EFB's size follows.
    pub efb: bool,
    /// Antialiasing or the renderer: a renderer made anew.
    pub kind: bool,
    pub present: bool,
    pub fullscreen: bool,
}

impl Change {
    /// What changes from `old` (none: nothing applied yet, so everything) to `new`.
    pub fn between(old: Option<&Display>, new: &Display) -> Change {
        let Some(old) = old else {
            return Change {
                texture_filtering: true,
                filters: true,
                aspect: true,
                cosmetic: true,
                efb: true,
                kind: true,
                present: true,
                fullscreen: true,
            };
        };
        let filters = old.filters != new.filters;
        let aspect = old.aspect != new.aspect;
        Change {
            texture_filtering: old.anisotropy != new.anisotropy,
            filters,
            aspect,
            cosmetic: (
                old.no_screen_shake,
                old.pal_stock_icons,
                old.fod_reflection_ratio,
                old.stadium_screen_ratio,
            ) != (
                new.no_screen_shake,
                new.pal_stock_icons,
                new.fod_reflection_ratio,
                new.stadium_screen_ratio,
            ),
            efb: old.scale != new.scale
                || old.filters.supersampling != new.filters.supersampling
                || aspect,
            kind: old.kind != new.kind,
            present: old.present != new.present,
            fullscreen: old.fullscreen != new.fullscreen,
        }
    }

    /// Whether anything changed.
    #[cfg(test)]
    pub fn any(self) -> bool {
        self != Change::default()
    }

    /// Whether the paused frame is drawn again to show it: everything but what the present
    /// does over the frame drawn (its filters, but Supersampling's larger EFB) and the window's
    /// own (Present, Fullscreen).
    pub fn redraws(self) -> bool {
        self.texture_filtering || self.aspect || self.cosmetic || self.efb || self.kind
    }
}

/// A renderer being made anew on a thread of its own while the panel goes on drawing, for a
/// change of [`Kind`]: one at a time, a change made meanwhile waiting for it, so each change
/// makes one renderer at most, and none when it's undone before its turn.
pub struct Rebuild<T> {
    making: Option<(Kind, progress::Wait<T>)>,
}

impl<T> Default for Rebuild<T> {
    fn default() -> Self {
        Rebuild { making: None }
    }
}

/// The meter's words while a renderer is made anew (proposed 2026-11-28, awaiting Sarah's word).
pub const REBUILDING: crate::text::Text = crate::text::Text::ChangingRenderer;

/// The meter while the Screen filter's preset loads, `since` when the present found it loading,
/// once that's slow (CRT (royale) compiles its 12 passes): the renderer's, as the picture is
/// being made anew.
pub fn preset_meter(since: Option<Instant>, now: Instant) -> Option<View> {
    since.filter(|&s| progress::shown(s, now)).map(|_| View {
        what: REBUILDING.get().to_owned(),
        fraction: None,
        cancelable: false,
    })
}

impl<T: Send + 'static> Rebuild<T> {
    /// The renderer is `have` and the settings want `want`: starts making one of kind `want`
    /// with `make` on a thread of its own, unless `have` is wanted or one is being made already
    /// (its end then starts the next, as the caller asks again). Whether it started.
    pub fn want(
        &mut self,
        have: Kind,
        want: Kind,
        make: impl FnOnce(Kind) -> T + Send + 'static,
    ) -> bool {
        if self.making.is_some() || have == want {
            return false;
        }
        let wait = progress::Wait::start(REBUILDING.get(), false, move |_| make(want));
        self.making = Some((want, wait));
        true
    }

    /// The renderer made, with its kind, once it's done.
    pub fn take_done(&mut self) -> Option<(Kind, T)> {
        if !self.making.as_ref()?.1.done() {
            return None;
        }
        self.finish()
    }

    /// The renderer being made, waited for (the panel closing), with its kind.
    pub fn finish(&mut self) -> Option<(Kind, T)> {
        let (kind, wait) = self.making.take()?;
        Some((kind, wait.join()))
    }

    /// Whether one is being made.
    pub fn busy(&self) -> bool {
        self.making.is_some()
    }

    /// The meter at `now`, once the making has lasted long enough to show one.
    pub fn view(&self, now: Instant) -> Option<View> {
        self.making.as_ref().and_then(|(_, w)| w.view(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, mpsc};

    fn base() -> Settings {
        Settings::default()
    }

    fn change(edit: impl FnOnce(&mut Settings)) -> Change {
        let old = base();
        let mut new = old.clone();
        edit(&mut new);
        Change::between(Some(&Display::of(&old, false)), &Display::of(&new, false))
    }

    /// Each display setting changed alone applies: exactly what it changes, and the paused frame
    /// is drawn again unless the present alone shows it.
    #[test]
    fn each_display_setting_applies_on_change() {
        let none = Change::default();
        let cases: Vec<(&str, Change, Change)> = vec![
            (
                "resolution",
                change(|s| s.scale = 3),
                Change { efb: true, ..none },
            ),
            (
                "antialiasing",
                change(|s| s.msaa = !s.msaa),
                Change { kind: true, ..none },
            ),
            (
                "renderer",
                change(|s| s.fast_renderer = !s.fast_renderer),
                Change { kind: true, ..none },
            ),
            (
                "texture filtering",
                change(|s| s.anisotropy = melee_gpu::Anisotropy::new(8)),
                Change {
                    texture_filtering: true,
                    ..none
                },
            ),
            (
                "supersampling",
                change(|s| s.supersampling = 2),
                Change {
                    filters: true,
                    efb: true,
                    ..none
                },
            ),
            (
                "sharpening",
                change(|s| s.sharpening = !s.sharpening),
                Change {
                    filters: true,
                    ..none
                },
            ),
            (
                "screen filter",
                change(|s| s.screen_filter = crate::front::ScreenFilter::Crt),
                Change {
                    filters: true,
                    ..none
                },
            ),
            (
                "screen filter: crt-royale",
                change(|s| s.screen_filter = crate::front::ScreenFilter::Royale),
                Change {
                    filters: true,
                    ..none
                },
            ),
            (
                "aspect ratio",
                change(|s| s.aspect = Aspect::wide(16.0 / 9.0)),
                Change {
                    aspect: true,
                    efb: true,
                    ..none
                },
            ),
            (
                "no screen shake",
                change(|s| s.no_screen_shake = !s.no_screen_shake),
                Change {
                    cosmetic: true,
                    ..none
                },
            ),
            (
                "PAL stock icons",
                change(|s| s.pal_stock_icons = !s.pal_stock_icons),
                Change {
                    cosmetic: true,
                    ..none
                },
            ),
            (
                "Fountain of Dreams reflection",
                change(|s| s.fod_reflection = !s.fod_reflection),
                Change {
                    cosmetic: true,
                    ..none
                },
            ),
            (
                "Fountain of Dreams reflection resolution",
                change(|s| s.fod_reflection_res = 75.0),
                Change {
                    cosmetic: true,
                    ..none
                },
            ),
            (
                "Pokémon Stadium screen",
                change(|s| s.stadium_screen = !s.stadium_screen),
                Change {
                    cosmetic: true,
                    ..none
                },
            ),
            (
                "Pokémon Stadium screen resolution",
                change(|s| s.stadium_screen_res = 80),
                Change {
                    cosmetic: true,
                    ..none
                },
            ),
            (
                "present",
                change(|s| s.present = Present::Immediate),
                Change {
                    present: true,
                    ..none
                },
            ),
            (
                "fullscreen",
                change(|s| s.fullscreen = !s.fullscreen),
                Change {
                    fullscreen: true,
                    ..none
                },
            ),
        ];
        for (what, got, want) in cases {
            assert_eq!(got, want, "{what}");
            assert!(got.any(), "{what} changed nothing");
            let present_only =
                !(want.texture_filtering || want.aspect || want.cosmetic || want.efb || want.kind);
            assert_eq!(got.redraws(), !present_only, "{what}'s redraw");
        }
        // Sharpening's strength applies as its slider moves, while Sharpening is on.
        let old = Settings {
            sharpening: true,
            ..base()
        };
        let mut new = old.clone();
        new.sharpness += 1;
        let c = Change::between(Some(&Display::of(&old, false)), &Display::of(&new, false));
        assert_eq!(
            c,
            Change {
                filters: true,
                ..none
            }
        );
        // The preset picked, under the Screen filter's Preset.
        let old = Settings {
            screen_filter: crate::front::ScreenFilter::Preset,
            preset_folder: "presets".into(),
            preset: "a.slangp".into(),
            ..base()
        };
        let mut new = old.clone();
        new.preset = "b.slangp".into();
        let c = Change::between(Some(&Display::of(&old, false)), &Display::of(&new, false));
        assert!(c.filters && !c.redraws(), "{c:?}");
    }

    /// A preset loading shows the renderer's meter once it's been loading 0.4 s, and none
    /// before or with none loading.
    #[test]
    fn a_slow_preset_load_shows_the_meter() {
        let t = Instant::now();
        let at = |ms| t + std::time::Duration::from_millis(ms);
        assert_eq!(preset_meter(None, at(5000)), None);
        assert_eq!(preset_meter(Some(t), at(399)), None);
        let view = preset_meter(Some(t), at(400)).expect("the meter");
        assert_eq!(view.what, REBUILDING.get());
        assert!(view.fraction.is_none() && !view.cancelable);
    }

    /// What the picture doesn't show changes nothing here: the latency, the audio, the game's
    /// next start and the recording take effect as before.
    #[test]
    fn other_settings_change_no_display() {
        type Edit = (&'static str, fn(&mut Settings));
        let edits: [Edit; 12] = [
            ("high refresh", |s| {
                s.high_refresh = crate::pacing::Mode::Off
            }),
            ("added delay", |s| s.added_delay = 3),
            ("simulation delay", |s| s.sim_delay = 0.35),
            ("panel lag", |s| s.panel_lag_ms = Some(6.0)),
            ("pause on settings", |s| {
                s.pause_on_settings = !s.pause_on_settings
            }),
            ("timing margin", |s| s.jit_margin = 1.5),
            ("volume", |s| s.volume = 10),
            ("ruleset", |s| {
                s.ruleset = melee_sim::game::state::Ruleset::Vanilla;
            }),
            ("disc speed", |s| {
                s.disc_speed = melee_sim::audio::clock::DiscSpeed::Drive;
            }),
            ("debug level", |s| s.debug_level = 3),
            ("save replays", |s| s.record = !s.record),
            ("sharpening's strength while off", |s| s.sharpness = 7),
        ];
        for (what, edit) in edits {
            assert!(!change(edit).any(), "{what}");
        }
        // Corner-copy resolution sliders change nothing while their checkboxes are off.
        let off = Settings {
            fod_reflection: false,
            stadium_screen: false,
            ..base()
        };
        let mut off_moved = off.clone();
        off_moved.fod_reflection_res = 100.0;
        off_moved.stadium_screen_res = 94;
        assert!(
            !Change::between(
                Some(&Display::of(&off, false)),
                &Display::of(&off_moved, false)
            )
            .any(),
            "corner-copy sliders while off"
        );
    }

    /// Low-spec mode's switch applies everything it turns off at once, and turned off again,
    /// everything back.
    #[test]
    fn low_spec_applies_and_comes_back() {
        let old = Settings {
            scale: 3,
            msaa: true,
            fast_renderer: false,
            anisotropy: melee_gpu::Anisotropy::new(4),
            supersampling: 2,
            sharpening: true,
            screen_filter: crate::front::ScreenFilter::Crt,
            ..base()
        };
        let mut low = old.clone();
        low.low_spec_on();
        let on = Change::between(Some(&Display::of(&old, false)), &Display::of(&low, false));
        assert!(
            on.efb && on.kind && on.texture_filtering && on.filters && on.cosmetic && on.redraws(),
            "{on:?}"
        );
        let mut back = low.clone();
        back.low_spec_off();
        assert_eq!(Display::of(&back, false), Display::of(&old, false));
    }

    /// Nothing applied yet: everything is.
    #[test]
    fn the_first_apply_applies_everything() {
        let c = Change::between(None, &Display::of(&base(), false));
        assert!(c.any() && c.redraws() && c.kind && c.present && c.fullscreen);
    }

    /// With OpenGL, Antialiasing makes no renderer anew (it draws one sample a pixel whatever
    /// Antialiasing says), while switching between the fast and exact renderers still does.
    #[test]
    fn opengl_makes_no_renderer_anew() {
        let old = base();
        let mut msaa_only = old.clone();
        msaa_only.msaa = !msaa_only.msaa;
        let c = Change::between(
            Some(&Display::of(&old, true)),
            &Display::of(&msaa_only, true),
        );
        assert!(!c.kind && !c.any(), "{c:?}");
        let mut renderer_changed = old.clone();
        renderer_changed.fast_renderer = !renderer_changed.fast_renderer;
        let c = Change::between(
            Some(&Display::of(&old, true)),
            &Display::of(&renderer_changed, true),
        );
        assert!(c.kind && c.any(), "{c:?}");
        assert_eq!(
            Kind::on(4, true, true),
            Kind {
                msaa: 1,
                fast: true
            }
        );
    }

    /// Makes a renderer that's done only when the test says, counting those made.
    struct Maker {
        made: Arc<AtomicU32>,
        go: Vec<mpsc::Sender<()>>,
    }

    impl Maker {
        fn new() -> Maker {
            Maker {
                made: Arc::default(),
                go: Vec::new(),
            }
        }

        fn make(&mut self) -> impl FnOnce(Kind) -> Kind + Send + 'static {
            let (tx, rx) = mpsc::channel();
            self.go.push(tx);
            let made = self.made.clone();
            move |k| {
                // Never waits forever: a renderer dropped while made is waited for.
                let _ = rx.recv_timeout(std::time::Duration::from_secs(10));
                made.fetch_add(1, Ordering::Relaxed);
                k
            }
        }

        fn release(&mut self) {
            for tx in self.go.drain(..) {
                let _ = tx.send(());
            }
        }
    }

    const PLAIN: Kind = Kind {
        msaa: 1,
        fast: true,
    };
    const MSAA: Kind = Kind {
        msaa: 4,
        fast: true,
    };
    const EXACT: Kind = Kind {
        msaa: 1,
        fast: false,
    };

    /// Each change of Antialiasing or the renderer makes one renderer, on its own thread; changes
    /// while one is made wait for it, the next made once it's done, and a change undone before
    /// its turn makes none.
    #[test]
    fn a_renderer_is_made_once_per_change() {
        let mut m = Maker::new();
        let mut r: Rebuild<Kind> = Rebuild::default();
        // Nothing to make while the renderer is what's wanted.
        assert!(!r.want(PLAIN, PLAIN, m.make()));
        assert!(!r.busy());
        // MSAA on: one starts.
        assert!(r.want(PLAIN, MSAA, m.make()));
        assert!(r.busy());
        // More changes while it's made start nothing.
        assert!(!r.want(PLAIN, EXACT, m.make()));
        assert!(!r.want(PLAIN, MSAA, m.make()));
        assert!(r.take_done().is_none(), "taken before it's made");
        m.release();
        let (kind, made) = r.finish().expect("made");
        assert_eq!((kind, made), (MSAA, MSAA));
        assert_eq!(m.made.load(Ordering::Relaxed), 1);
        // The settings moved on meanwhile (the exact renderer): one more, from the new renderer.
        assert!(r.want(MSAA, EXACT, m.make()));
        m.release();
        assert_eq!(r.finish().map(|(k, _)| k), Some(EXACT));
        assert_eq!(m.made.load(Ordering::Relaxed), 2);
        // Undone before its turn (MSAA on and off while one was made): nothing more to make.
        assert!(r.want(EXACT, MSAA, m.make()));
        m.release();
        let (kind, _) = r.finish().expect("made");
        assert_eq!(kind, MSAA);
        assert!(!r.want(MSAA, MSAA, m.make()));
        assert_eq!(m.made.load(Ordering::Relaxed), 3);
        assert!(r.finish().is_none());
    }

    /// Polled, the renderer comes once it's done, and only once.
    #[test]
    fn a_renderer_made_is_taken_once() {
        let mut m = Maker::new();
        let mut r: Rebuild<Kind> = Rebuild::default();
        // Read before the making starts, so no stall of this thread makes it look later.
        let before = Instant::now();
        assert!(r.want(PLAIN, EXACT, m.make()));
        assert!(r.take_done().is_none(), "taken before it's made");
        assert!(r.view(before).is_none(), "a meter at once");
        let soon = before + crate::progress::SHOW_AFTER - std::time::Duration::from_millis(1);
        assert!(r.view(soon).is_none(), "a meter before the wait shows one");
        assert!(
            r.view(Instant::now() + crate::progress::SHOW_AFTER)
                .is_some(),
            "no meter once the wait has lasted"
        );
        m.release();
        let start = Instant::now();
        let got = loop {
            if let Some(d) = r.take_done() {
                break d;
            }
            assert!(start.elapsed().as_secs() < 10, "never done");
            std::thread::yield_now();
        };
        assert_eq!(got, (EXACT, EXACT));
        assert!(r.take_done().is_none() && !r.busy());
    }
}
