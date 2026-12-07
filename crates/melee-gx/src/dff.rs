// SPDX-License-Identifier: GPL-3.0-or-later
// The file format follows Dolphin's FifoDataFile (GPL-2.0-or-later).

//! Dolphin FIFO logs (.dff): a run's GPU command stream, frame by frame, with the memory the
//! GPU read, for Dolphin's FIFO player to draw with its software renderer as a reference for
//! ours. Memory goes in as updates at the point in a frame's commands where the GPU first reads
//! bytes the player doesn't hold yet: a shadow of the player's memory tells which.

use std::io::{Seek, SeekFrom, Write};

const FILE_ID: u32 = 0x0D01_F1F0;
const VERSION: u32 = 6;
const MIN_LOADER_VERSION: u32 = 1;
const HEADER_SIZE: u64 = 128;
const FRAME_INFO_SIZE: u64 = 64;
const UPDATE_SIZE: u64 = 24;
/// A memory update's kind, which the player only shows: texture data (1), XF data (2), vertex
/// arrays and display lists (4), palettes (8). Ours are all noted as vertex data.
pub const VERTEX_STREAM: u8 = 0x04;

const MEM1_SIZE: usize = 0x0180_0000;

struct Update {
    position: u32,
    address: u32,
    data: Vec<u8>,
    kind: u8,
}

struct Frame {
    fifo: Vec<u8>,
    updates: Vec<Update>,
    /// The game's FIFO ring in memory, which the player writes the commands through.
    fifo_start: u32,
    fifo_end: u32,
}

/// A FIFO log being recorded: the GPU's registers when it started, then frames.
pub struct Log {
    bp: Vec<u32>,
    cp: Vec<u32>,
    xf: Vec<u32>,
    tmem: Vec<u8>,
    frames: Vec<Frame>,
    current: Frame,
    /// Memory as the player will hold it: zero until an update sets it.
    shadow: Vec<u8>,
}

impl Log {
    /// Starts a log from the GPU's registers, XF memory (matrices then registers) and texture
    /// memory. Prefer [`Log::from_state`] externally so pending `BP_MASK` state is preserved.
    pub(crate) fn new(bp: &[u32; 256], cp: &[u32; 256], xf: &[u32], tmem: &[u8]) -> Self {
        Log {
            bp: bp.to_vec(),
            cp: cp.to_vec(),
            xf: xf.to_vec(),
            tmem: tmem.to_vec(),
            frames: Vec::new(),
            current: Frame {
                fifo: Vec::new(),
                updates: Vec::new(),
                fifo_start: 0,
                fifo_end: 0,
            },
            shadow: vec![0; MEM1_SIZE],
        }
    }

    /// Starts a log from a live [`crate::State`], preserving both TEV color and konst register
    /// banks on BP `0xE0..=0xE7` (since `State::load` restores only the last-written bank per
    /// address) and any pending one-shot `BP_MASK` at the capture boundary.
    pub fn from_state(state: &crate::State) -> Self {
        let mut log = Self::new(&state.bp, &state.cp, &state.xf, &state.tmem);
        let mut write_bp = |reg: usize, val: u32| {
            let word = ((reg as u32) << 24) | (val & 0x00FF_FFFF);
            let b = word.to_be_bytes();
            log.fifo(&[0x61, b[0], b[1], b[2], b[3]]);
        };
        for reg in crate::TEV_COLOR..crate::TEV_COLOR + 8 {
            let i = (reg - crate::TEV_COLOR) / 2;
            let bp_val = state.bp[reg] & 0x00FF_FFFF;
            let bp_is_konst = bp_val & (1 << 23) != 0;
            let other = match (reg.is_multiple_of(2), bp_is_konst) {
                (true, true) => state.color_ra[i],
                (false, true) => state.color_bg[i],
                (true, false) => state.konst_ra[i],
                (false, false) => state.konst_bg[i],
            };
            if other != 0 {
                let type_bit = if bp_is_konst { 0 } else { 1 << 23 };
                write_bp(reg, type_bit | (other & 0x7F_F7FF));
                write_bp(reg, bp_val);
            }
        }
        let mask = state.bp_mask() & 0x00FF_FFFF;
        if mask != 0x00FF_FFFF {
            write_bp(crate::BP_MASK, mask);
        }
        log
    }

    /// Bytes of commands fed to the GPU.
    pub fn fifo(&mut self, data: &[u8]) {
        self.current.fifo.extend_from_slice(data);
    }

    /// The GPU read `data` at physical `address`: what of it the player doesn't hold goes in
    /// as an update, at the start of the bytes fed last.
    pub fn read(&mut self, address: u32, data: &[u8], kind: u8, position: u32) {
        let start = address as usize;
        let end = (start + data.len()).min(MEM1_SIZE);
        if start >= end || self.shadow[start..end] == data[..end - start] {
            return;
        }
        self.shadow[start..end].copy_from_slice(&data[..end - start]);
        self.current.updates.push(Update {
            position,
            address,
            data: data[..end - start].to_vec(),
            kind,
        });
    }

    /// Where the bytes fed last start in this frame's commands.
    pub fn position(&self) -> u32 {
        self.current.fifo.len() as u32
    }

    /// Ends a frame, whose commands went through the FIFO ring `fifo_start..fifo_end`.
    pub fn end_frame(&mut self, fifo_start: u32, fifo_end: u32) {
        let empty = Frame {
            fifo: Vec::new(),
            updates: Vec::new(),
            fifo_start: 0,
            fifo_end: 0,
        };
        let mut frame = std::mem::replace(&mut self.current, empty);
        frame.fifo_start = fifo_start;
        frame.fifo_end = fifo_end;
        self.frames.push(frame);
    }

    pub fn frames(&self) -> usize {
        self.frames.len()
    }

    /// Writes the log as Dolphin's FIFO player reads it.
    pub fn save(&self, out: &mut (impl Write + Seek)) -> std::io::Result<()> {
        let le32 = |v: u32| v.to_le_bytes();
        let le64 = |v: u64| v.to_le_bytes();
        out.write_all(&[0; HEADER_SIZE as usize])?;
        let frame_list = HEADER_SIZE;
        out.write_all(&vec![0; self.frames.len() * FRAME_INFO_SIZE as usize])?;
        let mut at = frame_list + self.frames.len() as u64 * FRAME_INFO_SIZE;
        let block = |out: &mut dyn Write, bytes: Vec<u8>, at: &mut u64| -> std::io::Result<u64> {
            let start = *at;
            out.write_all(&bytes)?;
            *at += bytes.len() as u64;
            Ok(start)
        };
        let words = |v: &[u32]| v.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>();
        let bp_at = block(out, words(&self.bp), &mut at)?;
        let cp_at = block(out, words(&self.cp), &mut at)?;
        let xf_mem_at = block(out, words(&self.xf[..0x1000]), &mut at)?;
        let mut regs = self.xf[0x1000..].to_vec();
        regs.resize(88, 0);
        let xf_regs_at = block(out, words(&regs), &mut at)?;
        let tmem_at = block(out, self.tmem.clone(), &mut at)?;

        let mut infos = Vec::new();
        for frame in &self.frames {
            let fifo_at = block(out, frame.fifo.clone(), &mut at)?;
            // The updates' data, then their table.
            let mut data_at = Vec::new();
            for u in &frame.updates {
                data_at.push(block(out, u.data.clone(), &mut at)?);
            }
            let table_at = at;
            for (u, &d) in frame.updates.iter().zip(&data_at) {
                let mut e = Vec::with_capacity(UPDATE_SIZE as usize);
                e.extend(le32(u.position));
                e.extend(le32(u.address));
                e.extend(le64(d));
                e.extend(le32(u.data.len() as u32));
                e.extend([u.kind, 0, 0, 0]);
                block(out, e, &mut at)?;
            }
            infos.push((
                fifo_at,
                frame.fifo.len() as u32,
                frame,
                table_at,
                frame.updates.len() as u32,
            ));
        }

        let mut header = Vec::with_capacity(HEADER_SIZE as usize);
        header.extend(le32(FILE_ID));
        header.extend(le32(VERSION));
        header.extend(le32(MIN_LOADER_VERSION));
        header.extend(le64(bp_at));
        header.extend(le32(256));
        header.extend(le64(cp_at));
        header.extend(le32(256));
        header.extend(le64(xf_mem_at));
        header.extend(le32(0x1000));
        header.extend(le64(xf_regs_at));
        header.extend(le32(88));
        header.extend(le64(frame_list));
        header.extend(le32(self.frames.len() as u32));
        header.extend(le32(0)); // flags: not Wii
        header.extend(le64(tmem_at));
        header.extend(le32(self.tmem.len() as u32));
        header.extend(le32(MEM1_SIZE as u32));
        header.extend(le32(0));
        header.extend(*b"GALE01\0\0");
        header.resize(HEADER_SIZE as usize, 0);
        out.seek(SeekFrom::Start(0))?;
        out.write_all(&header)?;
        for (i, (fifo_at, fifo_len, frame, table_at, updates)) in infos.into_iter().enumerate() {
            let mut info = Vec::with_capacity(FRAME_INFO_SIZE as usize);
            info.extend(le64(fifo_at));
            info.extend(le32(fifo_len));
            info.extend(le32(frame.fifo_start));
            info.extend(le32(frame.fifo_end));
            info.extend(le64(table_at));
            info.extend(le32(updates));
            info.resize(FRAME_INFO_SIZE as usize, 0);
            out.seek(SeekFrom::Start(frame_list + i as u64 * FRAME_INFO_SIZE))?;
            out.write_all(&info)?;
        }
        Ok(())
    }
}

/// A memory update of a frame being played: `data` goes to `address` once the frame's commands
/// reach `position`.
pub struct MemoryUpdate {
    pub position: u32,
    pub address: u32,
    pub data: Vec<u8>,
}

/// A frame of a FIFO log being played.
pub struct FrameData {
    pub fifo: Vec<u8>,
    pub updates: Vec<MemoryUpdate>,
}

/// A FIFO log as read: the GPU's registers and memories when it starts, then frames.
pub struct File {
    pub bp: Vec<u32>,
    pub cp: Vec<u32>,
    /// XF memory then its registers, as `State::xf` holds them.
    pub xf: Vec<u32>,
    pub tmem: Vec<u8>,
    pub frames: Vec<FrameData>,
}

impl File {
    pub fn read(bytes: &[u8]) -> Result<File, String> {
        let u32_at = |at: usize| -> Result<u32, String> {
            let end = at
                .checked_add(4)
                .ok_or_else(|| format!("truncated at {at:#x}"))?;
            bytes
                .get(at..end)
                .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .ok_or_else(|| format!("truncated at {at:#x}"))
        };
        let u64_at = |at: usize| -> Result<u64, String> {
            let hi_at = at
                .checked_add(4)
                .ok_or_else(|| format!("truncated at {at:#x}"))?;
            Ok(u64::from(u32_at(at)?) | u64::from(u32_at(hi_at)?) << 32)
        };
        let offset = |at: u64| -> Result<usize, String> {
            usize::try_from(at).map_err(|_| format!("truncated block at {at:#x}"))
        };
        let slice = |at: u64, len: usize| -> Result<&[u8], String> {
            let start = offset(at)?;
            let end = start
                .checked_add(len)
                .ok_or_else(|| format!("truncated block at {at:#x}"))?;
            bytes
                .get(start..end)
                .ok_or_else(|| format!("truncated block at {at:#x}"))
        };
        const MAX_DECODED_BYTES: usize = 512 * 1024 * 1024;
        let max_copied = bytes.len().saturating_mul(4).clamp(
            64 * 1024,
            bytes.len().saturating_mul(2).max(MAX_DECODED_BYTES),
        );
        let mut copied: usize = 0;
        let mut account = |len: usize| -> Result<(), String> {
            copied = copied
                .checked_add(len)
                .filter(|&n| n <= max_copied)
                .ok_or_else(|| "decoded FIFO log exceeds size budget".to_owned())?;
            Ok(())
        };
        let mut words = |at: u64, n: u32| -> Result<Vec<u32>, String> {
            let len = usize::try_from(n)
                .ok()
                .and_then(|n| n.checked_mul(4))
                .ok_or_else(|| format!("truncated block at {at:#x}"))?;
            account(len)?;
            Ok(slice(at, len)?
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| u32::from_le_bytes(*b))
                .collect())
        };
        if u32_at(0)? != FILE_ID {
            return Err("not a FIFO log".into());
        }
        let bp = words(u64_at(12)?, u32_at(20)?)?;
        let cp = words(u64_at(24)?, u32_at(32)?)?;
        const XF_MEM_WORDS: usize = 0x1000;
        let xf_mem_at = u64_at(36)?;
        let xf_mem_n = usize::try_from(u32_at(44)?)
            .map_err(|_| format!("truncated block at {xf_mem_at:#x}"))?;
        let xf_mem_len = xf_mem_n
            .checked_mul(4)
            .ok_or_else(|| format!("truncated block at {xf_mem_at:#x}"))?;
        let xf_reg_at = u64_at(48)?;
        let xf_reg_n = usize::try_from(u32_at(56)?)
            .map_err(|_| format!("truncated block at {xf_reg_at:#x}"))?;
        let xf_reg_len = xf_reg_n
            .checked_mul(4)
            .ok_or_else(|| format!("truncated block at {xf_reg_at:#x}"))?;
        let xf_total = XF_MEM_WORDS
            .checked_add(xf_reg_n)
            .ok_or_else(|| "decoded FIFO log exceeds size budget".to_owned())?;
        account(
            xf_total
                .checked_mul(4)
                .ok_or_else(|| "decoded FIFO log exceeds size budget".to_owned())?,
        )?;
        let xf_mem_bytes = slice(xf_mem_at, xf_mem_len)?;
        let xf_reg_bytes = slice(xf_reg_at, xf_reg_len)?;
        let mut xf = Vec::with_capacity(xf_total);
        // `State::load` reads XF registers starting at index `0x1000`, so always cap the XF memory
        // section to `0x1000` words and zero-pad shorter blocks to `0x1000`.
        let xf_mem_copy_bytes = xf_mem_n.min(XF_MEM_WORDS) * 4;
        xf.extend(
            xf_mem_bytes[..xf_mem_copy_bytes]
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| u32::from_le_bytes(*b)),
        );
        xf.resize(XF_MEM_WORDS, 0);
        xf.extend(
            xf_reg_bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| u32::from_le_bytes(*b)),
        );
        let frame_list = offset(u64_at(60)?)?;
        let count = usize::try_from(u32_at(68)?).map_err(|_| "truncated frame table".to_owned())?;
        let max_frames = bytes.len().saturating_sub(frame_list) / FRAME_INFO_SIZE as usize;
        if count > max_frames {
            return Err("truncated frame table".to_owned());
        }
        account(
            count
                .checked_mul(std::mem::size_of::<FrameData>())
                .ok_or_else(|| "decoded FIFO log exceeds size budget".to_owned())?,
        )?;
        let tmem_len = usize::try_from(u32_at(84)?).map_err(|_| "truncated tmem".to_owned())?;
        account(tmem_len)?;
        let tmem = slice(u64_at(76)?, tmem_len)?.to_vec();
        let mut frames = Vec::with_capacity(count);
        for i in 0..count {
            let info = i
                .checked_mul(FRAME_INFO_SIZE as usize)
                .and_then(|d| frame_list.checked_add(d))
                .ok_or_else(|| format!("truncated frame info {i}"))?;
            let fifo_len =
                usize::try_from(u32_at(info.checked_add(8).ok_or("truncated frame info")?)?)
                    .map_err(|_| "truncated fifo".to_owned())?;
            account(fifo_len)?;
            let fifo = slice(u64_at(info)?, fifo_len)?.to_vec();
            let table = offset(u64_at(info.checked_add(20).ok_or("truncated frame info")?)?)?;
            let update_count =
                usize::try_from(u32_at(info.checked_add(28).ok_or("truncated frame info")?)?)
                    .map_err(|_| "truncated updates".to_owned())?;
            let max_updates = bytes.len().saturating_sub(table) / UPDATE_SIZE as usize;
            if update_count > max_updates {
                return Err("truncated updates".to_owned());
            }
            account(
                update_count
                    .checked_mul(std::mem::size_of::<MemoryUpdate>())
                    .ok_or_else(|| "decoded FIFO log exceeds size budget".to_owned())?,
            )?;
            let mut updates = Vec::with_capacity(update_count);
            for k in 0..update_count {
                let e = k
                    .checked_mul(UPDATE_SIZE as usize)
                    .and_then(|d| table.checked_add(d))
                    .ok_or_else(|| format!("truncated update {k}"))?;
                let data_len =
                    usize::try_from(u32_at(e.checked_add(16).ok_or("truncated update")?)?)
                        .map_err(|_| "truncated update data".to_owned())?;
                account(data_len)?;
                updates.push(MemoryUpdate {
                    position: u32_at(e)?,
                    address: u32_at(e.checked_add(4).ok_or("truncated update")?)?,
                    data: slice(
                        u64_at(e.checked_add(8).ok_or("truncated update")?)?,
                        data_len,
                    )?
                    .to_vec(),
                });
            }
            frames.push(FrameData { fifo, updates });
        }
        Ok(File {
            bp,
            cp,
            xf,
            tmem,
            frames,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corrupt_offsets_return_err_instead_of_panicking() {
        let mut buf = vec![0u8; 96];
        buf[0..4].copy_from_slice(&FILE_ID.to_le_bytes());
        // Huge offset and word count that would overflow `at as usize + len`.
        buf[12..20].copy_from_slice(&u64::MAX.to_le_bytes());
        buf[20..24].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(File::read(&buf).is_err());
    }

    #[test]
    fn overlapping_fifo_ranges_reject_memory_amplification() {
        // 32 frame info entries all pointing at the same 4096-byte FIFO slice:
        // total decoded bytes (128 KiB) >> 4x input size (~5.5 KiB).
        let payload_offset: u64 = 96;
        let payload_len: u32 = 4096;
        let frame_list_offset: u64 = payload_offset + u64::from(payload_len);
        let frame_count: u32 = 32;
        let mut buf =
            vec![0u8; frame_list_offset as usize + frame_count as usize * FRAME_INFO_SIZE as usize];
        buf[0..4].copy_from_slice(&FILE_ID.to_le_bytes());
        buf[60..68].copy_from_slice(&frame_list_offset.to_le_bytes());
        buf[68..72].copy_from_slice(&frame_count.to_le_bytes());
        for i in 0..frame_count as usize {
            let info = frame_list_offset as usize + i * FRAME_INFO_SIZE as usize;
            buf[info..info + 8].copy_from_slice(&payload_offset.to_le_bytes());
            buf[info + 8..info + 12].copy_from_slice(&payload_len.to_le_bytes());
        }
        let Err(err) = File::read(&buf) else {
            panic!("overlapping FIFO amplification must be rejected");
        };
        assert!(err.contains("size budget"), "unexpected error: {err}");
    }

    #[test]
    fn overlapping_zero_payload_update_tables_reject_memory_amplification() {
        // 256 frames each pointing at the same 256-entry zero-payload update table:
        // 65,536 `MemoryUpdate` structs (~2 MiB) from ~25 KiB of input.
        let update_table_offset: u64 = 96;
        let update_count: u32 = 256;
        let frame_list_offset: u64 = update_table_offset + u64::from(update_count) * UPDATE_SIZE;
        let frame_count: u32 = 256;
        let mut buf =
            vec![0u8; frame_list_offset as usize + frame_count as usize * FRAME_INFO_SIZE as usize];
        buf[0..4].copy_from_slice(&FILE_ID.to_le_bytes());
        buf[60..68].copy_from_slice(&frame_list_offset.to_le_bytes());
        buf[68..72].copy_from_slice(&frame_count.to_le_bytes());
        for i in 0..frame_count as usize {
            let info = frame_list_offset as usize + i * FRAME_INFO_SIZE as usize;
            buf[info + 20..info + 28].copy_from_slice(&update_table_offset.to_le_bytes());
            buf[info + 28..info + 32].copy_from_slice(&update_count.to_le_bytes());
        }
        let Err(err) = File::read(&buf) else {
            panic!("overlapping update-table amplification must be rejected");
        };
        assert!(err.contains("size budget"), "unexpected error: {err}");
    }

    #[test]
    fn oversized_xf_memory_does_not_shift_xf_registers() {
        let xf_mem_words: u32 = 0x1001;
        let xf_reg_words: u32 = 4;
        let xf_mem_offset: u64 = 96;
        let xf_reg_offset: u64 = xf_mem_offset + u64::from(xf_mem_words) * 4;
        let total_len = (xf_reg_offset + u64::from(xf_reg_words) * 4) as usize;
        let mut buf = vec![0u8; total_len];
        buf[0..4].copy_from_slice(&FILE_ID.to_le_bytes());
        buf[36..44].copy_from_slice(&xf_mem_offset.to_le_bytes());
        buf[44..48].copy_from_slice(&xf_mem_words.to_le_bytes());
        buf[48..56].copy_from_slice(&xf_reg_offset.to_le_bytes());
        buf[56..60].copy_from_slice(&xf_reg_words.to_le_bytes());
        // Sentinel in extra word 0x1000 of XF memory vs actual register 0..3.
        let extra_at = xf_mem_offset as usize + 0x1000 * 4;
        buf[extra_at..extra_at + 4].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
        for i in 0..xf_reg_words as usize {
            let at = xf_reg_offset as usize + i * 4;
            buf[at..at + 4].copy_from_slice(&(0x1111_0000u32 + i as u32).to_le_bytes());
        }
        let file = File::read(&buf).expect("valid DFF with oversized XF memory");
        assert_eq!(file.xf.len(), 0x1000 + xf_reg_words as usize);
        assert_eq!(file.xf[0x1000], 0x1111_0000);
        assert_eq!(file.xf[0x1003], 0x1111_0003);
    }

    #[test]
    fn from_state_emits_pending_bp_mask_and_skips_unmasked() {
        struct NoMem;
        impl crate::Memory for NoMem {
            fn read(&self, _: u32, out: &mut [u8]) {
                out.fill(0);
            }
        }
        let s = crate::State::new();
        let unmasked = Log::from_state(&s);
        assert!(unmasked.current.fifo.is_empty());

        // Pending BP_MASK (0x0000_00FF) AND both TEV color/konst banks on BP 0xE0 must survive
        // capture and replay into a fresh State.
        let mut s = crate::State::load(&[0x00AB_CDEF; 256], &[0; 256], &[0; 0x1058], &[]);
        let mut out = Vec::new();
        // Write color bank (bit 23 = 0) then konst bank (bit 23 = 1) on BP 0xE0.
        s.feed(&NoMem, &[0x61, 0xE0, 0x00, 0x12, 0x34], &mut out, false);
        s.feed(&NoMem, &[0x61, 0xE0, 0x80, 0x56, 0x78], &mut out, false);
        s.feed(&NoMem, &[0x61, 0xFE, 0x00, 0x00, 0xFF], &mut out, false);
        assert_eq!(s.color_ra[0], 0x0000_1234);
        assert_eq!(s.konst_ra[0], 0x0000_5678);
        assert_eq!(s.bp_mask(), 0x0000_00FF);
        let mut log = Log::from_state(&s);
        log.fifo(&[0x61, 0x40, 0x12, 0x34, 0x56]);
        log.end_frame(0, 0);
        let mut encoded = Vec::new();
        log.save(&mut std::io::Cursor::new(&mut encoded))
            .expect("save DFF");
        let decoded = File::read(&encoded).expect("valid DFF");
        assert_eq!(decoded.frames.len(), 1);
        // Replaying into a fresh State verifies both TEV banks on 0xE0 and the masked BP 0x40
        // write match the live capture state.
        let mut replay = crate::State::load(&decoded.bp, &decoded.cp, &decoded.xf, &decoded.tmem);
        replay.feed(&NoMem, &decoded.frames[0].fifo, &mut out, false);
        assert_eq!(replay.color_ra[0], 0x0000_1234);
        assert_eq!(replay.konst_ra[0], 0x0000_5678);
        assert_eq!(replay.bp[0xE0], s.bp[0xE0]);
        assert_eq!(replay.bp[0x40], 0x00AB_CD56);
    }
}
