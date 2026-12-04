//! The system's own fonts for what egui's default fonts can't draw: Japanese, Korean and
//! Chinese (milestone 7's task 25; Sarah, 2026-11-29: "system font sounds good to me"). Nothing
//! is shipped: each script's font is the first of its candidates the system has (Windows' Yu
//! Gothic, Malgun Gothic and Microsoft YaHei, macOS's Hiragino, Apple SD Gothic Neo and
//! PingFang, Linux's Noto Sans CJK or whatever fontconfig has for the language), read once when
//! first wanted and added to every egui context after egui's own fonts, so Latin text draws as
//! before. Japanese is wanted as each [`crate::ui::Painter`] starts, for the player names and
//! folders a Japanese player's replays have; the language shown wants its own
//! ([`crate::text::choose`], which shows English instead when there's none); the Language
//! setting's list wants them all, to draw each language's name.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

/// A script egui's default fonts don't draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Script {
    Japanese,
    Korean,
    Chinese,
}

impl Script {
    pub const ALL: [Script; 3] = [Script::Japanese, Script::Korean, Script::Chinese];

    fn index(self) -> usize {
        self as usize
    }

    /// Its name in the log.
    pub fn name(self) -> &'static str {
        match self {
            Script::Japanese => "Japanese",
            Script::Korean => "Korean",
            Script::Chinese => "Simplified Chinese",
        }
    }

    /// Its language as fontconfig names it (`fc-list :lang=ja`).
    #[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
    fn fontconfig_lang(self) -> &'static str {
        match self {
            Script::Japanese => "ja",
            Script::Korean => "ko",
            Script::Chinese => "zh-cn",
        }
    }

    /// The font files to try, in order, each with the face in it to use.
    fn candidates(self) -> Vec<(PathBuf, u32)> {
        candidates(self)
    }
}

#[cfg(windows)]
fn candidates(s: Script) -> Vec<(PathBuf, u32)> {
    let fonts =
        PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
            .join("Fonts");
    let files: &[(&str, u32)] = match s {
        Script::Japanese => &[("YuGothR.ttc", 0), ("meiryo.ttc", 0), ("msgothic.ttc", 0)],
        Script::Korean => &[("malgun.ttf", 0), ("gulim.ttc", 0)],
        Script::Chinese => &[("msyh.ttc", 0), ("simsun.ttc", 0)],
    };
    files.iter().map(|(f, i)| (fonts.join(f), *i)).collect()
}

#[cfg(target_os = "macos")]
fn candidates(s: Script) -> Vec<(PathBuf, u32)> {
    let files: &[(&str, u32)] = match s {
        Script::Japanese => &[
            ("/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc", 0),
            ("/System/Library/Fonts/Hiragino Sans GB.ttc", 0),
        ],
        Script::Korean => &[
            ("/System/Library/Fonts/AppleSDGothicNeo.ttc", 0),
            ("/System/Library/Fonts/Supplemental/AppleGothic.ttf", 0),
        ],
        Script::Chinese => &[
            ("/System/Library/Fonts/PingFang.ttc", 0),
            ("/System/Library/Fonts/Hiragino Sans GB.ttc", 0),
            ("/System/Library/Fonts/STHeiti Light.ttc", 0),
        ],
    };
    files.iter().map(|(f, i)| (PathBuf::from(f), *i)).collect()
}

/// Noto Sans CJK where the distributions put it (its collection's faces: Japanese 0, Korean 1,
/// Simplified Chinese 2). Checked before invoking `fc-list` ([`fallback_candidates`]).
#[cfg(not(any(windows, target_os = "macos")))]
fn candidates(s: Script) -> Vec<(PathBuf, u32)> {
    let face = match s {
        Script::Japanese => 0,
        Script::Korean => 1,
        Script::Chinese => 2,
    };
    [
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/noto/NotoSansCJK-Regular.ttc",
    ]
    .iter()
    .map(|f| (PathBuf::from(f), face))
    .collect()
}

/// Fallback candidates queried only when none of [`candidates`] exist on disk.
#[cfg(not(any(windows, target_os = "macos")))]
fn fallback_candidates(s: Script) -> Vec<(PathBuf, u32)> {
    match std::process::Command::new("fc-list")
        .args([
            &format!(":lang={}", s.fontconfig_lang()),
            "-f",
            "%{file}\t%{index}\n",
        ])
        .output()
    {
        Ok(o) => fontconfig_list(&String::from_utf8_lossy(&o.stdout)),
        Err(_) => Vec::new(),
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn fallback_candidates(_s: Script) -> Vec<(PathBuf, u32)> {
    Vec::new()
}

/// `fc-list -f '%{file}\t%{index}\n'`'s lines as files and faces, TrueType and OpenType only.
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
fn fontconfig_list(text: &str) -> Vec<(PathBuf, u32)> {
    let mut out: Vec<(PathBuf, u32)> = text
        .lines()
        .filter_map(|l| {
            let (file, index) = l.split_once('\t')?;
            let lower = file.to_ascii_lowercase();
            // Fontconfig encodes variable-font named instances in the upper 16 bits of `%{index}`;
            // mask to the 16-bit TTC face index so egui / ab_glyph never gets an out-of-range face.
            let face_index = index.trim().parse::<u32>().unwrap_or(0) & 0xFFFF;
            (lower.ends_with(".ttf") || lower.ends_with(".ttc") || lower.ends_with(".otf"))
                .then(|| (PathBuf::from(file), face_index))
        })
        .collect();
    // Sans fonts first: the panel's own font is a sans.
    out.sort_by_key(|(f, _)| !f.to_string_lossy().to_ascii_lowercase().contains("sans"));
    out
}

/// A script's font, read.
struct Font {
    bytes: &'static [u8],
    index: u32,
}

/// Reads a font file once per canonical path and shares the leaked slice across scripts/faces
/// (e.g., Linux `NotoSansCJK-Regular.ttc` shared by Japanese, Korean, and Simplified Chinese).
fn read_font_cached(path: &Path) -> Option<&'static [u8]> {
    static FILES: OnceLock<Mutex<HashMap<PathBuf, &'static [u8]>>> = OnceLock::new();
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let cache = FILES.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(&bytes) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return Some(bytes);
    }
    let bytes = std::fs::read(path).ok()?;
    let mut map = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&existing) = map.get(&key) {
        return Some(existing);
    }
    let leaked: &'static [u8] = Box::leak(bytes.into_boxed_slice());
    map.insert(key, leaked);
    Some(leaked)
}

/// Each script's font, looked for once: none when the system has none.
fn font(s: Script) -> Option<&'static Font> {
    static FONTS: [OnceLock<Option<Font>>; 3] = [const { OnceLock::new() }; 3];
    FONTS[s.index()]
        .get_or_init(|| {
            let since = std::time::Instant::now();
            let mut tried = s.candidates();
            let try_read = |list: &[(PathBuf, u32)]| -> Option<Font> {
                for (path, index) in list {
                    if let Some(bytes) = read_font_cached(path)
                        && Vertical::of(bytes, *index).is_some()
                    {
                        eprintln!(
                            "fonts: {} from {} ({} MB) in {:.0} ms",
                            s.name(),
                            path.display(),
                            bytes.len() >> 20,
                            since.elapsed().as_secs_f64() * 1000.0
                        );
                        return Some(Font {
                            bytes,
                            index: *index,
                        });
                    }
                }
                None
            };
            if let Some(found) = try_read(&tried) {
                return Some(found);
            }
            let fallback = fallback_candidates(s);
            if let Some(found) = try_read(&fallback) {
                return Some(found);
            }
            tried.extend(fallback);
            eprintln!(
                "fonts: no {} font found (looked for {})",
                s.name(),
                tried
                    .iter()
                    .map(|(p, _)| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            None
        })
        .as_ref()
}

/// Which scripts' fonts the contexts get, whether an async load has started, how many async
/// loads are currently in flight, and a count that changes when the wanted set changes.
static WANTED: [AtomicBool; 3] = [const { AtomicBool::new(false) }; 3];
static STARTED: [AtomicBool; 3] = [const { AtomicBool::new(false) }; 3];
static IN_FLIGHT: AtomicU32 = AtomicU32::new(0);
static CHANGES: AtomicU32 = AtomicU32::new(1);

/// The script's font from now on, in every context ([`sync`]): whether the system has one.
pub fn want(s: Script) -> bool {
    STARTED[s.index()].store(true, Ordering::Relaxed);
    let found = font(s).is_some();
    if found && !WANTED[s.index()].swap(true, Ordering::Release) {
        CHANGES.fetch_add(1, Ordering::Release);
    }
    found
}

struct InFlightGuard(bool);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.0 {
            IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// Loads the script's font asynchronously on a background thread (at most once per script),
/// bumping [`CHANGES`] once ready so [`sync`] picks it up on the next frame without blocking
/// startup or UI interaction.
pub fn want_async(s: Script) {
    if WANTED[s.index()].load(Ordering::Acquire) || STARTED[s.index()].swap(true, Ordering::AcqRel)
    {
        return;
    }
    IN_FLIGHT.fetch_add(1, Ordering::AcqRel);
    let mut fallback = InFlightGuard(true);
    if std::thread::Builder::new()
        .name(format!("font {}", s.name()))
        .spawn(move || {
            let _guard = InFlightGuard(true);
            let _ = want(s);
        })
        .is_ok()
    {
        fallback.0 = false;
    } else {
        let _ = want(s);
    }
}

/// Whether any asynchronous system font load is still in flight.
pub fn loading() -> bool {
    IN_FLIGHT.load(Ordering::Acquire) > 0
}

/// Gives `ctx` the fonts wanted when they or the active script changed since `seen` (0 for a new
/// context): egui's own first, then the scripts', the language shown's script before the others.
pub fn sync(ctx: &egui::Context, seen: &mut u32) {
    let first = crate::text::script();
    let script_tag = first.map_or(0u32, |s| s.index() as u32 + 1);
    let now = (CHANGES.load(Ordering::Acquire) << 2) | script_tag;
    if *seen == now {
        return;
    }
    *seen = now;
    let mut defs = egui::FontDefinitions::default();
    let order = first
        .into_iter()
        .chain(Script::ALL.into_iter().filter(|s| Some(*s) != first));
    for s in order {
        // Only what's wanted (and therefore already loaded into `FONTS`) is attached.
        if !WANTED[s.index()].load(Ordering::Acquire) {
            continue;
        }
        let Some(f) = font(s) else { continue };
        let name = format!("system {}", s.name());
        let mut data = egui::FontData::from_static(f.bytes);
        data.index = f.index;
        // On egui's own font's baseline.
        let primary = defs
            .font_data
            .get("Ubuntu-Light")
            .map(|d| (&*d.font, d.index));
        if let (Some(p), Some(c)) = (
            primary.and_then(|(b, i)| Vertical::of(b, i)),
            Vertical::of(f.bytes, f.index),
        ) {
            data.tweak.y_offset_factor = c.shift_onto(&p);
        }
        defs.font_data
            .insert(name.clone(), std::sync::Arc::new(data));
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            defs.families.entry(family).or_default().push(name.clone());
        }
    }
    ctx.set_fonts(defs);
}

/// A face's vertical metrics as egui lays it out, in ems: the ascent, the descent (negative)
/// and the line gap, the OS/2 table's typographic ones when its USE_TYPO_METRICS bit says to,
/// else `hhea`'s.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Vertical {
    ascent: f32,
    descent: f32,
    gap: f32,
}

impl Vertical {
    /// Face `index`'s, of a TrueType or OpenType file or collection.
    fn of(file: &[u8], index: u32) -> Option<Vertical> {
        let u16_at = |at: usize| Some(u16::from_be_bytes(file.get(at..at + 2)?.try_into().ok()?));
        let u32_at = |at: usize| Some(u32::from_be_bytes(file.get(at..at + 4)?.try_into().ok()?));
        let face = if file.get(..4) == Some(b"ttcf") {
            let count = u32_at(8)?;
            if index >= count {
                return None;
            }
            let off = 12usize.checked_add(4usize.checked_mul(index as usize)?)?;
            u32_at(off)? as usize
        } else {
            if index != 0 {
                return None;
            }
            0
        };
        let table = |tag: &[u8; 4]| {
            (0..usize::from(u16_at(face.checked_add(4)?)?))
                .map(|i| face.checked_add(12)?.checked_add(16 * i))
                .find(|at| at.is_some_and(|at| file.get(at..at + 4) == Some(tag)))
                .flatten()
                .and_then(|at| u32_at(at.checked_add(8)?))
                .map(|o| o as usize)
        };
        let em_raw = u16_at(table(b"head")?.checked_add(18)?)?;
        if em_raw == 0 {
            return None;
        }
        let em = f32::from(em_raw);
        let i16_at = |at: usize| Some(f32::from(u16_at(at)? as i16) / em);
        if let Some(os2) = table(b"OS/2")
            && u16_at(os2 + 62)? & 0x80 != 0
        {
            return Some(Vertical {
                ascent: i16_at(os2 + 68)?,
                descent: i16_at(os2 + 70)?,
                gap: i16_at(os2 + 72)?,
            });
        }
        let hhea = table(b"hhea")?;
        Some(Vertical {
            ascent: i16_at(hhea + 4)?,
            descent: i16_at(hhea + 6)?,
            gap: i16_at(hhea + 8)?,
        })
    }

    fn row(&self) -> f32 {
        self.ascent - self.descent + self.gap
    }

    /// How far down to shift this fallback face's glyphs, in ems of the font size, to put them on
    /// `primary`'s baseline: egui places a fallback glyph's baseline at the face's ascent plus
    /// half the difference of the rows' heights.
    fn shift_onto(&self, primary: &Vertical) -> f32 {
        primary.ascent - (self.ascent + 0.5 * (primary.row() - self.row()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// egui's own font's metrics read from its file, and a fallback with a taller row shifted
    /// down onto its baseline (Yu Gothic's metrics), one with a shorter row up.
    #[test]
    fn fallback_faces_sit_on_the_baseline() {
        let defs = egui::FontDefinitions::default();
        let ubuntu = &defs.font_data["Ubuntu-Light"];
        let u = Vertical::of(&ubuntu.font, 0).expect("Ubuntu Light's metrics");
        let near = |a: f32, b: f32| (a - b).abs() < 1e-3;
        assert!(
            near(u.ascent, 0.932) && near(u.descent, -0.189) && near(u.gap, 0.028),
            "{u:?}"
        );
        let yu = Vertical {
            ascent: 1802.0 / 2048.0,
            descent: -455.0 / 2048.0,
            gap: 1024.0 / 2048.0,
        };
        assert!(near(yu.shift_onto(&u), 0.2784), "{}", yu.shift_onto(&u));
        let malgun = Vertical {
            ascent: 2229.0 / 2048.0,
            descent: -495.0 / 2048.0,
            gap: 0.0,
        };
        assert!(malgun.shift_onto(&u) < 0.0);
        assert_eq!(u.shift_onto(&u), 0.0);
        assert_eq!(Vertical::of(b"not a font", 0), None);
    }

    /// fontconfig's list: TrueType and OpenType files with their faces, sans first; other
    /// formats and broken lines dropped.
    #[test]
    fn fontconfig_lists_files_and_faces() {
        let list = "/a/NotoSerifCJK-Regular.ttc\t2\n/b/NotoSansCJK-Regular.ttc\t65537\n/c/font.pcf.gz\t0\nnonsense\n/d/x.otf\t\n";
        assert_eq!(
            fontconfig_list(list),
            [
                (PathBuf::from("/b/NotoSansCJK-Regular.ttc"), 1),
                (PathBuf::from("/a/NotoSerifCJK-Regular.ttc"), 2),
                (PathBuf::from("/d/x.otf"), 0),
            ]
        );
        let defs = egui::FontDefinitions::default();
        let ubuntu = &defs.font_data["Ubuntu-Light"];
        assert_eq!(
            Vertical::of(&ubuntu.font, 1),
            None,
            "nonzero face index must be rejected for non-collection fonts"
        );
    }

    /// Each script has fonts to try, and wanting one the system has adds it to a context's
    /// fonts after egui's own, once.
    #[test]
    fn a_wanted_font_joins_the_contexts() {
        for s in Script::ALL {
            assert!(!s.candidates().is_empty(), "{s:?}");
        }
        let Some(s) = Script::ALL.into_iter().find(|s| want(*s)) else {
            eprintln!("no CJK font on this system: nothing to add");
            return;
        };
        let ctx = egui::Context::default();
        let mut seen = 0;
        sync(&ctx, &mut seen);
        let _ = ctx.run_ui(egui::RawInput::default(), |_| {});
        let fonts = ctx.fonts(|f| f.definitions().clone());
        let proportional = &fonts.families[&egui::FontFamily::Proportional];
        let name = format!("system {}", s.name());
        let at = proportional.iter().position(|n| *n == name).expect("added");
        assert!(at > 0, "after egui's own fonts");
        let again = seen;
        sync(&ctx, &mut seen);
        assert_eq!(seen, again, "nothing new: unchanged");
    }

    #[test]
    fn font_files_are_deduplicated_by_canonical_path() {
        let dir = std::env::temp_dir().join(format!("melee-hd-font-dedup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("shared.ttc");
        std::fs::write(&file, b"ttcf-fake-font-bytes").unwrap();
        let alt = dir.join(".").join("shared.ttc");

        let a = read_font_cached(&file).expect("first read");
        let b = read_font_cached(&alt).expect("cached read");
        assert!(std::ptr::eq(a.as_ptr(), b.as_ptr()));
        assert_eq!(a, b"ttcf-fake-font-bytes");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
