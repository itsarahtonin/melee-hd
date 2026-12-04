//! The player's Melee NTSC 1.02 disc, through nod (ISO, RVZ, CISO, GCZ and the rest), or restored
//! from an NKit image ([`crate::nkit`]).

use std::io::{Read, SeekFrom};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use nod::common::PartitionKind;

use crate::nkit::NKitError;
use nod::read::{DiscOptions, DiscReader, PartitionMeta, PartitionOptions, PartitionReader};

/// Game ID and revision of the supported disc.
pub const GAME_ID: &str = "GALE01";
pub const REVISION: u8 = 2;

#[derive(Debug, thiserror::Error)]
pub enum DiscError {
    #[error(transparent)]
    Nod(#[from] nod::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("not Melee NTSC 1.02: found {game_id} revision {revision}")]
    WrongGame { game_id: String, revision: u8 },
    #[error("invalid file system table: {0}")]
    InvalidFst(&'static str),
    #[error("no file at {0} on the disc")]
    FileNotFound(String),
    /// An NKit image: its files aren't where the retail disc has them, so it's played only
    /// restored ([`crate::nkit`]).
    #[error("it's an NKit image")]
    NKit,
}

/// An opened disc.
pub struct Disc {
    reader: DiscReader,
    /// The data partition kept open across reads so nod's sector group buffer stays warm and its
    /// header/DOL/FST aren't re-read on every lookup.
    partition: Mutex<Option<Box<dyn PartitionReader>>>,
    /// The data partition's metadata (DOL and FST), read once on first use and shared with
    /// background readers.
    meta: OnceLock<Arc<PartitionMeta>>,
}

/// An independent reader of a [`Disc`]'s data partition for off-thread prefetching, holding its
/// own [`PartitionReader`] so background reads never contend with foreground [`Disc`] reads.
pub struct BackgroundReader {
    partition: Box<dyn PartitionReader>,
    meta: Arc<PartitionMeta>,
}

impl BackgroundReader {
    /// Reads `path`'s entry number, file bytes, and the 0..31-byte 32-byte-aligned disc tail past
    /// its end ([`Disc::entrynum`], [`Disc::read_file`], [`Disc::read_after`]).
    pub fn read_file_with_tail(
        &mut self,
        path: &str,
    ) -> Result<(i32, Vec<u8>, Vec<u8>), DiscError> {
        let fst = self.meta.fst().map_err(DiscError::InvalidFst)?;
        let (idx, node) = fst
            .find(path)
            .filter(|(_, node)| node.is_file())
            .ok_or_else(|| DiscError::FileNotFound(path.to_owned()))?;
        let len = node.length();
        let mut data = Vec::with_capacity((len as usize).min(64 * 1024 * 1024));
        self.partition.open_file(node)?.read_to_end(&mut data)?;
        let offset = node.offset(self.partition.is_wii());
        let tail = read_tail_from(self.partition.as_mut(), offset, len)?;
        Ok((idx as i32, data, tail))
    }
}

fn read_tail_from(
    partition: &mut dyn PartitionReader,
    file_offset: u64,
    len: u32,
) -> Result<Vec<u8>, DiscError> {
    let rem = (len % 32) as usize;
    let n = if rem == 0 { 0 } else { 32 - rem };
    if n == 0 {
        return Ok(Vec::new());
    }
    let mut out = vec![0; n];
    partition.seek(SeekFrom::Start(file_offset + u64::from(len)))?;
    let mut got = 0;
    while got < n {
        let k = partition.read(&mut out[got..])?;
        if k == 0 {
            break;
        }
        got += k;
    }
    out.truncate(got);
    Ok(out)
}

impl Disc {
    /// Opens a disc image and checks that it is Melee NTSC 1.02, refusing an NKit image of it
    /// ([`DiscError::NKit`]), which nod would open as a disc of another layout.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, DiscError> {
        let disc = Disc::from_reader(DiscReader::new(path, &DiscOptions::default())?)?;
        match crate::nkit::Header::read(&disc.reader) {
            Ok(None) => Ok(disc),
            Ok(Some(_)) | Err(NKitError::Version(_)) => Err(DiscError::NKit),
            Err(NKitError::Io(e)) => Err(e.into()),
            Err(e) => Err(DiscError::Io(std::io::Error::other(e))),
        }
    }

    /// The retail disc restored from an NKit image ([`crate::nkit::Restored`]), checked as
    /// [`Disc::open`] checks a disc. It isn't checked against the CRC32 NKit recorded:
    /// [`crate::nkit::Restored::verify`] does that.
    pub fn restored(nkit: crate::nkit::Restored) -> Result<Self, DiscError> {
        let reader = nkit.into_disc().map_err(|e| match e {
            NKitError::Nod(e) => DiscError::Nod(e),
            e => DiscError::Io(std::io::Error::other(e)),
        })?;
        Disc::from_reader(reader)
    }

    fn from_reader(reader: DiscReader) -> Result<Self, DiscError> {
        let header = reader.header();
        if header.game_id_str() != GAME_ID || header.disc_version != REVISION {
            return Err(DiscError::WrongGame {
                game_id: header.game_id_str().to_owned(),
                revision: header.disc_version,
            });
        }
        Ok(Disc {
            reader,
            partition: Mutex::new(None),
            meta: OnceLock::new(),
        })
    }

    /// Runs `f` on the cached data partition, opening it once on first use.
    fn with_partition<T>(
        &self,
        f: impl FnOnce(&mut dyn PartitionReader) -> Result<T, DiscError>,
    ) -> Result<T, DiscError> {
        let mut slot = self.partition.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(
                self.reader
                    .open_partition_kind(PartitionKind::Data, &PartitionOptions::default())?,
            );
        }
        f(slot.as_mut().expect("opened").as_mut())
    }

    /// The data partition's metadata (DOL and FST), cached after the first read.
    fn meta(&self) -> Result<&PartitionMeta, DiscError> {
        Ok(self.meta_arc()?.as_ref())
    }

    fn meta_arc(&self) -> Result<&Arc<PartitionMeta>, DiscError> {
        if let Some(meta) = self.meta.get() {
            return Ok(meta);
        }
        let meta = Arc::new(self.with_partition(|p| Ok(p.meta()?))?);
        Ok(self.meta.get_or_init(|| meta))
    }

    /// Opens an independent reader of the data partition for off-thread prefetching.
    pub fn background_reader(&self) -> Result<BackgroundReader, DiscError> {
        let meta = Arc::clone(self.meta_arc()?);
        let partition = self
            .reader
            .open_partition_kind(PartitionKind::Data, &PartitionOptions::default())?;
        Ok(BackgroundReader { partition, meta })
    }

    /// A file from the disc's file system, such as `PlFxNr.dat`.
    pub fn read_file(&self, path: &str) -> Result<Vec<u8>, DiscError> {
        let meta = self.meta()?;
        let fst = meta.fst().map_err(DiscError::InvalidFst)?;
        let (_, node) = fst
            .find(path)
            .filter(|(_, node)| node.is_file())
            .ok_or_else(|| DiscError::FileNotFound(path.to_owned()))?;
        let mut data = Vec::with_capacity((node.length() as usize).min(64 * 1024 * 1024));
        self.with_partition(|partition| {
            partition.open_file(node)?.read_to_end(&mut data)?;
            Ok(())
        })?;
        Ok(data)
    }

    /// The bytes a disc read of the file brings past its end (`DVDRead`'s lengths are 32-byte
    /// multiples): the disc's next bytes, up to the file's length rounded up to 32.
    pub fn read_after(&self, path: &str) -> Result<Vec<u8>, DiscError> {
        let meta = self.meta()?;
        let fst = meta.fst().map_err(DiscError::InvalidFst)?;
        let (_, node) = fst
            .find(path)
            .filter(|(_, node)| node.is_file())
            .ok_or_else(|| DiscError::FileNotFound(path.to_owned()))?;
        let len = node.length();
        self.with_partition(|partition| {
            let offset = node.offset(partition.is_wii());
            read_tail_from(partition, offset, len)
        })
    }

    /// The game's executable (`main.dol`), as the disc holds it.
    pub fn dol(&self) -> Result<Vec<u8>, DiscError> {
        Ok(self.meta()?.raw_dol.to_vec())
    }

    /// Whether this disc's `main.dol` and file system table match retail NTSC 1.02 (`GALE01`
    /// rev 2). A modified ISO (texture packs, training mods) returns `Ok(false)` rather than
    /// failing to open so the player can warn non-blockingly.
    pub fn is_retail(&self) -> Result<bool, DiscError> {
        const RETAIL_DOL_CRC32: u32 = 0xC378_4C3E;
        const RETAIL_FST_CRC32: u32 = 0x4418_2B8C;
        let meta = self.meta()?;
        Ok(crc32fast::hash(&meta.raw_dol) == RETAIL_DOL_CRC32
            && crc32fast::hash(&meta.raw_fst) == RETAIL_FST_CRC32)
    }

    /// A file's entry number (`DVDConvertPathToEntrynum`): its index in the file system table.
    pub fn entrynum(&self, path: &str) -> Result<i32, DiscError> {
        let meta = self.meta()?;
        let fst = meta.fst().map_err(DiscError::InvalidFst)?;
        fst.find(path)
            .map(|(i, _)| i as i32)
            .ok_or_else(|| DiscError::FileNotFound(path.to_owned()))
    }

    /// A file's entry number and size, from the file system table alone.
    pub fn file_info(&self, path: &str) -> Result<(i32, u32), DiscError> {
        let meta = self.meta()?;
        let fst = meta.fst().map_err(DiscError::InvalidFst)?;
        fst.find(path)
            .filter(|(_, node)| node.is_file())
            .map(|(i, node)| (i as i32, node.length()))
            .ok_or_else(|| DiscError::FileNotFound(path.to_owned()))
    }

    /// Where a file starts on the disc, from the file system table: the offset its reads
    /// send the drive.
    pub fn file_offset(&self, path: &str) -> Result<u32, DiscError> {
        let meta = self.meta()?;
        let fst = meta.fst().map_err(DiscError::InvalidFst)?;
        fst.find(path)
            .filter(|(_, node)| node.is_file())
            .map(|(_, node)| node.offset(false) as u32)
            .ok_or_else(|| DiscError::FileNotFound(path.to_owned()))
    }

    /// The path of the file with entry number `entrynum`.
    pub fn path_of(&self, entrynum: i32) -> Result<String, DiscError> {
        let meta = self.meta()?;
        let fst = meta.fst().map_err(DiscError::InvalidFst)?;
        fst.iter()
            .find(|(i, node, _)| *i as i32 == entrynum && node.is_file())
            .map(|(_, _, path)| path)
            .ok_or_else(|| DiscError::FileNotFound(format!("entry {entrynum}")))
    }

    /// Every file's entry number and path, in file-system order: [`Disc::entrynum`]'s table read
    /// once.
    pub fn entries(&self) -> Result<Vec<(i32, String)>, DiscError> {
        let meta = self.meta()?;
        let fst = meta.fst().map_err(DiscError::InvalidFst)?;
        Ok(fst
            .iter()
            .filter(|(_, node, _)| node.is_file())
            .map(|(i, _, path)| (i as i32, path))
            .collect())
    }

    /// The paths of every file on the disc, in file-system order.
    pub fn files(&self) -> Result<Vec<String>, DiscError> {
        let meta = self.meta()?;
        let fst = meta.fst().map_err(DiscError::InvalidFst)?;
        // The iterator gives each node's whole path.
        Ok(fst
            .iter()
            .filter(|(_, node, _)| node.is_file())
            .map(|(_, _, path)| path)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_reader_matches_foreground_disc() {
        let Ok(path) = std::env::var("SSBM_DISC") else {
            melee_local_data::skip!("no SSBM_DISC: skipping");
            return;
        };
        let disc = Disc::open(&path).expect("disc");
        let mut bg = disc.background_reader().expect("background reader");
        // Verify BackgroundReader can move across threads and matches foreground reads bit-for-bit,
        // including files with non-empty 32-byte disc tails (`SdRst.usd` has a 21-byte tail).
        let results = std::thread::spawn(move || {
            let files = ["SdRst.usd", "TyDataf.dat", "audio/us/smash2.sem"];
            let out: Vec<_> = files
                .into_iter()
                .map(|p| (p, bg.read_file_with_tail(p).expect("read")))
                .collect();
            assert!(matches!(
                bg.read_file_with_tail("NoSuchFile.dat"),
                Err(DiscError::FileNotFound(_))
            ));
            out
        })
        .join()
        .expect("worker thread");
        for (p, (entrynum, bytes, tail)) in results {
            assert_eq!(entrynum, disc.entrynum(p).expect("entrynum"), "{p}");
            assert_eq!(bytes, disc.read_file(p).expect("read_file"), "{p}");
            assert_eq!(tail, disc.read_after(p).expect("read_after"), "{p}");
        }
        assert!(disc.is_retail().expect("is_retail"));
    }
}
