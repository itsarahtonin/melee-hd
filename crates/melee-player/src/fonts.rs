//! The system's own fonts for what egui's default fonts can't draw: Japanese, Korean and
//! Chinese (milestone 7's task 25; Sarah, 2026-11-29: "system font sounds good to me"). Nothing
//! is shipped: each script's font is the first of its candidates the system has (Windows' Yu
//! Gothic, Malgun Gothic and Microsoft YaHei, macOS's Hiragino, Apple SD Gothic Neo and
//! PingFang, Linux's Noto Sans CJK or whatever fontconfig has for the language), loaded lazily
//! only when needed and added to every egui context after egui's own fonts, so Latin text draws
//! as before. The active language wants its own script ([`crate::text::choose`], which shows
//! English instead when there's none), and the Language setting's dropdown wants them all while
//! open to draw each language's name. Font bytes are reference-counted (`Arc<egui::FontData>`)
//! rather than leaked, so switching back to a Latin language or closing the Language dropdown
//! drops unused CJK fonts and frees their memory.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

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

    pub(crate) fn bit(self) -> u8 {
        1u8 << self.index()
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
    let mut cmd = std::process::Command::new("fc-list");
    melee_gpu::needs::clean_child_env(&mut cmd);
    match cmd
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

/// Reads a font file once per canonical path while any caller still holds the bytes, sharing the
/// allocation via [`Weak`] so unused font files are freed rather than leaked.
fn read_font_cached(path: &Path) -> Option<Arc<Vec<u8>>> {
    static FILES: OnceLock<Mutex<HashMap<PathBuf, Weak<Vec<u8>>>>> = OnceLock::new();
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let cache = FILES.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let mut map = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = map.get(&key).and_then(Weak::upgrade) {
            return Some(existing);
        }
        map.retain(|_, v| v.strong_count() > 0);
    }
    let bytes = std::fs::read(path).ok()?;
    let mut map = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = map.get(&key).and_then(Weak::upgrade) {
        return Some(existing);
    }
    let shared = Arc::new(bytes);
    map.insert(key, Arc::downgrade(&shared));
    Some(shared)
}

/// Vertical metrics of egui's primary font (`Ubuntu-Light`), computed once when a CJK fallback
/// font is first loaded.
fn primary_vertical() -> Option<Vertical> {
    static PRIMARY: OnceLock<Option<Vertical>> = OnceLock::new();
    *PRIMARY.get_or_init(|| {
        let defs = egui::FontDefinitions::default();
        let ubuntu = defs.font_data.get("Ubuntu-Light")?;
        Vertical::of(&ubuntu.font, ubuntu.index)
    })
}

/// Builds an owned, baseline-aligned [`egui::FontData`] from `bytes` and `index` without leaking.
fn make_font_data(bytes: Arc<Vec<u8>>, index: u32) -> Option<Arc<egui::FontData>> {
    let vertical = Vertical::of(&bytes, index)?;
    // Move the `Vec<u8>` directly when unshared (zero extra copy); clone only when another thread
    // currently holds a handle to the same `.ttc` file.
    let owned = Arc::try_unwrap(bytes).unwrap_or_else(|shared| (*shared).clone());
    let mut data = egui::FontData::from_owned(owned);
    data.index = index;
    if let Some(primary) = primary_vertical() {
        data.tweak.y_offset_factor = vertical.shift_onto(&primary);
    }
    Some(Arc::new(data))
}

/// Loads `s`'s system font from disk on demand: none when the system has none.
fn load_font(s: Script) -> Option<Arc<egui::FontData>> {
    let since = std::time::Instant::now();
    let mut tried = s.candidates();
    let try_read = |list: &[(PathBuf, u32)]| -> Option<Arc<egui::FontData>> {
        for (path, index) in list {
            let Some(bytes) = read_font_cached(path) else {
                continue;
            };
            let len = bytes.len();
            if let Some(data) = make_font_data(bytes, *index) {
                eprintln!(
                    "fonts: {} from {} ({} MB) in {:.0} ms",
                    s.name(),
                    path.display(),
                    len >> 20,
                    since.elapsed().as_secs_f64() * 1000.0
                );
                return Some(data);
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
}

struct Slot {
    data: Option<Arc<egui::FontData>>,
    wanted: bool,
    missing: bool,
    generation: u64,
    loading_gen: Option<u64>,
}

impl Slot {
    const fn new() -> Self {
        Self {
            data: None,
            wanted: false,
            missing: false,
            generation: 0,
            loading_gen: None,
        }
    }
}

struct State {
    slots: Mutex<[Slot; 3]>,
    /// Bitmask of scripts that currently hold data, are wanted, or have a load in flight.
    active_mask: AtomicU8,
    /// Bitmask of scripts that currently have an async load in flight.
    loading_mask: AtomicU8,
    /// Nonzero revision bumped whenever the wanted set changes.
    changes: AtomicU32,
}

impl State {
    const fn new() -> Self {
        Self {
            slots: Mutex::new([const { Slot::new() }; 3]),
            active_mask: AtomicU8::new(0),
            loading_mask: AtomicU8::new(0),
            changes: AtomicU32::new(1),
        }
    }

    fn refresh_masks(&self, slots: &[Slot; 3]) {
        let mut active = 0u8;
        let mut loading = 0u8;
        for (i, slot) in slots.iter().enumerate() {
            if slot.wanted || slot.data.is_some() || slot.loading_gen.is_some() {
                active |= 1u8 << i;
            }
            if slot.loading_gen.is_some() {
                loading |= 1u8 << i;
            }
        }
        self.active_mask.store(active, Ordering::Release);
        self.loading_mask.store(loading, Ordering::Release);
    }

    /// Bumps the revision counter while holding `self.slots`, keeping it in `1..=0x3FFF_FFFF`
    /// so `(changes << 2) | script_tag` never collides with `seen == 0`.
    fn bump_changes(&self) {
        let next = self.changes.load(Ordering::Relaxed).wrapping_add(1) & 0x3FFF_FFFF;
        self.changes
            .store(if next == 0 { 1 } else { next }, Ordering::Release);
    }

    fn want_with(
        &self,
        s: Script,
        loader: impl FnOnce(Script) -> Option<Arc<egui::FontData>>,
    ) -> bool {
        {
            let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            let slot = &slots[s.index()];
            if slot.wanted && slot.data.is_some() {
                return true;
            }
            if slot.missing {
                return false;
            }
        }
        let loaded = loader(s);
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let slot = &mut slots[s.index()];
        if slot.wanted && slot.data.is_some() {
            return true;
        }
        slot.loading_gen = None;
        let found = match loaded {
            Some(data) => {
                slot.data = Some(data);
                slot.wanted = true;
                slot.missing = false;
                self.bump_changes();
                true
            }
            None => {
                slot.missing = true;
                false
            }
        };
        self.refresh_masks(&slots);
        found
    }

    fn finish_async(&self, s: Script, generation: u64, loaded: Option<Arc<egui::FontData>>) {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let slot = &mut slots[s.index()];
        if slot.generation != generation {
            // Released before the background load finished; drop `loaded` without attaching it.
            if slot.loading_gen == Some(generation) {
                slot.loading_gen = None;
                self.refresh_masks(&slots);
            }
            return;
        }
        slot.loading_gen = None;
        if !slot.wanted {
            match loaded {
                Some(data) => {
                    slot.data = Some(data);
                    slot.wanted = true;
                    slot.missing = false;
                    self.bump_changes();
                }
                None => {
                    slot.missing = true;
                }
            }
        }
        self.refresh_masks(&slots);
    }

    fn want_async(&'static self, s: Script) {
        let generation = {
            let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            let slot = &mut slots[s.index()];
            if slot.wanted || slot.missing || slot.loading_gen == Some(slot.generation) {
                return;
            }
            let generation = slot.generation;
            slot.loading_gen = Some(generation);
            self.refresh_masks(&slots);
            generation
        };
        struct FinishGuard {
            state: &'static State,
            script: Script,
            generation: u64,
            done: bool,
        }
        impl Drop for FinishGuard {
            fn drop(&mut self) {
                if !self.done {
                    let mut slots = self.state.slots.lock().unwrap_or_else(|e| e.into_inner());
                    let slot = &mut slots[self.script.index()];
                    if slot.loading_gen == Some(self.generation) {
                        slot.loading_gen = None;
                        self.state.refresh_masks(&slots);
                    }
                }
            }
        }
        let mut fallback = FinishGuard {
            state: self,
            script: s,
            generation,
            done: false,
        };
        if std::thread::Builder::new()
            .name(format!("font {}", s.name()))
            .spawn(move || {
                let mut guard = FinishGuard {
                    state: self,
                    script: s,
                    generation,
                    done: false,
                };
                let loaded = load_font(s);
                self.finish_async(s, generation, loaded);
                guard.done = true;
            })
            .is_ok()
        {
            fallback.done = true;
        } else {
            let loaded = load_font(s);
            self.finish_async(s, generation, loaded);
            fallback.done = true;
        }
    }

    fn retain_only(&self, keep: Option<Script>) {
        self.retain_mask(keep.map_or(0u8, Script::bit));
    }

    fn retain_mask(&self, keep_mask: u8) {
        if (self.active_mask.load(Ordering::Acquire) & !keep_mask) == 0 {
            return;
        }
        let mut dropped = Vec::new();
        {
            let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            let mut changed = false;
            for s in Script::ALL {
                if (keep_mask & s.bit()) != 0 {
                    continue;
                }
                let slot = &mut slots[s.index()];
                if slot.wanted || slot.data.is_some() || slot.loading_gen.is_some() {
                    slot.generation = slot.generation.wrapping_add(1);
                    slot.loading_gen = None;
                    if let Some(data) = slot.data.take() {
                        dropped.push(data);
                    }
                    if slot.wanted {
                        slot.wanted = false;
                        changed = true;
                    }
                }
            }
            if changed {
                self.bump_changes();
            }
            self.refresh_masks(&slots);
        }
        // Drop freed font buffers outside the mutex.
        drop(dropped);
    }

    fn loading(&self) -> bool {
        self.loading_mask.load(Ordering::Acquire) != 0
    }

    fn sync_for(&self, ctx: &egui::Context, seen: &mut u32, first: Option<Script>) -> bool {
        let script_tag = first.map_or(0u32, |s| s.index() as u32 + 1);
        let now = (self.changes.load(Ordering::Acquire) << 2) | script_tag;
        if *seen == now {
            return false;
        }
        let had_synced = *seen != 0;
        let (wanted, actual_changes): ([Option<Arc<egui::FontData>>; 3], u32) = {
            let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            let fonts = std::array::from_fn(|i| {
                let slot = &slots[i];
                slot.wanted.then(|| slot.data.clone()).flatten()
            });
            (fonts, self.changes.load(Ordering::Acquire))
        };
        *seen = (actual_changes << 2) | script_tag;
        let any_wanted = wanted.iter().any(Option::is_some);
        if !any_wanted && !had_synced {
            // Fresh context and no system CJK fonts wanted: egui's default fonts already apply.
            return false;
        }
        let mut defs = egui::FontDefinitions::default();
        if any_wanted {
            let order = first
                .into_iter()
                .chain(Script::ALL.into_iter().filter(|s| Some(*s) != first));
            for s in order {
                let Some(data) = wanted[s.index()].clone() else {
                    continue;
                };
                let name = format!("system {}", s.name());
                defs.font_data.insert(name.clone(), data);
                for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                    defs.families.entry(family).or_default().push(name.clone());
                }
            }
        }
        ctx.set_fonts(defs);
        ctx.request_repaint();
        true
    }

    #[cfg(test)]
    fn loaded_bytes(&self) -> usize {
        let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        slots
            .iter()
            .filter_map(|slot| slot.data.as_ref().map(|d| d.font.len()))
            .sum()
    }

    #[cfg(test)]
    fn font_weak(&self, s: Script) -> Option<Weak<egui::FontData>> {
        let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        slots[s.index()].data.as_ref().map(Arc::downgrade)
    }
}

static STATE: State = State::new();

/// The script's font from now on, in every context ([`sync`]): whether the system has one.
pub fn want(s: Script) -> bool {
    STATE.want_with(s, load_font)
}

/// Loads the script's font asynchronously on a background thread (at most once while active),
/// bumping the revision once ready so [`sync`] picks it up on the next frame without blocking
/// startup or UI interaction.
pub fn want_async(s: Script) {
    STATE.want_async(s);
}

/// Loads every script whose [`Script::bit`] is set in `mask` asynchronously.
pub fn want_async_mask(mask: u8) {
    for s in Script::ALL {
        if (mask & s.bit()) != 0 {
            STATE.want_async(s);
        }
    }
}

/// Releases every CJK script font other than `keep`, so switching back to a Latin language (or
/// closing the Language dropdown) drops unused font memory on the next [`sync`].
pub fn retain_only(keep: Option<Script>) {
    STATE.retain_only(keep);
}

/// Releases every CJK script font whose [`Script::bit`] is not set in `keep_mask`.
pub fn retain_mask(keep_mask: u8) {
    STATE.retain_mask(keep_mask);
}

/// Returns the bitmask of CJK scripts needed to render `text` without fallback boxes (e.g.
/// Japanese player tags or CJK folder names in Recordings while the UI language is Latin).
/// Hangul selects Korean, Kana selects Japanese, and Han/CJK punctuation uses Chinese when
/// `active` is Chinese and Japanese otherwise.
pub fn scripts_in_text(text: &str, active: Option<Script>) -> u8 {
    let mut mask = 0u8;
    for ch in text.chars() {
        let code = ch as u32;
        if code < 0x1100 {
            continue;
        }
        if matches!(
            code,
            0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7AF | 0xD7B0..=0xD7FF
        ) {
            mask |= Script::Korean.bit();
        } else if matches!(
            code,
            0x3040..=0x309F | 0x30A0..=0x30FF | 0x31F0..=0x31FF | 0xFF65..=0xFF9F
        ) {
            mask |= Script::Japanese.bit();
        } else if matches!(
            code,
            0x3000..=0x303F
                | 0x3400..=0x4DBF
                | 0x4E00..=0x9FFF
                | 0xF900..=0xFAFF
                | 0xFF00..=0xFF64
                | 0xFFE0..=0xFFEF
                | 0x20000..=0x2FA1F
        ) {
            let han = if active == Some(Script::Chinese) {
                Script::Chinese
            } else {
                Script::Japanese
            };
            mask |= han.bit();
        }
    }
    mask
}

fn collect_shape_scripts(shape: &egui::epaint::Shape, active: Option<Script>, mask: &mut u8) {
    match shape {
        egui::epaint::Shape::Text(t) => {
            *mask |= scripts_in_text(t.galley.text(), active);
        }
        egui::epaint::Shape::Vec(children) => {
            for child in children {
                collect_shape_scripts(child, active, mask);
            }
        }
        _ => {}
    }
}

/// Returns the bitmask of CJK scripts required by all text shapes rendered in `shapes`.
pub fn scripts_in_shapes(shapes: &[egui::epaint::ClippedShape], active: Option<Script>) -> u8 {
    let mut mask = 0u8;
    for clipped in shapes {
        collect_shape_scripts(&clipped.shape, active, &mut mask);
    }
    mask
}

/// Whether any asynchronous system font load is still in flight.
pub fn loading() -> bool {
    STATE.loading()
}

/// Gives `ctx` the fonts wanted when they or the active script changed since `seen` (0 for a new
/// context): egui's own first, then the scripts', the language shown's script before the others.
/// Returns `true` when `ctx.set_fonts` was called.
pub fn sync(ctx: &egui::Context, seen: &mut u32) -> bool {
    STATE.sync_for(ctx, seen, crate::text::script())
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

    /// Steps `ctx` one empty frame and clears its `TexturesDelta` so debug `epaint` drop asserts
    /// do not fire in headless unit tests.
    fn step_ui(ctx: &egui::Context) {
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
        out.textures_delta.clear();
    }

    /// Each script has fonts to try, and wanting one the system has adds it to a context's
    /// fonts after egui's own, once, and releasing it removes it again.
    #[test]
    fn a_wanted_font_joins_the_contexts() {
        for s in Script::ALL {
            assert!(!s.candidates().is_empty(), "{s:?}");
        }
        // Use a dedicated `State` instance so concurrent UI tests touching the global `STATE`
        // cannot hold an extra `Arc` reference across our drop check.
        let state = State::new();
        let Some(s) = Script::ALL
            .into_iter()
            .find(|s| state.want_with(*s, load_font))
        else {
            eprintln!("no CJK font on this system: nothing to add");
            return;
        };
        let ctx = egui::Context::default();
        let mut seen = 0;
        assert!(state.sync_for(&ctx, &mut seen, None));
        step_ui(&ctx);
        let name = format!("system {}", s.name());
        ctx.fonts(|f| {
            let proportional = &f.definitions().families[&egui::FontFamily::Proportional];
            let at = proportional.iter().position(|n| *n == name).expect("added");
            assert!(at > 0, "after egui's own fonts");
        });
        let again = seen;
        assert!(!state.sync_for(&ctx, &mut seen, None));
        assert_eq!(seen, again, "nothing new: unchanged");
        // Releasing all CJK fonts resets the context back to egui's default fonts cleanly.
        let weak = state.font_weak(s).expect("live font Arc");
        state.retain_only(None);
        assert_eq!(state.loaded_bytes(), 0);
        assert!(state.sync_for(&ctx, &mut seen, None));
        step_ui(&ctx);
        ctx.fonts(|f| {
            assert!(!f.definitions().font_data.contains_key(&name));
        });
        assert!(
            weak.upgrade().is_none(),
            "system font allocation must be freed once dropped from both State and egui::Context"
        );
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
        let weak = Arc::downgrade(&a);
        assert!(std::ptr::eq(a.as_ptr(), b.as_ptr()));
        assert_eq!(a.as_slice(), b"ttcf-fake-font-bytes");
        drop(a);
        drop(b);
        assert!(
            weak.upgrade().is_none(),
            "cached font bytes must be freed once all callers drop them"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Valid TrueType font bytes copied from egui's built-in font for deterministic tests even on
    /// hosts without CJK system fonts installed.
    fn synthetic_font_bytes() -> Vec<u8> {
        let defs = egui::FontDefinitions::default();
        defs.font_data["Ubuntu-Light"].font.as_ref().to_vec()
    }

    /// English and every European language start up with 0 CJK font bytes loaded and never probe
    /// any CJK font files.
    #[test]
    fn english_and_european_startup_loads_zero_cjk_bytes() {
        let state = State::new();
        let ctx = egui::Context::default();
        let mut seen = 0;
        let probes = std::cell::Cell::new(0usize);

        for lang in crate::text::LANGUAGES.iter().filter(|l| l.script.is_none()) {
            let shown = crate::text::apply_choice(
                crate::text::Choice::Is(lang.key),
                |_| {
                    probes.set(probes.get() + 1);
                    true
                },
                |keep| state.retain_only(keep),
            );
            assert_eq!(crate::text::LANGUAGES[shown].key, lang.key);
            assert!(!state.sync_for(&ctx, &mut seen, None));
            step_ui(&ctx);
            assert_eq!(
                state.loaded_bytes(),
                0,
                "{} must load 0 CJK bytes",
                lang.key
            );
            let has_system = ctx.fonts(|f| {
                f.definitions()
                    .font_data
                    .keys()
                    .any(|k| k.starts_with("system "))
            });
            assert!(!has_system, "{} must not attach system CJK fonts", lang.key);
        }
        assert_eq!(
            probes.get(),
            0,
            "English and European languages must never probe CJK fonts"
        );
    }

    /// Switching live to `ja`, `ko`, and `zh-Hans` loads each font lazily via `Arc` without
    /// leaking, and switching to another language or back to English drops and frees the previous
    /// font's bytes completely.
    #[test]
    fn switching_to_cjk_loads_lazily_and_switching_back_frees_without_leak() {
        let state = State::new();
        let ctx = egui::Context::default();
        let mut seen = 0;
        let sample = synthetic_font_bytes();
        assert_eq!(state.loaded_bytes(), 0);
        assert!(!state.sync_for(&ctx, &mut seen, None));

        let cjk = [
            ("ja", Script::Japanese),
            ("ko", Script::Korean),
            ("zh-Hans", Script::Chinese),
        ];
        let mut prev_weak: Option<(Script, Weak<egui::FontData>)> = None;

        for (key, script) in cjk {
            let shown = crate::text::apply_choice(
                crate::text::Choice::Is(key),
                |s| state.want_with(s, |_| make_font_data(Arc::new(sample.clone()), 0)),
                |keep| state.retain_only(keep),
            );
            assert_eq!(crate::text::LANGUAGES[shown].key, key);
            assert_eq!(state.loaded_bytes(), sample.len());
            assert!(state.sync_for(&ctx, &mut seen, Some(script)));
            step_ui(&ctx);

            let name = format!("system {}", script.name());
            ctx.fonts(|f| {
                let defs = f.definitions();
                assert!(defs.font_data.contains_key(&name), "missing {name}");
                assert!(
                    defs.families[&egui::FontFamily::Proportional].contains(&name),
                    "{name} in Proportional"
                );
                assert!(
                    defs.families[&egui::FontFamily::Monospace].contains(&name),
                    "{name} in Monospace"
                );
            });

            if let Some((old_script, old_weak)) = prev_weak.take() {
                assert!(
                    old_weak.upgrade().is_none(),
                    "{} font data must be freed after switching to {}",
                    old_script.name(),
                    script.name()
                );
            }
            prev_weak = Some((script, state.font_weak(script).expect("loaded weak")));
        }

        // Switching back to English drops the last CJK font from both `State` and `egui::Context`.
        let shown = crate::text::apply_choice(
            crate::text::Choice::Is("en"),
            |_| panic!("English must not load a CJK font"),
            |keep| state.retain_only(keep),
        );
        assert_eq!(crate::text::LANGUAGES[shown].key, "en");
        assert_eq!(state.loaded_bytes(), 0);
        assert!(state.sync_for(&ctx, &mut seen, None));
        step_ui(&ctx);

        let has_system = ctx.fonts(|f| {
            f.definitions()
                .font_data
                .keys()
                .any(|k| k.starts_with("system "))
        });
        assert!(!has_system, "English must clear all system CJK fonts");
        let (last_script, last_weak) = prev_weak.expect("last CJK weak");
        assert!(
            last_weak.upgrade().is_none(),
            "{} font data must be freed when switching back to English",
            last_script.name()
        );
    }

    /// An in-flight async font load cancelled by `retain_only` before completion must discard its
    /// bytes without attaching or leaking them.
    #[test]
    fn cancelled_async_load_drops_font_without_attaching() {
        let state = State::new();
        let sample = synthetic_font_bytes();
        let generation = {
            let mut slots = state.slots.lock().unwrap();
            let slot = &mut slots[Script::Korean.index()];
            let g = slot.generation;
            slot.loading_gen = Some(g);
            state.refresh_masks(&slots);
            g
        };
        assert!(state.loading());

        // User closes the Language dropdown / switches to English before the background read ends.
        state.retain_only(None);
        assert!(!state.loading());

        let loaded = make_font_data(Arc::new(sample), 0).expect("valid font");
        let weak = Arc::downgrade(&loaded);
        state.finish_async(Script::Korean, generation, Some(loaded));

        assert_eq!(state.loaded_bytes(), 0);
        assert!(!state.loading());
        assert!(
            weak.upgrade().is_none(),
            "stale async font load must be dropped immediately"
        );
    }

    #[test]
    fn scripts_in_text_detects_cjk_tags_and_paths_without_triggering_on_latin() {
        assert_eq!(scripts_in_text("Fox (CPU 9) vs Marth — Battle", None), 0);
        assert_eq!(scripts_in_text("Español / Português / Français", None), 0);
        // Japanese player tags & folders trigger Japanese under Latin UI languages.
        assert_eq!(
            scripts_in_text("あむさ vs マルス (対戦フォルダ)", None),
            Script::Japanese.bit()
        );
        // Han characters prefer Chinese when the active UI language is Simplified Chinese.
        assert_eq!(
            scripts_in_text("比赛录像", Some(Script::Chinese)),
            Script::Chinese.bit()
        );
        // Hangul selects Korean; mixed Hangul + Japanese selects both.
        assert_eq!(scripts_in_text("한국어 폴더", None), Script::Korean.bit());
        assert_eq!(
            scripts_in_text("한국어 vs テスト", None),
            Script::Korean.bit() | Script::Japanese.bit()
        );
    }

    #[test]
    fn retain_mask_keeps_visible_cjk_scripts_and_drops_unneeded_ones() {
        let state = State::new();
        let sample = Arc::new(synthetic_font_bytes());
        let load = |_: Script| make_font_data(sample.clone(), 0);
        assert!(state.want_with(Script::Japanese, load));
        assert!(state.want_with(Script::Korean, load));
        assert!(state.want_with(Script::Chinese, load));

        let ja_weak = state.font_weak(Script::Japanese).unwrap();
        let ko_weak = state.font_weak(Script::Korean).unwrap();
        let zh_weak = state.font_weak(Script::Chinese).unwrap();

        // Keep Japanese (e.g. visible replay tag) + Chinese (e.g. active language); drop Korean.
        state.retain_mask(Script::Japanese.bit() | Script::Chinese.bit());
        assert!(ja_weak.upgrade().is_some());
        assert!(zh_weak.upgrade().is_some());
        assert!(ko_weak.upgrade().is_none());

        // Leaving CJK text behind in English drops everything.
        state.retain_mask(0);
        assert!(ja_weak.upgrade().is_none());
        assert!(zh_weak.upgrade().is_none());
        assert_eq!(state.loaded_bytes(), 0);
    }
}
