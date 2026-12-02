//! `.gci` files: one card file as Dolphin's GCI folders keep it, its 0x40-byte directory entry
//! then its sectors, the entry as the card's directory holds it (start block included).

use crate::card::{CardError, DIR_ENTRY, DirEntry, MAX_FILES, Mounted, SECTOR_SIZE};

/// Why bytes aren't a `.gci`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GciError {
    /// Shorter than a directory entry.
    Short(usize),
    /// The data isn't the entry's length in sectors.
    Length {
        entry_sectors: u16,
        data_bytes: usize,
    },
}

impl std::fmt::Display for GciError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GciError::Short(n) => {
                write!(f, "a .gci starts with a 64-byte entry; this has {n} bytes")
            }
            GciError::Length {
                entry_sectors,
                data_bytes,
            } => write!(
                f,
                "the entry says {entry_sectors} sectors, the file holds {data_bytes} bytes of data"
            ),
        }
    }
}

impl std::error::Error for GciError {}

/// A card file outside a card.
#[derive(Clone, PartialEq, Eq)]
pub struct Gci {
    pub entry: DirEntry,
    pub data: Vec<u8>,
}

impl std::fmt::Debug for Gci {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gci")
            .field("entry", &self.entry)
            .finish_non_exhaustive()
    }
}

impl Gci {
    /// Reads a `.gci`.
    pub fn parse(bytes: &[u8]) -> Result<Self, GciError> {
        if bytes.len() < DIR_ENTRY {
            return Err(GciError::Short(bytes.len()));
        }
        let entry = DirEntry(bytes[..DIR_ENTRY].try_into().unwrap());
        let data_bytes = bytes.len() - DIR_ENTRY;
        if data_bytes != usize::from(entry.length()) * SECTOR_SIZE as usize {
            return Err(GciError::Length {
                entry_sectors: entry.length(),
                data_bytes,
            });
        }
        let data = bytes[DIR_ENTRY..].to_vec();
        Ok(Self { entry, data })
    }

    /// The `.gci`'s bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(DIR_ENTRY + self.data.len());
        v.extend_from_slice(&self.entry.0);
        v.extend_from_slice(&self.data);
        v
    }

    /// File `file_no` of a mounted card.
    pub fn from_card(card: &Mounted, file_no: i32) -> Result<Self, CardError> {
        let idx = usize::try_from(file_no).map_err(|_| CardError::FatalError)?;
        if idx >= MAX_FILES {
            return Err(CardError::FatalError);
        }
        let entry = card.entry(idx).ok_or(CardError::Broken)?;
        if entry.is_free() {
            return Err(CardError::NoFile);
        }
        Ok(Self {
            entry,
            data: card.file_data(file_no)?,
        })
    }

    /// Dolphin's name for the file in a GCI folder: maker, game, then the file's name
    /// (`01-GALE-SuperSmashBros0110290334.gci`). Path separators, `..`, control characters,
    /// and reserved filename characters are sanitized.
    pub fn folder_name(&self) -> String {
        let clean = |b: &[u8]| -> String {
            let raw = String::from_utf8_lossy(b);
            let mut out = String::with_capacity(raw.len());
            for ch in raw.chars() {
                if ch.is_control()
                    || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
                {
                    out.push('_');
                } else {
                    out.push(ch);
                }
            }
            let out = out.replace("..", "__");
            out.trim_matches(['.', ' ']).to_owned()
        };
        format!(
            "{}-{}-{}.gci",
            clean(self.entry.company()),
            clean(self.entry.game_name()),
            clean(self.entry.file_name())
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::card::{Card, Clock, Console};

    #[test]
    fn from_card_rejects_out_of_bounds_file_no() {
        let console = Console::ssbm_rs();
        let mut card = Card::blank();
        card.format(&console, 0);
        let mut clock = Clock::at(0);
        let (m, r) = card.mount(&console, &mut clock);
        assert_eq!(r, 0);
        assert_eq!(Gci::from_card(&m, -1), Err(CardError::FatalError));
        assert_eq!(
            Gci::from_card(&m, MAX_FILES as i32),
            Err(CardError::FatalError)
        );
    }

    #[test]
    fn folder_name_sanitizes_traversal_and_special_chars() {
        let mut ent = DirEntry([0; DIR_ENTRY]);
        ent.0[0..4].copy_from_slice(b"GA/E");
        ent.0[4..6].copy_from_slice(b"..");
        ent.0[8..25].copy_from_slice(b"../../etc\\a:b*c\x01\0");
        let gci = Gci {
            entry: ent,
            data: Vec::new(),
        };
        let name = gci.folder_name();
        assert!(!name.contains('/'), "{name}");
        assert!(!name.contains('\\'), "{name}");
        assert!(!name.contains(".."), "{name}");
        assert!(!name.contains(':'), "{name}");
        assert!(!name.contains('*'), "{name}");
        assert!(!name.chars().any(char::is_control), "{name}");
        assert!(name.ends_with(".gci"), "{name}");
    }
}
