// SPDX-License-Identifier: GPL-3.0-or-later

//! RetroArch's shader presets (`.slangp`) at the present, the Screen filter's Preset (task 18
//! of docs/milestone-7.md), through librashader's wgpu runtime (MPL-2.0) on the player's own
//! device. A preset loads on a thread of its own, as compiling one can take seconds (on GL the
//! drawing thread waits for it, `crate::needs::serial`); until it has, and if it can't, the
//! picture is drawn as it is without one, and [`State`] says why.
//! A preset's GPU errors while it loads or draws are caught (an error scope), never the
//! device's: a preset that fails is dropped and reported, and the picture stays as it was.
//!
//! Without the `presets` feature (the tools that don't show the present) every preset fails
//! to load, saying so.

#[cfg(any(feature = "presets", test))]
use std::path::Path;
use std::path::PathBuf;
#[cfg(feature = "presets")]
use std::sync::Arc;
#[cfg(any(feature = "presets", test))]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::Instant;

/// Serializes `wgpu::Device::push_error_scope(Validation)` across preset loads and `Post::draw`
/// so two threads never push overlapping validation scopes on the same device.
static ERROR_SCOPE: Mutex<()> = Mutex::new(());

/// Acquires the validation error-scope lock without blocking the presenting thread.
pub(crate) fn try_lock_error_scope() -> Option<MutexGuard<'static, ()>> {
    match ERROR_SCOPE.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(p)) => Some(p.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// Acquires the validation error-scope lock, serializing `wgpu::Device::push_error_scope`
/// across surface configuration, preset loads, and `Post::draw`.
pub fn lock_error_scope() -> MutexGuard<'static, ()> {
    ERROR_SCOPE.lock().unwrap_or_else(|p| p.into_inner())
}

/// A preset to draw through.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// A `.slangp` by its path.
    File(PathBuf),
    /// The built-in crt-royale ([`crate::royale`]), unpacked into this folder as it loads.
    Royale(PathBuf),
}

impl Source {
    /// The preset's path, as loaded (a built-in one's once unpacked).
    pub fn path(&self) -> PathBuf {
        match self {
            Source::File(path) => path.clone(),
            #[cfg(feature = "presets")]
            Source::Royale(dir) => crate::royale::path_in(dir),
            #[cfg(not(feature = "presets"))]
            Source::Royale(dir) => dir.join("crt-royale.slangp"),
        }
    }
}

/// Where the preset asked for stands.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// None asked for.
    Off,
    Loading,
    Ready,
    /// It couldn't be loaded, or it failed drawing: why, in librashader's or wgpu's words.
    Failed(String),
}

#[cfg(all(test, feature = "presets"))]
static ACTIVE_LOADERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(all(test, feature = "presets"))]
pub(crate) fn active_loaders() -> usize {
    ACTIVE_LOADERS.load(std::sync::atomic::Ordering::Acquire)
}

/// Maximum `#include` nesting depth accepted in `.slang` shaders before rejecting the preset
/// (prevents `librashader-preprocess` from overflowing the loader thread's stack on cyclic or
/// pathological include graphs).
#[cfg(any(feature = "presets", test))]
const MAX_INCLUDE_DEPTH: usize = 32;

/// Maximum bytes read from any single `.slangp` or `.slang` file during preflight scanning.
#[cfg(any(feature = "presets", test))]
const MAX_PRESET_FILE_BYTES: usize = 4 * 1024 * 1024;

/// Maximum total expanded source bytes allowed for a single shader's `#include` DAG so an acyclic
/// diamond graph cannot cause exponential preprocessing blowup.
#[cfg(any(feature = "presets", test))]
const MAX_EXPANDED_BYTES: usize = 16 * 1024 * 1024;

/// Maximum `OriginalHistory<N>` / `OriginalHistorySize<N>` index allowed in a shader before
/// librashader allocates host-side history framebuffer storage.
#[cfg(any(feature = "presets", test))]
const MAX_HISTORY_FRAMES: usize = 64;

/// Reads a regular file up to `limit` bytes, refusing special files (FIFOs, `/dev/zero`, Windows
/// device names like `CONIN$`) and lossily decoding non-UTF-8 (e.g. Windows-1252) text so Latin-1
/// shader files are still scanned for `#include` cycles and history bounds.
#[cfg(any(feature = "presets", test))]
fn read_text_file_capped(path: &Path, limit: usize) -> Result<Option<String>, String> {
    use std::io::Read;
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    if !meta.is_file() {
        return Err(format!("not a regular file: {}", path.display()));
    }
    if meta.len() > limit as u64 {
        return Err(format!(
            "preset/shader file exceeds {} MiB: {}",
            limit / (1024 * 1024),
            path.display()
        ));
    }
    let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !file
        .metadata()
        .map_err(|e| format!("{}: {e}", path.display()))?
        .is_file()
    {
        return Err(format!("not a regular file: {}", path.display()));
    }
    let mut buf = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if buf.len() > limit {
        return Err(format!(
            "preset/shader file exceeds {} MiB: {}",
            limit / (1024 * 1024),
            path.display()
        ));
    }
    Ok(Some(match String::from_utf8(buf) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    }))
}

/// Strips GLSL `//` line comments and `/* ... */` block comments so identifiers mentioned only in
/// comments do not trigger preflight rejections.
#[cfg(any(feature = "presets", test))]
fn strip_glsl_comments(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i < bytes.len() {
                if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    i += 2;
                    break;
                }
                i += 1;
            }
            out.push(' ');
        } else {
            let ch = text[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Rejects shaders naming `OriginalHistory<N>` or `OriginalHistorySize<N>` with `N >
/// MAX_HISTORY_FRAMES`, preventing unbounded host-side history framebuffer allocation inside
/// `librashader-runtime-wgpu`.
#[cfg(any(feature = "presets", test))]
fn check_history_indices(text: &str, path: &Path) -> Result<(), String> {
    let stripped = strip_glsl_comments(text);
    let text = stripped.as_str();
    const NEEDLE: &str = "OriginalHistory";
    let bytes = text.as_bytes();
    let mut from = 0;
    while let Some(pos) = text[from..].find(NEEDLE) {
        let start = from + pos;
        let prev_ok =
            start == 0 || !(bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_');
        let after = start + NEEDLE.len();
        from = after;
        if !prev_ok {
            continue;
        }
        let rest = &text[after..];
        let digits_str = rest.strip_prefix("Size").unwrap_or(rest);
        let digits_len = digits_str
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if digits_len == 0 {
            continue;
        }
        let end = digits_str.as_bytes().get(digits_len).copied();
        if end.is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_') {
            continue;
        }
        let idx = digits_str[..digits_len]
            .parse::<usize>()
            .unwrap_or(usize::MAX);
        if idx > MAX_HISTORY_FRAMES {
            return Err(format!(
                "shader requests OriginalHistory{idx} (exceeds limit of {MAX_HISTORY_FRAMES}): {}",
                path.display()
            ));
        }
    }
    Ok(())
}

/// Pre-scans a `.slangp` preset (following `#reference` chains) and its referenced `.slang`
/// shaders for cyclic/deep `#include` graphs, exponential expansion, excessive `OriginalHistory`
/// indices, and non-regular/oversized files so malformed presets return `Err` cleanly.
#[cfg(any(feature = "presets", test))]
pub(crate) fn check_preset_includes(
    preset_path: &Path,
    cancelled: &AtomicBool,
) -> Result<(), String> {
    let mut preset_stack = Vec::new();
    let mut scanned_presets = rustc_hash::FxHashSet::default();
    let mut shader_stats = rustc_hash::FxHashMap::default();
    scan_preset_file(
        preset_path,
        &mut preset_stack,
        &mut scanned_presets,
        &mut shader_stats,
        cancelled,
    )
}

#[cfg(any(feature = "presets", test))]
fn scan_preset_file(
    preset_path: &Path,
    preset_stack: &mut Vec<PathBuf>,
    scanned_presets: &mut rustc_hash::FxHashSet<PathBuf>,
    shader_stats: &mut rustc_hash::FxHashMap<PathBuf, (usize, usize)>,
    cancelled: &AtomicBool,
) -> Result<(), String> {
    if cancelled.load(Ordering::Acquire) {
        return Err("cancelled".to_owned());
    }
    let key = canonical_or_normalized(preset_path);
    if preset_stack.contains(&key) {
        return Err(format!(
            "cyclic preset reference: {}",
            preset_path.display()
        ));
    }
    if preset_stack.len() >= MAX_INCLUDE_DEPTH {
        return Err(format!(
            "preset reference depth exceeds {MAX_INCLUDE_DEPTH}: {}",
            preset_path.display()
        ));
    }
    if scanned_presets.contains(&key) {
        return Ok(());
    }
    let text = read_text_file_capped(preset_path, MAX_PRESET_FILE_BYTES)?
        .ok_or_else(|| format!("{}: file not found", preset_path.display()))?;
    let statements =
        parse_preset_statements(&text).map_err(|e| format!("{}: {e}", preset_path.display()))?;
    preset_stack.push(key.clone());
    let base_dir = key
        .parent()
        .or_else(|| preset_path.parent())
        .unwrap_or_else(|| Path::new("."));
    for stmt in statements {
        if cancelled.load(Ordering::Acquire) {
            return Err("cancelled".to_owned());
        }
        match stmt {
            PresetStmt::Reference(rel) => {
                let ref_path = base_dir.join(rel);
                // Librashader expands `$...$` preset path wildcards (e.g. `$PRESET$`,
                // `$PRESET_DIR$`) before loading; skip preflight missing-file errors for wildcard
                // references that do not exist literally so valid wildcard presets are not rejected.
                if rel.contains('$') && !ref_path.exists() {
                    continue;
                }
                scan_preset_file(
                    &ref_path,
                    preset_stack,
                    scanned_presets,
                    shader_stats,
                    cancelled,
                )?;
            }
            PresetStmt::Shader(rel) => {
                let shader_path = base_dir.join(rel);
                let mut stack = Vec::new();
                scan_shader_includes(&shader_path, &mut stack, shader_stats, cancelled)?;
            }
        }
    }
    preset_stack.pop();
    scanned_presets.insert(key);
    Ok(())
}

#[cfg(any(feature = "presets", test))]
#[derive(Debug, PartialEq, Eq)]
enum PresetStmt<'a> {
    Reference(&'a str),
    Shader(&'a str),
}

/// Mirrors pinned `librashader-presets` 0.12.1's `optional_quotes` / `extract_from_quotes`: if
/// `s` starts with `"` and contains only optional extra `"` and whitespace after the closing `"`
/// (or an unbalanced opening `"` to end of slice), returns the inner substring; otherwise `s`.
#[cfg(any(feature = "presets", test))]
fn librashader_optional_quotes(s: &str) -> &str {
    let Some(rest) = s.strip_prefix('"') else {
        return s;
    };
    if let Some((between, after)) = rest.split_once('"') {
        if !between.is_empty() && after.trim_start_matches('"').trim().is_empty() {
            return between;
        }
        s
    } else if !rest.is_empty() {
        rest
    } else {
        s
    }
}

/// Parses a `key = value` value exactly as pinned `librashader-presets` 0.12.1's `parse_key_value`
/// does: `optional_quotes`, then truncate at `//`, then truncate at `#`, then `optional_quotes`.
#[cfg(any(feature = "presets", test))]
fn librashader_clean_value(raw: &str) -> &str {
    let v = librashader_optional_quotes(raw);
    let v = v.split("//").next().unwrap_or(v);
    let v = v.split('#').next().unwrap_or(v);
    librashader_optional_quotes(v).trim()
}

#[cfg(any(feature = "presets", test))]
fn is_preset_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

/// Lexes `#reference` directives and `shaderN = ...` assignments from a `.slangp` preset using
/// pinned `librashader-presets` 0.12.1's exact token rules: `/* ... */` block comments (erroring
/// on unterminated blocks) and `//`/`#` comments at token boundaries, `nom::multispace` (` `,
/// `\t`, `\r`, `\n`) around `=` and after `#reference`, and `librashader_clean_value` on values.
#[cfg(any(feature = "presets", test))]
fn parse_preset_statements(text: &str) -> Result<Vec<PresetStmt<'_>>, String> {
    let text = text.trim_end();
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && is_preset_ws(bytes[i]) {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if let Some(rest) = text[i..].strip_prefix("#reference")
            && rest.as_bytes().first().copied().is_some_and(is_preset_ws)
        {
            i += "#reference".len();
            while i < bytes.len() && is_preset_ws(bytes[i]) {
                i += 1;
            }
            let line_end = text[i..]
                .find(['\r', '\n'])
                .map_or(bytes.len(), |off| i + off);
            if let Some(rel) = extract_reference_path(&text[i..line_end]) {
                out.push(PresetStmt::Reference(rel));
            }
            i = line_end;
            continue;
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            let Some(end) = text[i..].find("*/") else {
                return Err("unterminated block comment in preset".to_owned());
            };
            i += end + 2;
            continue;
        }
        if bytes[i] == b'#' || (bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/')) {
            i = text[i..].find('\n').map_or(bytes.len(), |off| i + off);
            continue;
        }
        let Some(eq_off) = text[i..].find('=') else {
            break;
        };
        let key = text[i..i + eq_off].trim();
        i += eq_off + 1;
        while i < bytes.len() && is_preset_ws(bytes[i]) {
            i += 1;
        }
        let line_end = text[i..]
            .find(['\r', '\n'])
            .map_or(bytes.len(), |off| i + off);
        let raw_val = &text[i..line_end];
        i = line_end;
        let is_shader_key = key
            .strip_prefix("shader")
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()));
        if !is_shader_key {
            continue;
        }
        let rel = librashader_clean_value(raw_val);
        if !rel.is_empty() {
            out.push(PresetStmt::Shader(rel));
        }
    }
    Ok(out)
}

/// Extracts the target path from a `#reference <path>` directive, matching `librashader-presets`:
/// quoted paths strip surrounding (or unbalanced) `"`, while unquoted paths keep the full trimmed
/// rest of the line including spaces.
#[cfg(any(feature = "presets", test))]
fn extract_reference_path(rest: &str) -> Option<&str> {
    let rest = rest.trim();
    if let Some(after_quote) = rest.strip_prefix('"') {
        after_quote.split('"').next().filter(|s| !s.is_empty())
    } else if !rest.is_empty() {
        Some(rest)
    } else {
        None
    }
}

#[cfg(any(feature = "presets", test))]
fn canonical_or_normalized(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(any(feature = "presets", test))]
fn extract_path_token(rest: &str) -> Option<&str> {
    let rest = rest.trim_start();
    if let Some(after_quote) = rest.strip_prefix('"') {
        after_quote.split('"').next().filter(|s| !s.is_empty())
    } else if let Some(after_angle) = rest.strip_prefix('<') {
        after_angle.split('>').next().filter(|s| !s.is_empty())
    } else {
        rest.split_whitespace().next().filter(|s| !s.is_empty())
    }
}

#[cfg(any(feature = "presets", test))]
fn extract_include_target(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    let rest = if let Some(r) = trimmed.strip_prefix("#include") {
        r
    } else {
        trimmed
            .strip_prefix("#pragma")
            .and_then(|s| s.trim_start().strip_prefix("include_optional"))?
    };
    extract_path_token(rest)
}

#[cfg(any(feature = "presets", test))]
fn scan_shader_includes(
    path: &Path,
    stack: &mut Vec<PathBuf>,
    stats: &mut rustc_hash::FxHashMap<PathBuf, (usize, usize)>,
    cancelled: &AtomicBool,
) -> Result<(usize, usize), String> {
    if cancelled.load(Ordering::Acquire) {
        return Err("cancelled".to_owned());
    }
    let key = canonical_or_normalized(path);
    if stack.contains(&key) {
        return Err(format!("cyclic shader include: {}", path.display()));
    }
    if stack.len() >= MAX_INCLUDE_DEPTH {
        return Err(format!(
            "shader include depth exceeds {MAX_INCLUDE_DEPTH}: {}",
            path.display()
        ));
    }
    if let Some(&(subtree_height, expanded_bytes)) = stats.get(&key) {
        if stack.len() + subtree_height > MAX_INCLUDE_DEPTH {
            return Err(format!(
                "shader include depth exceeds {MAX_INCLUDE_DEPTH}: {}",
                path.display()
            ));
        }
        return Ok((subtree_height, expanded_bytes));
    }
    let Some(text) = read_text_file_capped(path, MAX_PRESET_FILE_BYTES)? else {
        // Missing files are reported by librashader with its own diagnostics (and optional
        // includes may legitimately not exist).
        return Ok((1, 0));
    };
    check_history_indices(&text, path)?;
    stack.push(key.clone());
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let mut max_child = 0usize;
    let mut total_bytes = text.len();
    for line in text.lines() {
        if let Some(target) = extract_include_target(line) {
            let next = dir.join(target);
            let (child_h, child_bytes) = scan_shader_includes(&next, stack, stats, cancelled)?;
            max_child = max_child.max(child_h);
            total_bytes = total_bytes.saturating_add(child_bytes);
            if total_bytes > MAX_EXPANDED_BYTES {
                return Err(format!(
                    "shader include expansion exceeds {} MiB: {}",
                    MAX_EXPANDED_BYTES / (1024 * 1024),
                    path.display()
                ));
            }
        }
    }
    stack.pop();
    let result = (1 + max_child, total_bytes);
    stats.insert(key, result);
    Ok(result)
}

#[cfg(feature = "presets")]
mod chain {
    use super::*;
    use librashader_common::{Size, Viewport};
    use librashader_runtime_wgpu::{FilterChainWgpu, WgpuOutputView, options};

    type Loaded = Result<FilterChainWgpu, String>;

    /// The preset asked for, loading or loaded.
    #[derive(Default)]
    pub struct Preset {
        source: Option<Source>,
        /// Since when it's been loading.
        since: Option<Instant>,
        loading: Option<(std::thread::JoinHandle<Loaded>, Arc<AtomicBool>)>,
        /// Abandoned loader threads retained until finished or `Drop` so none outlives `Device`.
        abandoned: Vec<std::thread::JoinHandle<Loaded>>,
        chain: Option<FilterChainWgpu>,
        failed: Option<String>,
        /// The frames it has drawn (a preset's `FrameCount`).
        frames: usize,
    }

    impl Drop for Preset {
        /// Joins every preset loader thread so none drops the last `wgpu::Device` reference during
        /// process exit.
        fn drop(&mut self) {
            if let Some((handle, cancel)) = self.loading.take() {
                cancel.store(true, Ordering::Release);
                let _ = handle.join();
            }
            for handle in self.abandoned.drain(..) {
                let _ = handle.join();
            }
        }
    }

    /// `e`'s message and its causes, on one line.
    fn message(e: &dyn std::error::Error) -> String {
        let mut text = e.to_string();
        let mut source = e.source();
        while let Some(s) = source {
            let t = s.to_string();
            if !text.contains(&t) {
                text += &format!(": {t}");
            }
            source = s.source();
        }
        text
    }

    /// Parses image header dimensions for formats `librashader-pack` accepts (PNG, JPEG, BMP,
    /// TGA) without decoding pixel data so decompression bombs are rejected before allocation.
    pub(super) fn probe_image_dimensions(path: &Path) -> Option<(u32, u32)> {
        use std::io::{BufReader, Read, Seek, SeekFrom};
        if !std::fs::metadata(path).ok()?.is_file() {
            return None;
        }
        let file = std::fs::File::open(path).ok()?;
        if !file.metadata().ok()?.is_file() {
            return None;
        }
        let mut reader = BufReader::new(file);
        let mut head = [0u8; 32];
        let mut n = 0;
        while n < head.len() {
            match reader.read(&mut head[n..]) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return None,
            }
        }
        if n >= 24 && &head[..8] == b"\x89PNG\r\n\x1a\n" {
            let w = u32::from_be_bytes([head[16], head[17], head[18], head[19]]);
            let h = u32::from_be_bytes([head[20], head[21], head[22], head[23]]);
            return (w > 0 && h > 0).then_some((w, h));
        }
        if n >= 26 && &head[..2] == b"BM" {
            let dib_size = u32::from_le_bytes([head[14], head[15], head[16], head[17]]);
            let (w, h) = if dib_size == 12 {
                (
                    u32::from(u16::from_le_bytes([head[18], head[19]])),
                    u32::from(u16::from_le_bytes([head[20], head[21]])),
                )
            } else {
                (
                    i32::from_le_bytes([head[18], head[19], head[20], head[21]]).unsigned_abs(),
                    i32::from_le_bytes([head[22], head[23], head[24], head[25]]).unsigned_abs(),
                )
            };
            return (w > 0 && h > 0).then_some((w, h));
        }
        if n >= 2 && head[0] == 0xFF && head[1] == 0xD8 {
            // Walk JPEG marker segments via buffered reads and relative seeks so arbitrarily large
            // EXIF/ICC APP segments before the Start Of Frame (SOF) never defeat dimension
            // accounting or incur one syscall per fill byte.
            const MAX_JPEG_SEGMENTS: usize = 4096;
            const MAX_MARKER_FILL_BYTES: usize = 64 * 1024;
            reader.seek(SeekFrom::Start(2)).ok()?;
            let mut fill_budget = MAX_MARKER_FILL_BYTES;
            for _ in 0..MAX_JPEG_SEGMENTS {
                let mut b = [0u8; 1];
                // Advance to next 0xFF marker prefix.
                loop {
                    reader.read_exact(&mut b).ok()?;
                    if b[0] == 0xFF {
                        break;
                    }
                    fill_budget = fill_budget.checked_sub(1)?;
                }
                // Consume any 0xFF fill bytes.
                let marker = loop {
                    reader.read_exact(&mut b).ok()?;
                    if b[0] != 0xFF {
                        break b[0];
                    }
                    fill_budget = fill_budget.checked_sub(1)?;
                };
                if marker == 0x00 {
                    continue;
                }
                if matches!(marker, 0xD8 | 0x01 | 0xD0..=0xD7) {
                    continue;
                }
                if marker == 0xD9 || marker == 0xDA {
                    // EOI or Start Of Scan reached without seeing SOF.
                    return None;
                }
                let mut len_bytes = [0u8; 2];
                reader.read_exact(&mut len_bytes).ok()?;
                let seg_len = usize::from(u16::from_be_bytes(len_bytes));
                if seg_len < 2 {
                    return None;
                }
                if matches!(
                    marker,
                    0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
                ) {
                    if seg_len < 7 {
                        return None;
                    }
                    let mut sof = [0u8; 5];
                    reader.read_exact(&mut sof).ok()?;
                    let h = u32::from(u16::from_be_bytes([sof[1], sof[2]]));
                    let w = u32::from(u16::from_be_bytes([sof[3], sof[4]]));
                    return (w > 0 && h > 0).then_some((w, h));
                }
                reader.seek_relative((seg_len - 2) as i64).ok()?;
            }
            return None;
        }
        if n >= 18
            && path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("tga"))
        {
            let w = u32::from(u16::from_le_bytes([head[12], head[13]]));
            let h = u32::from(u16::from_le_bytes([head[14], head[15]]));
            return (w > 0 && h > 0).then_some((w, h));
        }
        None
    }

    pub(super) fn check_lut_dimensions(
        path: &Path,
        max_dim: u32,
        max_lut_pixels: u64,
        max_total_lut_pixels: u64,
        total_lut_pixels: &mut u64,
    ) -> Result<(), String> {
        let Some((w, h)) = probe_image_dimensions(path) else {
            return Err(format!(
                "unsupported or unreadable preset LUT image: {}",
                path.display()
            ));
        };
        let pixels = u64::from(w).saturating_mul(u64::from(h));
        if w > max_dim || h > max_dim || pixels > max_lut_pixels {
            return Err(format!(
                "preset LUT dimensions {w}x{h} exceed limit: {}",
                path.display()
            ));
        }
        *total_lut_pixels = total_lut_pixels.saturating_add(pixels);
        if *total_lut_pixels > max_total_lut_pixels {
            return Err(format!(
                "preset total LUT pixels {} exceed limit {max_total_lut_pixels}: {}",
                *total_lut_pixels,
                path.display()
            ));
        }
        Ok(())
    }

    /// The preset `source` compiled into a filter chain on `device` (a built-in one unpacked
    /// first), any GPU error it caused caught. A panic in the compilers is caught as a failure
    /// too.
    fn load(
        source: &Source,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        cancelled: &AtomicBool,
    ) -> Loaded {
        if cancelled.load(Ordering::Acquire) {
            return Err("cancelled".to_owned());
        }
        let path = match source {
            Source::File(path) => path.clone(),
            Source::Royale(dir) => crate::royale::unpack(dir)
                .map_err(|e| format!("its files couldn't be written in {}: {e}", dir.display()))?,
        };
        let path = path.as_path();
        check_preset_includes(path, cancelled)?;
        if cancelled.load(Ordering::Acquire) {
            return Err("cancelled".to_owned());
        }
        // Parse the preset file and its `#reference` chain on the CPU before acquiring the GPU
        // error-scope mutex so ready filters do not stall behind disk/parse work.
        let parsed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            librashader_presets::ShaderPreset::try_parse(
                path,
                librashader_presets::ShaderFeatures::NONE,
            )
            .map_err(|e| message(&e))
        }))
        .map_err(|_| "the shader compiler stopped".to_owned())??;
        if cancelled.load(Ordering::Acquire) {
            return Err("cancelled".to_owned());
        }
        // Preflight every shader pass and LUT texture path, then load/preprocess all files and
        // decode LUT images into an in-memory `ShaderPresetPack` BEFORE acquiring `ERROR_SCOPE` so
        // slow storage, non-regular files, and image decoding never run under the global GPU
        // error-scope mutex.
        const MAX_ASSET_BYTES: u64 = 64 * 1024 * 1024;
        const MAX_LUT_PIXELS: u64 = 16 * 1024 * 1024;
        const MAX_TOTAL_LUT_PIXELS: u64 = 32 * 1024 * 1024;
        let max_dim = device.limits().max_texture_dimension_2d;
        for asset in parsed
            .passes
            .iter()
            .map(|p| &p.path)
            .chain(parsed.textures.iter().map(|t| &t.path))
        {
            if cancelled.load(Ordering::Acquire) {
                return Err("cancelled".to_owned());
            }
            let meta = std::fs::metadata(asset).map_err(|e| format!("{}: {e}", asset.display()))?;
            if !meta.is_file() {
                return Err(format!("not a regular file: {}", asset.display()));
            }
            if meta.len() > MAX_ASSET_BYTES {
                return Err(format!(
                    "preset asset exceeds {} MiB: {}",
                    MAX_ASSET_BYTES / (1024 * 1024),
                    asset.display()
                ));
            }
        }
        let mut total_lut_pixels = 0u64;
        for tex in &parsed.textures {
            if cancelled.load(Ordering::Acquire) {
                return Err("cancelled".to_owned());
            }
            check_lut_dimensions(
                &tex.path,
                max_dim,
                MAX_LUT_PIXELS,
                MAX_TOTAL_LUT_PIXELS,
                &mut total_lut_pixels,
            )?;
        }
        let pack = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            librashader_pack::ShaderPresetPack::load_from_preset::<
                librashader_runtime_wgpu::error::FilterChainError,
            >(parsed)
            .map_err(|e| message(&e))
        }))
        .map_err(|_| "the shader compiler stopped".to_owned())??;
        // Guard GPU uploads by re-checking decoded RGBA LUT pixel counts before touching wgpu
        // (preflight above already rejects oversized headers before decoding, and `ERROR_SCOPE`
        // below captures any wgpu dimension validation errors).
        let mut decoded_total_pixels = 0u64;
        for tex in &pack.textures {
            let pixels = (tex.data.as_ref().len() / 4) as u64;
            if pixels > MAX_LUT_PIXELS {
                return Err(format!(
                    "decoded preset LUT {} exceeds pixel limit ({pixels} > {MAX_LUT_PIXELS})",
                    tex.meta.name
                ));
            }
            decoded_total_pixels = decoded_total_pixels.saturating_add(pixels);
            if decoded_total_pixels > MAX_TOTAL_LUT_PIXELS {
                return Err(format!(
                    "decoded preset total LUT pixels {decoded_total_pixels} exceed limit {MAX_TOTAL_LUT_PIXELS}"
                ));
            }
        }
        if cancelled.load(Ordering::Acquire) {
            return Err("cancelled".to_owned());
        }
        let _scope_guard = ERROR_SCOPE.lock().unwrap_or_else(|e| e.into_inner());
        if cancelled.load(Ordering::Acquire) {
            return Err("cancelled".to_owned());
        }
        // `wgpu` error scopes are thread-local while `librashader-runtime-wgpu`'s `init_passes`
        // and texture loader use Rayon's `into_par_iter()`. Running inside a dedicated 1-thread
        // Rayon pool keeps every GPU resource allocation on the single scoped thread so Validation
        // and OutOfMemory errors are captured instead of hitting the uncaptured-error handler.
        static SCOPED_POOL: std::sync::OnceLock<Option<rayon::ThreadPool>> =
            std::sync::OnceLock::new();
        let pool = SCOPED_POOL.get_or_init(|| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(1)
                .thread_name(|_| "preset-wgpu".to_owned())
                .build()
                .ok()
        });
        let run_scoped = || {
            let val_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
            let oom_scope = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
            let options = options::FilterChainOptionsWgpu {
                force_no_mipmaps: false,
                enable_cache: false,
                adapter_info: None,
            };
            let mut cmd = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("librashader load cmd"),
            });
            let chain = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                FilterChainWgpu::load_from_pack_deferred(
                    pack,
                    device,
                    queue,
                    &mut cmd,
                    Some(&options),
                )
                .map_err(|e| message(&e))
            }));
            let chain = match chain {
                Ok(Ok(chain)) => {
                    if cancelled.load(Ordering::Acquire) {
                        Ok(Err("cancelled".to_owned()))
                    } else {
                        let submission = {
                            let _g = crate::lost::guard(crate::lost::Op::QueueSubmit);
                            queue.submit([cmd.finish()])
                        };
                        let deadline = Instant::now() + std::time::Duration::from_secs(30);
                        let mut waited = Ok(());
                        loop {
                            if cancelled.load(Ordering::Acquire) {
                                waited = Err("cancelled".to_owned());
                                break;
                            }
                            if Instant::now() >= deadline {
                                waited = Err("timed out initializing preset on the GPU".to_owned());
                                break;
                            }
                            let polled = {
                                let _g = crate::lost::guard(crate::lost::Op::DevicePoll);
                                crate::lost::poll(
                                    device,
                                    wgpu::PollType::Wait {
                                        submission_index: Some(submission.clone()),
                                        timeout: Some(std::time::Duration::from_secs(1)),
                                    },
                                )
                            };
                            match polled {
                                Ok(_) => break,
                                Err(crate::lost::Failed::Poll(wgpu::PollError::Timeout)) => {
                                    continue;
                                }
                                Err(crate::lost::Failed::Lost) => {
                                    waited = Err("the GPU device was lost".to_owned());
                                    break;
                                }
                                Err(crate::lost::Failed::Poll(e)) => {
                                    waited = Err(message(&e));
                                    break;
                                }
                            }
                        }
                        Ok(waited.map(|()| chain))
                    }
                }
                other => other,
            };
            let oom_err = pollster::block_on(oom_scope.pop());
            let val_err = pollster::block_on(val_scope.pop());
            (chain, val_err.or(oom_err))
        };
        let (chain, scope_err) = match pool {
            Some(p) => p.install(run_scoped),
            None => run_scoped(),
        };
        drop(_scope_guard);
        match (chain, scope_err) {
            (_, Some(e)) => Err(message(&e)),
            (Ok(Ok(chain)), None) => Ok(chain),
            (Ok(Err(e)), None) => Err(e),
            (Err(_), None) => Err("the shader compiler stopped".to_owned()),
        }
    }

    impl Preset {
        /// Joins and removes any abandoned loader threads that have finished.
        fn prune_abandoned(&mut self) {
            let mut i = 0;
            while i < self.abandoned.len() {
                if self.abandoned[i].is_finished() {
                    let _ = self.abandoned.swap_remove(i).join();
                } else {
                    i += 1;
                }
            }
        }

        /// Returns true when the currently tracked preset source matches `screen` without
        /// allocating a `PathBuf`.
        pub(crate) fn matches_screen(&self, screen: &crate::post::Screen) -> bool {
            match (&self.source, screen) {
                (None, crate::post::Screen::None | crate::post::Screen::Crt) => true,
                (Some(Source::File(a)), crate::post::Screen::Preset(b)) => a == b,
                (Some(Source::Royale(a)), crate::post::Screen::Royale(b)) => a == b,
                _ => false,
            }
        }

        /// Asks for the preset `source` (none: off). A preset not asked for before starts
        /// loading.
        pub fn want(
            &mut self,
            source: Option<&Source>,
            device: &wgpu::Device,
            queue: &wgpu::Queue,
        ) {
            self.prune_abandoned();
            if self.source.as_ref() == source {
                return;
            }
            self.source = source.cloned();
            self.since = source.map(|_| Instant::now());
            self.chain = None;
            self.failed = None;
            self.frames = 0;
            if let Some((old, cancel)) = self.loading.take() {
                cancel.store(true, Ordering::Release);
                if old.is_finished() {
                    let _ = old.join();
                } else {
                    self.abandoned.push(old);
                }
            }
            self.loading = source.map(|source| {
                let (source, device, queue) = (source.clone(), device.clone(), queue.clone());
                let cancel = Arc::new(AtomicBool::new(false));
                let thread_cancel = cancel.clone();
                #[cfg(test)]
                ACTIVE_LOADERS.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                let handle = std::thread::Builder::new()
                    .name("preset".into())
                    .stack_size(16 << 20)
                    .spawn(move || {
                        #[cfg(test)]
                        struct ActiveGuard;
                        #[cfg(test)]
                        impl Drop for ActiveGuard {
                            fn drop(&mut self) {
                                ACTIVE_LOADERS.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
                            }
                        }
                        #[cfg(test)]
                        let _active = ActiveGuard;
                        load(&source, &device, &queue, &thread_cancel)
                    })
                    .expect("a thread to load the preset");
                (handle, cancel)
            });
            // On GL the drawing thread waits for it here: a compile holds GL's one context lock,
            // which a thread drawing meanwhile would give up on after a second
            // (`crate::needs::serial`).
            if crate::needs::serial(device) {
                self.poll(true);
            }
        }

        /// Takes a finished load's chain or failure.
        fn poll(&mut self, wait: bool) {
            self.prune_abandoned();
            if let Some((handle, _)) = self.loading.take_if(|(h, _)| wait || h.is_finished()) {
                match handle.join() {
                    Ok(Ok(chain)) => self.chain = Some(chain),
                    Ok(Err(e)) => self.failed = Some(e),
                    Err(_) => self.failed = Some("the shader compiler stopped".to_owned()),
                }
                if let (Some(source), Some(e)) = (&self.source, &self.failed) {
                    eprintln!(
                        "the preset {} couldn't be loaded: {e}",
                        source.path().display()
                    );
                }
            }
        }

        /// Since when the preset asked for has been loading, while it is.
        pub fn loading_since(&mut self) -> Option<Instant> {
            self.poll(false);
            (self.source.is_some() && self.chain.is_none() && self.failed.is_none())
                .then_some(self.since)
                .flatten()
        }

        /// Snapshot of the current preset state and loading start time without polling the
        /// background loader, so callers inspecting state right after drawing observe the exact
        /// state that was rendered instead of racing a worker that finished mid-frame.
        pub fn status_now(&self) -> (State, Option<Instant>) {
            let state = match (&self.source, &self.chain, &self.failed) {
                (None, _, _) => State::Off,
                (_, _, Some(e)) => State::Failed(e.clone()),
                (_, Some(_), _) => State::Ready,
                _ => State::Loading,
            };
            let loading_since =
                (self.source.is_some() && self.chain.is_none() && self.failed.is_none())
                    .then_some(self.since)
                    .flatten();
            (state, loading_since)
        }

        /// Waits for the preset to load, if it's loading.
        pub fn wait(&mut self) {
            self.poll(true);
        }

        /// Polls a finished load without blocking.
        pub(crate) fn poll_now(&mut self) {
            self.poll(false);
        }

        /// Whether a compiled filter chain is currently loaded and ready to draw.
        pub(crate) fn is_ready(&self) -> bool {
            self.chain.is_some()
        }

        pub fn state(&mut self) -> State {
            self.poll(false);
            match (&self.source, &self.chain, &self.failed) {
                (None, _, _) => State::Off,
                (_, _, Some(e)) => State::Failed(e.clone()),
                (_, Some(_), _) => State::Ready,
                _ => State::Loading,
            }
        }

        /// Encodes the loaded preset drawing `input` into all of `output` (`format`, `w` by
        /// `h`); false when none is loaded. The caller checks the GPU's errors around the
        /// submit and reports one with [`Preset::failed`].
        #[allow(clippy::too_many_arguments)]
        pub fn draw(
            &mut self,
            encoder: &mut wgpu::CommandEncoder,
            input: &wgpu::Texture,
            output: &wgpu::TextureView,
            format: wgpu::TextureFormat,
            w: u32,
            h: u32,
        ) -> bool {
            self.poll(false);
            let Some(chain) = &mut self.chain else {
                return false;
            };
            let viewport = Viewport {
                x: 0.0,
                y: 0.0,
                mvp: None,
                output: WgpuOutputView::new_from_raw(output, Size::new(w, h), format),
                size: Size::new(w, h),
            };
            let drawn = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                chain
                    .frame(input, &viewport, encoder, self.frames, None)
                    .map_err(|e| message(&e))
            }));
            match drawn {
                Ok(Ok(())) => {
                    self.frames += 1;
                    true
                }
                Ok(Err(e)) => {
                    self.failed(e);
                    false
                }
                Err(_) => {
                    self.failed("the preset stopped drawing".to_owned());
                    false
                }
            }
        }

        /// The preset failed drawing: dropped, and the failure reported.
        pub fn failed(&mut self, why: String) {
            if let Some(source) = &self.source {
                eprintln!("the preset {} failed: {why}", source.path().display());
            }
            self.chain = None;
            self.failed = Some(why);
        }
    }
}

#[cfg(not(feature = "presets"))]
mod chain {
    use super::*;

    /// This build loads no presets.
    #[derive(Default)]
    pub struct Preset {
        source: Option<Source>,
    }

    impl Preset {
        pub(crate) fn matches_screen(&self, screen: &crate::post::Screen) -> bool {
            match (&self.source, screen) {
                (None, crate::post::Screen::None | crate::post::Screen::Crt) => true,
                (Some(Source::File(a)), crate::post::Screen::Preset(b)) => a == b,
                (Some(Source::Royale(a)), crate::post::Screen::Royale(b)) => a == b,
                _ => false,
            }
        }

        pub fn want(&mut self, source: Option<&Source>, _: &wgpu::Device, _: &wgpu::Queue) {
            self.source = source.cloned();
        }

        pub fn wait(&mut self) {}

        pub fn loading_since(&mut self) -> Option<Instant> {
            None
        }

        pub fn status_now(&self) -> (State, Option<Instant>) {
            let state = match self.source {
                None => State::Off,
                Some(_) => State::Failed("this build of melee-hd has no presets".to_owned()),
            };
            (state, None)
        }

        pub(crate) fn poll_now(&mut self) {}

        pub(crate) fn is_ready(&self) -> bool {
            false
        }

        pub fn state(&mut self) -> State {
            match self.source {
                None => State::Off,
                Some(_) => State::Failed("this build of melee-hd has no presets".to_owned()),
            }
        }

        pub fn draw(
            &mut self,
            _: &mut wgpu::CommandEncoder,
            _: &wgpu::Texture,
            _: &wgpu::TextureView,
            _: wgpu::TextureFormat,
            _: u32,
            _: u32,
        ) -> bool {
            false
        }

        pub fn failed(&mut self, _: String) {}
    }
}

pub use chain::Preset;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cyclic_and_deep_shader_includes_are_rejected_without_stack_overflow() {
        let dir = std::env::temp_dir().join(format!("melee_preset_cycle_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.slang");
        let b = dir.join("b.slang");
        let p = dir.join("cycle.slangp");
        std::fs::write(&a, "#version 450\n#include \"b.slang\"\n").unwrap();
        std::fs::write(&b, "#pragma include_optional \"a.slang\"\n").unwrap();
        std::fs::write(&p, "shaders = 1\nshader0 = a.slang\n").unwrap();
        let cancelled = AtomicBool::new(false);
        let err = check_preset_includes(&p, &cancelled).expect_err("cyclic include must fail");
        assert!(err.contains("cyclic shader include"), "{err}");

        // Inherited `#reference` preset pointing to a bare-path include cycle must also fail.
        let bare_a = dir.join("bare_a.slang");
        let bare_b = dir.join("bare_b.slang");
        let base_p = dir.join("base.slangp");
        let child_p = dir.join("child.slangp");
        std::fs::write(&bare_a, "#include bare_b.slang\n").unwrap();
        std::fs::write(&bare_b, "#include bare_a.slang\n").unwrap();
        std::fs::write(&base_p, "shaders = 1\nshader0 = bare_a.slang\n").unwrap();
        std::fs::write(&child_p, "#reference \"base.slangp\"\n").unwrap();
        let err = check_preset_includes(&child_p, &cancelled)
            .expect_err("inherited bare cycle must fail");
        assert!(err.contains("cyclic shader include"), "{err}");

        // Shared subtree first visited at shallow depth must still reject a deeper path > MAX_INCLUDE_DEPTH.
        // Build a 20-node chain shared_0 -> ... -> shared_19 (height 20), plus a 15-node prefix
        // deep_0 -> ... -> deep_14 -> shared_0 (total depth 35 > 32).
        for i in 0..20 {
            let content = if i + 1 < 20 {
                format!("#include \"shared_{}.slang\"\n", i + 1)
            } else {
                String::from("// leaf\n")
            };
            std::fs::write(dir.join(format!("shared_{i}.slang")), content).unwrap();
        }
        for i in 0..15 {
            let next = if i + 1 < 15 {
                format!("deep_{}.slang", i + 1)
            } else {
                "shared_0.slang".to_owned()
            };
            std::fs::write(
                dir.join(format!("deep_{i}.slang")),
                format!("#include \"{next}\"\n"),
            )
            .unwrap();
        }
        let shared_p = dir.join("shared_depth.slangp");
        std::fs::write(
            &shared_p,
            "shaders = 2\nshader0 = shared_0.slang\nshader1 = deep_0.slang\n",
        )
        .unwrap();
        let err = check_preset_includes(&shared_p, &cancelled)
            .expect_err("shared subtree reached past MAX_INCLUDE_DEPTH must fail");
        assert!(err.contains("exceeds"), "{err}");

        // Exponential `#reference` diamond DAG must complete in linear time (memoized presets).
        for i in 0..25 {
            let body = if i + 1 < 25 {
                format!(
                    "#reference \"dag_{}.slangp\"\n#reference \"dag_{}.slangp\"\n",
                    i + 1,
                    i + 1
                )
            } else {
                String::from("shaders = 0\n")
            };
            std::fs::write(dir.join(format!("dag_{i}.slangp")), body).unwrap();
        }
        check_preset_includes(&dir.join("dag_0.slangp"), &cancelled)
            .expect("memoized diamond preset references must finish quickly");

        // Non-UTF-8 (Windows-1252) shader with cyclic include must still be caught.
        let latin_a = dir.join("latin_a.slang");
        let latin_b = dir.join("latin_b.slang");
        std::fs::write(&latin_a, b"// caf\xe9\n#include \"latin_b.slang\"\n").unwrap();
        std::fs::write(&latin_b, b"// na\xefve\n#include \"latin_a.slang\"\n").unwrap();
        let latin_p = dir.join("latin.slangp");
        std::fs::write(&latin_p, "shaders = 1\nshader0 = latin_a.slang\n").unwrap();
        let err = check_preset_includes(&latin_p, &cancelled)
            .expect_err("Windows-1252 cyclic include must fail");
        assert!(err.contains("cyclic shader include"), "{err}");

        // Acyclic exponential `#include` DAG must be rejected by MAX_EXPANDED_BYTES.
        let payload = "x".repeat(4096);
        std::fs::write(dir.join("exp_14.slang"), format!("// {payload}\n")).unwrap();
        for i in (0..14).rev() {
            let next = i + 1;
            std::fs::write(
                dir.join(format!("exp_{i}.slang")),
                format!("#include \"exp_{next}.slang\"\n#include \"exp_{next}.slang\"\n"),
            )
            .unwrap();
        }
        let exp_p = dir.join("exp.slangp");
        std::fs::write(&exp_p, "shaders = 1\nshader0 = exp_0.slang\n").unwrap();
        let err = check_preset_includes(&exp_p, &cancelled)
            .expect_err("exponential acyclic include expansion must fail");
        assert!(err.contains("expansion exceeds"), "{err}");

        // Excessive `OriginalHistory` index must be rejected before librashader host allocation.
        let hist_s = dir.join("hist.slang");
        std::fs::write(&hist_s, "uniform sampler2D OriginalHistory999999;\n").unwrap();
        let hist_p = dir.join("hist.slangp");
        std::fs::write(&hist_p, "shaders = 1\nshader0 = hist.slang\n").unwrap();
        let err = check_preset_includes(&hist_p, &cancelled)
            .expect_err("excessive OriginalHistory index must fail");
        assert!(err.contains("OriginalHistory999999"), "{err}");

        // Excessive `OriginalHistory` mentioned only in GLSL comments must NOT be rejected.
        let comment_s = dir.join("comment.slang");
        std::fs::write(
            &comment_s,
            "// OriginalHistory999\n/* OriginalHistorySize1000 */\nuniform sampler2D OriginalHistory2;\n",
        )
        .unwrap();
        let comment_p = dir.join("comment.slangp");
        std::fs::write(&comment_p, "shaders = 1\nshader0 = comment.slang\n").unwrap();
        check_preset_includes(&comment_p, &cancelled)
            .expect("commented OriginalHistory must not reject valid shader");

        // Wildcard `#reference` paths (expanded by librashader) must not fail preflight as missing.
        let wild_p = dir.join("wild.slangp");
        std::fs::write(
            &wild_p,
            "#reference \"$PRESET_DIR$/base.slangp\"\nshaders = 0\n",
        )
        .unwrap();
        check_preset_includes(&wild_p, &cancelled)
            .expect("wildcard #reference must pass preflight");

        // Block-commented `#reference` must be ignored, and unquoted `#reference` with spaces must
        // resolve the full trimmed path matching `librashader-presets`.
        let spaced_dir = dir.join("my presets");
        std::fs::create_dir_all(&spaced_dir).unwrap();
        let spaced_base = spaced_dir.join("base preset.slangp");
        std::fs::write(&spaced_base, "shaders = 0\n").unwrap();
        let spaced_p = dir.join("spaced.slangp");
        std::fs::write(
            &spaced_p,
            "/*\n#reference \"missing_in_comment.slangp\"\n*/\n# /* not a block comment\n#reference my presets/base preset.slangp\n",
        )
        .unwrap();

        // Statement lexer must match pinned `librashader-presets` 0.12.1: preserve `/*` inside
        // unquoted shader values, allow multiline `=` and `#reference`, strip `#`/`//` in values
        // even after unquoting, and error on unterminated block comments.
        let stmts = parse_preset_statements(
            "/* ignored\nshader0 = fake.slang\n*/\n\
             #reference\n\"base.slangp\"\n\
             shader0 = passes/*mask.slang\n\
             shader1\n=\n\"shaders/ok.slang\" // trailing\n\
             shader2 = \"shaders/crt#2.slang\"\n",
        )
        .unwrap();
        assert_eq!(
            stmts,
            vec![
                PresetStmt::Reference("base.slangp"),
                PresetStmt::Shader("passes/*mask.slang"),
                PresetStmt::Shader("shaders/ok.slang"),
                PresetStmt::Shader("shaders/crt"),
            ]
        );
        assert!(
            parse_preset_statements("/* unclosed\nshader0 = a.slang\n").is_err(),
            "unterminated block comment must fail preflight"
        );
        check_preset_includes(&spaced_p, &cancelled)
            .expect("commented and unquoted spaced #reference must pass preflight");

        // Pre-set cancellation returns immediately.
        let stop = AtomicBool::new(true);
        let err = check_preset_includes(&dir.join("dag_0.slangp"), &stop)
            .expect_err("cancelled scan must fail");
        assert_eq!(err, "cancelled");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "presets")]
    #[test]
    fn lut_dimension_preflight_handles_large_jpeg_headers_aggregate_cap_and_unreadable_files() {
        let dir = std::env::temp_dir().join(format!("melee-hd-preset-lut-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let make_png = |name: &str, w: u32, h: u32| {
            let p = dir.join(name);
            let mut b = vec![0u8; 24];
            b[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
            b[16..20].copy_from_slice(&w.to_be_bytes());
            b[20..24].copy_from_slice(&h.to_be_bytes());
            std::fs::write(&p, b).unwrap();
            p
        };
        let make_jpeg_after_app2 = |name: &str, app2_count: usize, w: u16, h: u16| {
            let p = dir.join(name);
            let mut b = vec![0xFF, 0xD8];
            for _ in 0..app2_count {
                b.extend_from_slice(&[0xFF, 0xE2, 0x9C, 0x42]); // APP2, len = 40002 bytes
                b.resize(b.len() + 40_000, 0xAB);
            }
            b.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 0x08]);
            b.extend_from_slice(&h.to_be_bytes());
            b.extend_from_slice(&w.to_be_bytes());
            b.extend_from_slice(&[0x01, 0x01, 0x11, 0x00, 0xFF, 0xD9]);
            std::fs::write(&p, b).unwrap();
            p
        };

        // 1. Valid JPEG with >70 KiB of APP2 metadata before oversized SOF0 is caught and rejected.
        let huge_jpg = make_jpeg_after_app2("huge.jpg", 2, 65535, 65535);
        assert_eq!(
            chain::probe_image_dimensions(&huge_jpg),
            Some((65535, 65535))
        );
        let mut total = 0;
        let err = chain::check_lut_dimensions(
            &huge_jpg,
            8192,
            16 * 1024 * 1024,
            32 * 1024 * 1024,
            &mut total,
        )
        .unwrap_err();
        assert!(err.contains("dimensions 65535x65535 exceed limit"), "{err}");

        // 2. Valid JPEG with >70 KiB of APP2 metadata before small SOF0 passes cleanly.
        let small_jpg = make_jpeg_after_app2("small.jpg", 2, 64, 32);
        assert_eq!(chain::probe_image_dimensions(&small_jpg), Some((64, 32)));
        let mut total = 0;
        chain::check_lut_dimensions(
            &small_jpg,
            8192,
            16 * 1024 * 1024,
            32 * 1024 * 1024,
            &mut total,
        )
        .unwrap();
        assert_eq!(total, 64 * 32);

        // 3. Three 4096x4096 PNGs trip the 32M aggregate cap with a distinct error message.
        let png = make_png("lut.png", 4096, 4096);
        let mut total = 0;
        chain::check_lut_dimensions(&png, 8192, 16 * 1024 * 1024, 32 * 1024 * 1024, &mut total)
            .unwrap();
        chain::check_lut_dimensions(&png, 8192, 16 * 1024 * 1024, 32 * 1024 * 1024, &mut total)
            .unwrap();
        let err =
            chain::check_lut_dimensions(&png, 8192, 16 * 1024 * 1024, 32 * 1024 * 1024, &mut total)
                .unwrap_err();
        assert!(err.contains("total LUT pixels"), "{err}");

        // 4. Unreadable/unsupported LUT fails closed instead of skipping pixel accounting.
        let junk = dir.join("junk.bin");
        std::fs::write(&junk, b"not an image header at all").unwrap();
        let mut total = 0;
        let err = chain::check_lut_dimensions(
            &junk,
            8192,
            16 * 1024 * 1024,
            32 * 1024 * 1024,
            &mut total,
        )
        .unwrap_err();
        assert!(err.contains("unsupported or unreadable"), "{err}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
