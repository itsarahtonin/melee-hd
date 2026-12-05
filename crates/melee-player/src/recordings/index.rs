//! The Recordings tab's index (milestone 7's task 16): each replay's summary as read once, kept
//! in the cache folder by its path, size and time written, so a search or a sort that needs
//! every row reads a folder in full only once and afterwards only the files new or changed.
//!
//! A text file, `recordings-index.txt`: a first line naming the format and the build that
//! wrote it (another build's index is read anew, as its summaries may say other things), then
//! a line a replay, its fields separated by tabs (which the fields never hold: they're
//! replaced by spaces). Only summaries are kept, never a file that couldn't be read.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use super::Summary;

/// The index's file in the cache folder.
pub const FILE: &str = "recordings-index.txt";

/// The first line: the format's version and the build's.
fn header() -> String {
    format!("melee-hd recordings index 1 {}", env!("CARGO_PKG_VERSION"))
}

/// Separates a summary's names within their field.
const NAMES: char = '\u{1F}';

/// What says a file is the one indexed: its size and when it was last written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub size: u64,
    /// Nanoseconds since 1970.
    pub written: u128,
}

impl Key {
    pub fn new(size: u64, written: SystemTime) -> Option<Key> {
        let written = written.duration_since(UNIX_EPOCH).ok()?.as_nanos();
        Some(Key { size, written })
    }
}

/// The summaries kept, by path (`Arc<Path>` so saving snapshots does not clone up to 100k
/// `PathBuf`s on the UI thread).
#[derive(Default)]
pub struct Index {
    kept: HashMap<Arc<Path>, (Key, Arc<Summary>)>,
    /// Changed since it was read or last saved.
    pub dirty: bool,
}

/// Appends a field directly to `out`, replacing tabs, line breaks, and separators with spaces
/// without allocating a temporary `String`.
fn write_field(out: &mut String, s: &str) {
    if !s.contains(['\t', '\n', '\r', NAMES]) {
        out.push_str(s);
        return;
    }
    for c in s.chars() {
        out.push(if matches!(c, '\t' | '\n' | '\r' | NAMES) {
            ' '
        } else {
            c
        });
    }
}

impl Index {
    /// The index from its file's text; empty when it's another format's or another build's.
    pub fn parse(text: &str) -> Index {
        let mut lines = text.lines();
        let mut index = Index::default();
        if lines.next() != Some(header().as_str()) {
            return index;
        }
        for line in lines {
            let mut cols = line.split('\t');
            let (
                Some(path),
                Some(size),
                Some(written),
                Some(players),
                Some(stage),
                Some(last),
                Some(refused),
                Some(names),
                None,
            ) = (
                cols.next(),
                cols.next(),
                cols.next(),
                cols.next(),
                cols.next(),
                cols.next(),
                cols.next(),
                cols.next(),
                cols.next(),
            )
            else {
                continue;
            };
            let (Ok(size), Ok(written)) = (size.parse(), written.parse()) else {
                continue;
            };
            let last_frame = match last {
                "" => None,
                v => match v.parse() {
                    Ok(v) => Some(v),
                    Err(_) => continue,
                },
            };
            let summary = Summary {
                players: players.to_owned(),
                stage: stage.to_owned(),
                last_frame,
                names: names
                    .split(NAMES)
                    .filter(|n| !n.is_empty())
                    .map(str::to_owned)
                    .collect(),
                refused: Some(refused.to_owned()).filter(|r| !r.is_empty()),
            };
            index.kept.insert(
                Arc::from(Path::new(path)),
                (Key { size, written }, Arc::new(summary)),
            );
        }
        index
    }

    /// Formats `rows` (sorted by path) into the on-disk text representation.
    pub fn format_rows(rows: &mut [(Arc<Path>, Key, Arc<Summary>)]) -> String {
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        let mut out = String::with_capacity(64 + rows.len() * 140);
        out.push_str(&header());
        out.push('\n');
        for (path, key, s) in rows.iter() {
            // A path that isn't Unicode can't be kept as text: it's read each time.
            let Some(path) = path.to_str().filter(|p| !p.contains(['\t', '\n', '\r'])) else {
                continue;
            };
            let _ = write!(out, "{path}\t{}\t{}\t", key.size, key.written);
            write_field(&mut out, &s.players);
            out.push('\t');
            write_field(&mut out, &s.stage);
            out.push('\t');
            if let Some(last) = s.last_frame {
                let _ = write!(out, "{last}");
            }
            out.push('\t');
            write_field(&mut out, s.refused.as_deref().unwrap_or(""));
            out.push('\t');
            for (i, n) in s.names.iter().enumerate() {
                if i > 0 {
                    out.push(NAMES);
                }
                write_field(&mut out, n);
            }
            out.push('\n');
        }
        out
    }

    /// The index as its file keeps it.
    #[cfg(test)]
    pub fn text(&self) -> String {
        let mut rows: Vec<(Arc<Path>, Key, Arc<Summary>)> = self
            .kept
            .iter()
            .map(|(p, (k, s))| (Arc::clone(p), *k, Arc::clone(s)))
            .collect();
        Self::format_rows(&mut rows)
    }

    /// Reads the index from `file`: empty when there's none or it can't be read.
    pub fn load(file: &Path) -> Index {
        std::fs::read_to_string(file).map_or_else(|_| Index::default(), |t| Index::parse(&t))
    }

    /// Maximum number of entries retained in `recordings-index.txt` across all folders so switching
    /// folders cannot grow the cache file without bound.
    const MAX_ENTRIES: usize = 100_000;

    /// Prunes entries under `listed` missing from `found` (when `prune_listed` is true), enforces
    /// the cross-folder cap, marks the index clean, and returns a lightweight Arc-shared snapshot
    /// for sorting, serialization, and disk I/O off the UI thread.
    pub fn snapshot_for_save(
        &mut self,
        listed: &Path,
        prune_listed: bool,
        found: impl Fn(&Path) -> bool,
    ) -> Vec<(Arc<Path>, Key, Arc<Summary>)> {
        if prune_listed {
            self.kept.retain(|p, _| !p.starts_with(listed) || found(p));
        }
        self.enforce_cap(listed, Self::MAX_ENTRIES);
        self.dirty = false;
        self.kept
            .iter()
            .map(|(p, (k, s))| (Arc::clone(p), *k, Arc::clone(s)))
            .collect()
    }

    /// Prunes entries under `listed` missing from `found` (when `prune_listed` is true), enforces
    /// the cross-folder cap, marks the index clean, and serializes its text ready to write
    /// asynchronously.
    #[cfg(test)]
    pub fn prepare_save(
        &mut self,
        listed: &Path,
        prune_listed: bool,
        found: impl Fn(&Path) -> bool,
    ) -> String {
        let mut rows = self.snapshot_for_save(listed, prune_listed, found);
        Self::format_rows(&mut rows)
    }

    fn enforce_cap(&mut self, keep_folder: &Path, cap: usize) {
        if self.kept.len() <= cap {
            return;
        }
        // Evict purely in memory (never statting arbitrary historical folders on the UI thread,
        // which could block on offline network shares): keep active-folder entries first, then
        // newest mtime across other folders.
        let mut order: Vec<(bool, u128, Arc<Path>)> = self
            .kept
            .iter()
            .map(|(p, (k, _))| {
                let in_active = !keep_folder.as_os_str().is_empty() && p.starts_with(keep_folder);
                (in_active, k.written, Arc::clone(p))
            })
            .collect();
        order.sort_by_key(|a| (a.0, a.1));
        let drop_n = self.kept.len().saturating_sub(cap);
        for (_, _, path) in order.into_iter().take(drop_n) {
            self.kept.remove(&path);
        }
    }

    /// Writes serialized index `text` atomically into `file` (via a unique sibling temp file,
    /// then renamed over it). A failure is only logged: the index is a cache.
    pub fn write_file(file: &Path, text: &str) {
        if let Err(e) = crate::pipelines::write_cache_atomic(file, text.as_bytes()) {
            eprintln!(
                "couldn't keep the recordings' index in {}: {e}",
                file.display()
            );
        }
    }

    /// The summary kept for `path`, if it's still the file indexed.
    #[cfg(test)]
    pub fn get(&self, path: &Path, key: Key) -> Option<&Summary> {
        self.kept
            .get(path)
            .filter(|(k, _)| *k == key)
            .map(|(_, s)| s.as_ref())
    }

    /// A shared handle to the summary kept for `path`, if it's still the file indexed.
    pub fn get_arc(&self, path: &Path, key: Key) -> Option<Arc<Summary>> {
        self.kept
            .get(path)
            .filter(|(k, _)| *k == key)
            .map(|(_, s)| Arc::clone(s))
    }

    /// Keeps `path`'s summary.
    #[cfg(test)]
    pub fn put(&mut self, path: &Path, key: Key, s: &Summary) {
        if self.get(path, key) != Some(s) {
            self.kept
                .insert(Arc::from(path), (key, Arc::new(s.clone())));
            self.dirty = true;
        }
    }

    /// Keeps `path`'s shared summary without cloning it when already boxed in an `Arc`.
    pub fn put_arc(&mut self, path: &Path, key: Key, s: &Arc<Summary>) {
        let same = self
            .kept
            .get(path)
            .is_some_and(|(k, old)| *k == key && old.as_ref() == s.as_ref());
        if !same {
            self.kept.insert(Arc::from(path), (key, Arc::clone(s)));
            self.dirty = true;
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.kept.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the index keeps reads back, but a field's tabs and line breaks, which become
    /// spaces; another build's index, or a damaged line, is left out.
    #[test]
    fn the_index_reads_back() {
        let s = Summary {
            players: "Fox vs Marth (CPU 9)".into(),
            stage: "Final Destination".into(),
            last_frame: Some(-123),
            names: vec!["aitch".into(), "AITCH#1".into()],
            refused: None,
        };
        let odd = Summary {
            players: "Fox\tvs\nPeach".into(),
            last_frame: None,
            names: vec![],
            refused: Some("recorded on a modified Melee".into()),
            ..s.clone()
        };
        let key = Key {
            size: 3_000_000,
            written: 1_764_000_000_123_456_789,
        };
        let mut index = Index::default();
        index.put(Path::new("D:/Slippi/2026-11/Game_1.slp"), key, &s);
        index.put(Path::new("D:/Slippi/Game_2.slpz"), key, &odd);
        assert!(index.dirty);
        let back = Index::parse(&index.text());
        assert_eq!(back.len(), 2);
        assert_eq!(
            back.get(Path::new("D:/Slippi/2026-11/Game_1.slp"), key),
            Some(&s)
        );
        let odd_back = back.get(Path::new("D:/Slippi/Game_2.slpz"), key).unwrap();
        assert_eq!(odd_back.players, "Fox vs Peach");
        assert_eq!(odd_back.refused, odd.refused);
        // Another size or time: not the file indexed.
        let other = Key { size: 1, ..key };
        assert_eq!(
            back.get(Path::new("D:/Slippi/2026-11/Game_1.slp"), other),
            None
        );
        // Another build's index is read as empty, and a damaged line is left out.
        let text = index.text();
        assert_eq!(
            Index::parse(&text.replacen("index 1", "index 0", 1)).len(),
            0
        );
        let damaged = text.replace("3000000", "3e6");
        assert_eq!(Index::parse(&damaged).len(), 0);
    }

    #[test]
    fn truncated_save_preserves_omitted_entries_and_cap_evicts_oldest() {
        let s = Summary {
            players: "Fox vs Marth".into(),
            stage: "Final Destination".into(),
            last_frame: Some(100),
            names: vec![],
            refused: None,
        };
        let mut index = Index::default();
        let active = Path::new("D:/Slippi");
        for i in 0..4u128 {
            index.put(
                &active.join(format!("a_{i}.slp")),
                Key {
                    size: 100,
                    written: 10 + i,
                },
                &s,
            );
        }
        // When `prune_listed` is false (truncated scan), entries under `active` omitted from
        // `found` are kept rather than evicted.
        let _ = index.prepare_save(active, false, |p| p.ends_with("a_3.slp"));
        assert_eq!(index.len(), 4);

        // Cross-folder cap drops missing/oldest entries while preserving active-folder entries.
        let other = Path::new("D:/Other");
        for i in 0..3u128 {
            index.put(
                &other.join(format!("o_{i}.slp")),
                Key {
                    size: 100,
                    written: 100 + i,
                },
                &s,
            );
        }
        index.enforce_cap(active, 4);
        assert_eq!(index.len(), 4);
        for i in 0..4 {
            assert!(
                index
                    .get(
                        &active.join(format!("a_{i}.slp")),
                        Key {
                            size: 100,
                            written: 10 + i as u128
                        }
                    )
                    .is_some()
            );
        }
    }
}
