//! HAL's JPEG decoder (`sysdolphin/baselib/hsd_3B5C.c`), which the album decodes a snapshot
//! read from the card with (`lbSnap_8001DE8C`): the counterpart of [`super::jpeg`]'s encoder.
//! It reads the two quantization tables and the frame's size from the stream, ignores its
//! Huffman tables for its own (the standard ones), and writes each 16 by 16 macroblock into a
//! GX RGB565 image as it decodes it.
//!
//! Its statics are state: the quantization tables it reads go into the start of its tables
//! (`lbl_80431090`, 0x01s at boot), and its work area (`hsd_804D2E70`'s blocks and DCs) and
//! bit reader (`hsd_804D79B8` to `hsd_804D79C8`) keep what the last decode left. A stream that
//! ends early stops the decode where it was (the original's `longjmp`), the image keeping the
//! macroblocks written so far.

use gekko_fp as fp;

/// `lbl_80431090` (0x5A8 bytes: the quantization tables, the DC values 0 to 11, then each
/// component's AC codes, lengths and values), and the tables after it in memory as the
/// decoder may read on past them: the zigzag order (`lbl_80431638`) and the DC codes and
/// lengths (`lbl_80431678` to `lbl_804316B4`).
#[rustfmt::skip]
const TABLES: [u8; 0x630] = [
    0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
    0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
    0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
    0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
    0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
    0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
    0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
    0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x00, 0x00, 0x00, 0x01,
    0x00, 0x04, 0x00, 0x0A, 0x00, 0x0B, 0x00, 0x0C, 0x00, 0x1A, 0x00, 0x1B, 0x00, 0x1C, 0x00, 0x3A,
    0x00, 0x3B, 0x00, 0x78, 0x00, 0x79, 0x00, 0x7A, 0x00, 0x7B, 0x00, 0xF8, 0x00, 0xF9, 0x00, 0xFA,
    0x01, 0xF6, 0x01, 0xF7, 0x01, 0xF8, 0x01, 0xF9, 0x01, 0xFA, 0x03, 0xF6, 0x03, 0xF7, 0x03, 0xF8,
    0x03, 0xF9, 0x03, 0xFA, 0x07, 0xF6, 0x07, 0xF7, 0x07, 0xF8, 0x07, 0xF9, 0x0F, 0xF4, 0x0F, 0xF5,
    0x0F, 0xF6, 0x0F, 0xF7, 0x7F, 0xC0, 0xFF, 0x82, 0xFF, 0x83, 0xFF, 0x84, 0xFF, 0x85, 0xFF, 0x86,
    0xFF, 0x87, 0xFF, 0x88, 0xFF, 0x89, 0xFF, 0x8A, 0xFF, 0x8B, 0xFF, 0x8C, 0xFF, 0x8D, 0xFF, 0x8E,
    0xFF, 0x8F, 0xFF, 0x90, 0xFF, 0x91, 0xFF, 0x92, 0xFF, 0x93, 0xFF, 0x94, 0xFF, 0x95, 0xFF, 0x96,
    0xFF, 0x97, 0xFF, 0x98, 0xFF, 0x99, 0xFF, 0x9A, 0xFF, 0x9B, 0xFF, 0x9C, 0xFF, 0x9D, 0xFF, 0x9E,
    0xFF, 0x9F, 0xFF, 0xA0, 0xFF, 0xA1, 0xFF, 0xA2, 0xFF, 0xA3, 0xFF, 0xA4, 0xFF, 0xA5, 0xFF, 0xA6,
    0xFF, 0xA7, 0xFF, 0xA8, 0xFF, 0xA9, 0xFF, 0xAA, 0xFF, 0xAB, 0xFF, 0xAC, 0xFF, 0xAD, 0xFF, 0xAE,
    0xFF, 0xAF, 0xFF, 0xB0, 0xFF, 0xB1, 0xFF, 0xB2, 0xFF, 0xB3, 0xFF, 0xB4, 0xFF, 0xB5, 0xFF, 0xB6,
    0xFF, 0xB7, 0xFF, 0xB8, 0xFF, 0xB9, 0xFF, 0xBA, 0xFF, 0xBB, 0xFF, 0xBC, 0xFF, 0xBD, 0xFF, 0xBE,
    0xFF, 0xBF, 0xFF, 0xC0, 0xFF, 0xC1, 0xFF, 0xC2, 0xFF, 0xC3, 0xFF, 0xC4, 0xFF, 0xC5, 0xFF, 0xC6,
    0xFF, 0xC7, 0xFF, 0xC8, 0xFF, 0xC9, 0xFF, 0xCA, 0xFF, 0xCB, 0xFF, 0xCC, 0xFF, 0xCD, 0xFF, 0xCE,
    0xFF, 0xCF, 0xFF, 0xD0, 0xFF, 0xD1, 0xFF, 0xD2, 0xFF, 0xD3, 0xFF, 0xD4, 0xFF, 0xD5, 0xFF, 0xD6,
    0xFF, 0xD7, 0xFF, 0xD8, 0xFF, 0xD9, 0xFF, 0xDA, 0xFF, 0xDB, 0xFF, 0xDC, 0xFF, 0xDD, 0xFF, 0xDE,
    0xFF, 0xDF, 0xFF, 0xE0, 0xFF, 0xE1, 0xFF, 0xE2, 0xFF, 0xE3, 0xFF, 0xE4, 0xFF, 0xE5, 0xFF, 0xE6,
    0xFF, 0xE7, 0xFF, 0xE8, 0xFF, 0xE9, 0xFF, 0xEA, 0xFF, 0xEB, 0xFF, 0xEC, 0xFF, 0xED, 0xFF, 0xEE,
    0xFF, 0xEF, 0xFF, 0xF0, 0xFF, 0xF1, 0xFF, 0xF2, 0xFF, 0xF3, 0xFF, 0xF4, 0xFF, 0xF5, 0xFF, 0xF6,
    0xFF, 0xF7, 0xFF, 0xF8, 0xFF, 0xF9, 0xFF, 0xFA, 0xFF, 0xFB, 0xFF, 0xFC, 0xFF, 0xFD, 0xFF, 0xFE,
    0x02, 0x02, 0x03, 0x04, 0x04, 0x04, 0x05, 0x05, 0x05, 0x06, 0x06, 0x07, 0x07, 0x07, 0x07, 0x08,
    0x08, 0x08, 0x09, 0x09, 0x09, 0x09, 0x09, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0B, 0x0B, 0x0B, 0x0B,
    0x0C, 0x0C, 0x0C, 0x0C, 0x0F, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10,
    0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10,
    0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10,
    0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10,
    0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10,
    0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10,
    0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10,
    0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10,
    0x10, 0x10, 0x00, 0x00, 0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06,
    0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08, 0x23, 0x42, 0xB1, 0xC1,
    0x15, 0x52, 0xD1, 0xF0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0A, 0x16, 0x17, 0x18, 0x19, 0x1A,
    0x25, 0x26, 0x27, 0x28, 0x29, 0x2A, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45,
    0x46, 0x47, 0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65,
    0x66, 0x67, 0x68, 0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x83, 0x84, 0x85,
    0x86, 0x87, 0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3,
    0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA,
    0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8,
    0xD9, 0xDA, 0xE1, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF1, 0xF2, 0xF3, 0xF4,
    0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA, 0x00, 0x00, 0x02, 0x02, 0x03, 0x04, 0x04, 0x05, 0x05, 0x05,
    0x05, 0x06, 0x06, 0x06, 0x06, 0x07, 0x07, 0x07, 0x08, 0x08, 0x08, 0x08, 0x09, 0x09, 0x09, 0x09,
    0x09, 0x09, 0x09, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0B, 0x0B, 0x0B, 0x0B, 0x0C, 0x0C, 0x0C, 0x0C,
    0x0E, 0x0F, 0x0F, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10,
    0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10,
    0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10,
    0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10,
    0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10,
    0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10,
    0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10,
    0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01,
    0x00, 0x04, 0x00, 0x0A, 0x00, 0x0B, 0x00, 0x18, 0x00, 0x19, 0x00, 0x1A, 0x00, 0x1B, 0x00, 0x38,
    0x00, 0x39, 0x00, 0x3A, 0x00, 0x3B, 0x00, 0x78, 0x00, 0x79, 0x00, 0x7A, 0x00, 0xF6, 0x00, 0xF7,
    0x00, 0xF8, 0x00, 0xF9, 0x01, 0xF4, 0x01, 0xF5, 0x01, 0xF6, 0x01, 0xF7, 0x01, 0xF8, 0x01, 0xF9,
    0x01, 0xFA, 0x03, 0xF6, 0x03, 0xF7, 0x03, 0xF8, 0x03, 0xF9, 0x03, 0xFA, 0x07, 0xF6, 0x07, 0xF7,
    0x07, 0xF8, 0x07, 0xF9, 0x0F, 0xF4, 0x0F, 0xF5, 0x0F, 0xF6, 0x0F, 0xF7, 0x3F, 0xE0, 0x7F, 0xC2,
    0x7F, 0xC3, 0xFF, 0x88, 0xFF, 0x89, 0xFF, 0x8A, 0xFF, 0x8B, 0xFF, 0x8C, 0xFF, 0x8D, 0xFF, 0x8E,
    0xFF, 0x8F, 0xFF, 0x90, 0xFF, 0x91, 0xFF, 0x92, 0xFF, 0x93, 0xFF, 0x94, 0xFF, 0x95, 0xFF, 0x96,
    0xFF, 0x97, 0xFF, 0x98, 0xFF, 0x99, 0xFF, 0x9A, 0xFF, 0x9B, 0xFF, 0x9C, 0xFF, 0x9D, 0xFF, 0x9E,
    0xFF, 0x9F, 0xFF, 0xA0, 0xFF, 0xA1, 0xFF, 0xA2, 0xFF, 0xA3, 0xFF, 0xA4, 0xFF, 0xA5, 0xFF, 0xA6,
    0xFF, 0xA7, 0xFF, 0xA8, 0xFF, 0xA9, 0xFF, 0xAA, 0xFF, 0xAB, 0xFF, 0xAC, 0xFF, 0xAD, 0xFF, 0xAE,
    0xFF, 0xAF, 0xFF, 0xB0, 0xFF, 0xB1, 0xFF, 0xB2, 0xFF, 0xB3, 0xFF, 0xB4, 0xFF, 0xB5, 0xFF, 0xB6,
    0xFF, 0xB7, 0xFF, 0xB8, 0xFF, 0xB9, 0xFF, 0xBA, 0xFF, 0xBB, 0xFF, 0xBC, 0xFF, 0xBD, 0xFF, 0xBE,
    0xFF, 0xBF, 0xFF, 0xC0, 0xFF, 0xC1, 0xFF, 0xC2, 0xFF, 0xC3, 0xFF, 0xC4, 0xFF, 0xC5, 0xFF, 0xC6,
    0xFF, 0xC7, 0xFF, 0xC8, 0xFF, 0xC9, 0xFF, 0xCA, 0xFF, 0xCB, 0xFF, 0xCC, 0xFF, 0xCD, 0xFF, 0xCE,
    0xFF, 0xCF, 0xFF, 0xD0, 0xFF, 0xD1, 0xFF, 0xD2, 0xFF, 0xD3, 0xFF, 0xD4, 0xFF, 0xD5, 0xFF, 0xD6,
    0xFF, 0xD7, 0xFF, 0xD8, 0xFF, 0xD9, 0xFF, 0xDA, 0xFF, 0xDB, 0xFF, 0xDC, 0xFF, 0xDD, 0xFF, 0xDE,
    0xFF, 0xDF, 0xFF, 0xE0, 0xFF, 0xE1, 0xFF, 0xE2, 0xFF, 0xE3, 0xFF, 0xE4, 0xFF, 0xE5, 0xFF, 0xE6,
    0xFF, 0xE7, 0xFF, 0xE8, 0xFF, 0xE9, 0xFF, 0xEA, 0xFF, 0xEB, 0xFF, 0xEC, 0xFF, 0xED, 0xFF, 0xEE,
    0xFF, 0xEF, 0xFF, 0xF0, 0xFF, 0xF1, 0xFF, 0xF2, 0xFF, 0xF3, 0xFF, 0xF4, 0xFF, 0xF5, 0xFF, 0xF6,
    0xFF, 0xF7, 0xFF, 0xF8, 0xFF, 0xF9, 0xFF, 0xFA, 0xFF, 0xFB, 0xFF, 0xFC, 0xFF, 0xFD, 0xFF, 0xFE,
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71,
    0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xA1, 0xB1, 0xC1, 0x09, 0x23, 0x33, 0x52, 0xF0,
    0x15, 0x62, 0x72, 0xD1, 0x0A, 0x16, 0x24, 0x34, 0xE1, 0x25, 0xF1, 0x17, 0x18, 0x19, 0x1A, 0x26,
    0x27, 0x28, 0x29, 0x2A, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
    0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
    0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
    0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5,
    0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3,
    0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA,
    0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8,
    0xF9, 0xFA, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x08, 0x10, 0x09, 0x02, 0x03, 0x0A,
    0x11, 0x18, 0x20, 0x19, 0x12, 0x0B, 0x04, 0x05, 0x0C, 0x13, 0x1A, 0x21, 0x28, 0x30, 0x29, 0x22,
    0x1B, 0x14, 0x0D, 0x06, 0x07, 0x0E, 0x15, 0x1C, 0x23, 0x2A, 0x31, 0x38, 0x39, 0x32, 0x2B, 0x24,
    0x1D, 0x16, 0x0F, 0x17, 0x1E, 0x25, 0x2C, 0x33, 0x3A, 0x3B, 0x34, 0x2D, 0x26, 0x1F, 0x27, 0x2E,
    0x35, 0x3C, 0x3D, 0x36, 0x2F, 0x37, 0x3E, 0x3F, 0x00, 0x00, 0x00, 0x02, 0x00, 0x03, 0x00, 0x04,
    0x00, 0x05, 0x00, 0x06, 0x00, 0x0E, 0x00, 0x1E, 0x00, 0x3E, 0x00, 0x7E, 0x00, 0xFE, 0x01, 0xFE,
    0x02, 0x03, 0x03, 0x03, 0x03, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x00, 0x00, 0x00, 0x01,
    0x00, 0x02, 0x00, 0x06, 0x00, 0x0E, 0x00, 0x1E, 0x00, 0x3E, 0x00, 0x7E, 0x00, 0xFE, 0x01, 0xFE,
    0x03, 0xFE, 0x07, 0xFE, 0x02, 0x02, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B,
];

/// Offsets in [`TABLES`]: the zigzag order, the DC values, codes and lengths, and the AC
/// codes, lengths and values of the luma (0) and chroma (1).
const ZIGZAG: usize = 0x5A8;
const DC_VALUES: usize = 0x80;
const DC_CODES: [usize; 2] = [0x5E8, 0x60C];
const DC_LENGTHS: [usize; 2] = [0x600, 0x624];
const AC_CODES: [usize; 2] = [0x8C, 0x3BC];
const AC_LENGTHS: [usize; 2] = [0x1D0, 0x318];
const AC_VALUES: [usize; 2] = [0x274, 0x500];

/// The decoder's state between decodes: the quantization tables at the start of
/// `lbl_80431090` (luma, then chroma, in natural order), the work area (`hsd_804D2E70`'s
/// `JpegWorkData` past its `jmp_buf`, which only its own `longjmp` reads: the macroblock's four
/// luma blocks, Cb and Cr, the block's coefficients and each component's last DC), and the
/// bit reader: the next byte's offset in the stream (`hsd_804D79B8` less `hsd_804D79BC`), the
/// stream's size (`hsd_804D79C0`), the bits left in the byte (`hsd_804D79C4`) and the byte
/// (`hsd_804D79C8`).
#[derive(melee_derive::CloneFrom, Debug, PartialEq, Eq, melee_derive::StateEq)]
pub struct Decoder {
    /// Where the last stream lay (`hsd_804D79BC`), the caller's to set.
    pub start: u32,
    pub quant: Vec<u8>,
    pub luma: Vec<i32>,
    pub cb: Vec<i32>,
    pub cr: Vec<i32>,
    pub coef: Vec<i32>,
    pub prev_dc: [i32; 3],
    pub next: u32,
    pub size: i32,
    pub bits_left: i32,
    pub byte: u8,
}

impl Default for Decoder {
    /// As the boot leaves it: the tables' 0x01s, the rest zero (`.bss`).
    fn default() -> Decoder {
        Decoder {
            start: 0,
            quant: vec![1; 0x80],
            luma: vec![0; 0x100],
            cb: vec![0; 0x40],
            cr: vec![0; 0x40],
            coef: vec![0; 0x40],
            prev_dc: [0; 3],
            next: 0,
            size: 0,
            bits_left: 0,
            byte: 0,
        }
    }
}

/// The stream ran out or broke: the original's `longjmp` back to the decode's start.
struct Stop;

/// `slw`: a shift by a register's low six bits, 0 from 32 on.
fn slw(x: i32, n: i32) -> i32 {
    let n = n as u32 & 0x3F;
    if n >= 32 { 0 } else { x << n }
}

/// A run of the decoder over a stream: `src(i)` is the stream's byte `i` (its size and the
/// byte past it, which the readers may look at), `dst` the image.
struct Run<'a, F: FnMut(u32) -> Option<u8>> {
    d: &'a mut Decoder,
    src: F,
    dst: &'a mut [u8],
    /// The stream's width once read, and the macroblocks stored.
    width: i32,
    stored: u32,
    /// When true (`decode_counted_checked`), malformed run counts / out-of-range table or
    /// coefficient indices return `Err(Stop)` instead of calling `unported_call`.
    checked: bool,
}

impl<F: FnMut(u32) -> Option<u8>> Run<'_, F> {
    fn read(&mut self, at: u32) -> Result<u8, Stop> {
        (self.src)(at).ok_or(Stop)
    }

    /// A table byte, `lbl_80431090` and what follows it.
    fn table(&self, at: usize) -> u8 {
        if at < 0x80 {
            return self.d.quant[at];
        }
        match TABLES.get(at) {
            Some(&b) => b,
            None => crate::game::code::unported_call(&format!(
                "the JPEG decoder's tables read past lbl_804316B4 ({:#010x})",
                0x8043_1090 + at as u32
            )),
        }
    }

    fn table_u16(&self, at: usize) -> u16 {
        u16::from_be_bytes([self.table(at), self.table(at + 1)])
    }

    /// `hsd_803B5C4C`: `count` bits from the stream, high first, a 0xFF byte taking its
    /// stuffed zero with it; past the stream's end, or a 0xFF followed by anything but zero,
    /// stops the decode. A count of zero reads on until the stream ends.
    #[doc(alias = "hsd_803B5C4C")]
    fn bits(&mut self, count: i32) -> Result<i32, Stop> {
        let mut count = count as u32;
        let mut bits = 0i32;
        loop {
            if self.d.bits_left == 0 {
                self.d.bits_left = 8;
                if i64::from(self.d.next) >= i64::from(self.d.size) {
                    return Err(Stop);
                }
                let b = self.read(self.d.next)?;
                self.d.next += 1;
                self.d.byte = b;
                if b == 0xFF {
                    if self.read(self.d.next)? != 0 {
                        return Err(Stop);
                    }
                    if i64::from(self.d.next) >= i64::from(self.d.size) {
                        return Err(Stop);
                    }
                    self.d.next += 1;
                }
            }
            bits = bits.wrapping_mul(2);
            if i32::from(self.d.byte) & slw(1, self.d.bits_left - 1) != 0 {
                bits |= 1;
            }
            count = count.wrapping_sub(1);
            self.d.bits_left -= 1;
            if count == 0 {
                return Ok(bits);
            }
        }
    }

    /// `hsd_803B5D70`: a Huffman code of component `component`'s DC (`ac` false) or AC table,
    /// read a bit at a time and matched against the codes of each length in turn: its value,
    /// or 0 past 16 bits.
    #[doc(alias = "hsd_803B5D70")]
    fn huffman(&mut self, ac: bool, component: i32) -> Result<i32, Stop> {
        let k = usize::from(component != 0);
        let (codes, lengths, values) = if ac {
            (AC_CODES[k], AC_LENGTHS[k], AC_VALUES[k])
        } else {
            (DC_CODES[k], DC_LENGTHS[k], DC_VALUES)
        };
        let mut i = 0usize;
        let mut code = 0i32;
        let mut length = 1i32;
        loop {
            code = code.wrapping_mul(2) | self.bits(1)?;
            loop {
                if length == i32::from(self.table(lengths + i)) {
                    if code == i32::from(self.table_u16(codes + 2 * i)) {
                        return Ok(i32::from(self.table(values + i)));
                    }
                    i += 1;
                    continue;
                }
                length += 1;
                if length <= 16 {
                    break;
                }
                return Ok(0);
            }
        }
    }

    /// The coefficient at zigzag place `i`: past the block's 64 places a broken stream reads
    /// on into the DC tables after the order.
    fn zigzag(&self, i: i32) -> Result<usize, Stop> {
        if self.checked {
            let off = usize::try_from(i)
                .ok()
                .and_then(|idx| ZIGZAG.checked_add(idx))
                .ok_or(Stop)?;
            return TABLES.get(off).map(|&b| usize::from(b)).ok_or(Stop);
        }
        Ok(usize::from(self.table(ZIGZAG + i as usize)))
    }

    /// Coefficient `z` set: past the block, the work area's last DCs follow it.
    fn set_coef(&mut self, z: usize, v: i32) -> Result<(), Stop> {
        match z {
            0..0x40 => self.d.coef[z] = v,
            0x40..0x43 => self.d.prev_dc[z - 0x40] = v,
            _ if self.checked => return Err(Stop),
            _ => crate::game::code::unported_call(&format!(
                "a JPEG block's coefficient {z} (past the decoder's work area)"
            )),
        }
        Ok(())
    }

    /// `hsd_803B5EA0`: a block of component `component` into the coefficients: its DC added
    /// to the component's last, then each run of zeros and value in zigzag order to the
    /// block's end or an end of block.
    #[doc(alias = "hsd_803B5EA0")]
    fn block(&mut self, component: i32) -> Result<(), Stop> {
        let c = component as usize;
        let size = self.huffman(false, component)?;
        let dc = if size > 0 {
            let mut v = self.bits(size)?;
            if v & slw(1, size - 1) == 0 {
                v = v.wrapping_sub(slw(1, size).wrapping_sub(1));
            }
            v
        } else {
            0
        };
        self.d.prev_dc[c] = self.d.prev_dc[c].wrapping_add(dc);
        self.d.coef[0] = self.d.prev_dc[c];
        let mut i = 1i32;
        while i < 64 {
            let run = self.huffman(true, component)?;
            if run == 0 {
                while i < 64 {
                    let z = self.zigzag(i)?;
                    self.set_coef(z, 0)?;
                    i += 1;
                }
                return Ok(());
            }
            let mut zeros = self.bits(run)?.wrapping_sub(1) as u32;
            while zeros != 0 {
                zeros -= 1;
                let z = self.zigzag(i)?;
                self.set_coef(z, 0)?;
                i += 1;
            }
            let size = self.huffman(true, component)?;
            let mut v = self.bits(size)?;
            if v & slw(1, size - 1) == 0 {
                v = v.wrapping_sub(slw(1, size).wrapping_sub(1));
            }
            let z = self.zigzag(i)?;
            i += 1;
            self.set_coef(z, v)?;
        }
        Ok(())
    }

    /// The marker `marker` found from the reader's place on, a byte at a time, the reader left
    /// on it; none before the stream's end stops the decode.
    fn find(&mut self, marker: u16) -> Result<(), Stop> {
        loop {
            let at = self.d.next;
            let b0 = self.read(at)?;
            let b1 = self.read(at.checked_add(1).ok_or(Stop)?)?;
            if u16::from_be_bytes([b0, b1]) == marker {
                return Ok(());
            }
            self.d.next += 1;
            if i64::from(self.d.next) >= i64::from(self.d.size) {
                return Err(Stop);
            }
        }
    }

    /// A quantization table's 64 bytes, in zigzag order, into table `table` (0 luma, 1
    /// chroma) in natural order.
    fn quant_table(&mut self, table: usize) -> Result<(), Stop> {
        self.d.next = self.d.next.checked_add(5).ok_or(Stop)?;
        for i in 0..64 {
            let b = self.read(self.d.next)?;
            self.d.next = self.d.next.checked_add(1).ok_or(Stop)?;
            let z = usize::from(self.table(ZIGZAG + i));
            self.d.quant[table * 0x40 + z] = b;
        }
        Ok(())
    }

    /// The coefficients dequantized by table `table` into a block, then its inverse DCT.
    fn dequantize(&self, table: usize) -> [i32; 64] {
        let mut block = [0i32; 64];
        for (i, o) in block.iter_mut().enumerate() {
            *o = self.d.coef[i].wrapping_mul(i32::from(self.d.quant[table * 0x40 + i]));
        }
        block
    }

    fn decode(&mut self) -> Result<i32, Stop> {
        self.find(0xFFDB)?;
        self.quant_table(0)?;
        self.find(0xFFDB)?;
        self.quant_table(1)?;
        self.find(0xFFC0)?;
        self.d.next = self.d.next.checked_add(5).ok_or(Stop)?;
        let at = self.d.next;
        let height = i32::from(u16::from_be_bytes([
            self.read(at)?,
            self.read(at.checked_add(1).ok_or(Stop)?)?,
        ]));
        self.d.next = self.d.next.checked_add(2).ok_or(Stop)?;
        let at = self.d.next;
        let width = i32::from(u16::from_be_bytes([
            self.read(at)?,
            self.read(at.checked_add(1).ok_or(Stop)?)?,
        ]));
        self.d.next = self.d.next.checked_add(12).ok_or(Stop)?;
        // Reject dimensions whose tiled RGB565 footprint exceeds the output buffer so a corrupt
        // header produces a normal decode failure rather than panicking mid-store.
        let aligned_w = u64::from(width as u32).div_ceil(16) * 16;
        let aligned_h = u64::from(height as u32).div_ceil(16) * 16;
        if aligned_w
            .checked_mul(aligned_h)
            .and_then(|px| px.checked_mul(2))
            .is_none_or(|bytes| bytes > self.dst.len() as u64)
        {
            return Err(Stop);
        }
        self.width = width;
        self.find(0xFFDA)?;
        self.d.next = self.d.next.checked_add(14).ok_or(Stop)?;
        let mut y = 0;
        while y < height {
            let mut x = 0;
            while x < width {
                for k in 0..4 {
                    self.block(0)?;
                    let mut b = self.dequantize(0);
                    self.d.luma[64 * k..64 * (k + 1)].copy_from_slice(&b);
                    idct(&mut b);
                    self.d.luma[64 * k..64 * (k + 1)].copy_from_slice(&b);
                }
                self.block(1)?;
                let mut b = self.dequantize(1);
                self.d.cb.copy_from_slice(&b);
                idct(&mut b);
                self.d.cb.copy_from_slice(&b);
                self.block(2)?;
                let mut b = self.dequantize(1);
                self.d.cr.copy_from_slice(&b);
                idct(&mut b);
                self.d.cr.copy_from_slice(&b);
                self.store(x, y, width);
                self.stored += 1;
                x += 16;
            }
            y += 16;
        }
        Ok(width.wrapping_mul(height).wrapping_mul(2))
    }

    /// `fn_803B6820`: the macroblock at (`x`, `y`) into the image, `width` wide in GX's 4 by 4
    /// tiles: the luma back up by 128, each pixel's colour from its luma and the chroma of its
    /// 2 by 2 group.
    #[doc(alias = "fn_803B6820")]
    fn store(&mut self, x: i32, y: i32, width: i32) {
        for v in self.d.luma.iter_mut() {
            *v = v.wrapping_add(0x80);
        }
        let aligned = ((width + 15) / 16) << 4;
        for group_y in 0..2 {
            let mut out = (x / 4) * 16 + (aligned << 2) * (y / 4 + group_y);
            for group_x in 0..2 {
                for tile_y in 0..4 {
                    for tile_x in 0..4 {
                        let chroma = (tile_x >> 1) + group_y * 16 + group_x * 2 + (tile_y & 2) * 4;
                        let luma = (group_x * 4 + (group_y * 4 + tile_y) * 8 + tile_x) as usize;
                        for block in 0..4 {
                            let lum = self.d.luma[luma + 64 * block as usize];
                            let c = (chroma + (block % 2) * 4 + (block / 2) * 32) as usize;
                            let (cr, cb) = (self.d.cr[c], self.d.cb[c]);
                            let at = out + ((block & 1) << 5) + aligned * ((block & 2) << 2);
                            let p = rgb565(lum, cb, cr).to_be_bytes();
                            let at = 2 * at as usize;
                            match self.dst.get_mut(at..at + 2) {
                                Some(o) => o.copy_from_slice(&p),
                                None => crate::game::code::unported_call(
                                    "a JPEG macroblock past its image's buffer",
                                ),
                            }
                        }
                        out += 1;
                    }
                }
            }
        }
    }
}

/// `jpeg_clamp`: a channel's value to 0 to 255, truncated.
fn clamp(v: f64) -> i32 {
    if v < 0.0 {
        return 0;
    }
    if 255.0 < v {
        return 255;
    }
    i32::from(fp::fctiwz(v) as u8)
}

/// `jpeg_store_rgb565`: a pixel from its luma and chroma, as the machine code computes it.
fn rgb565(lum: i32, cb: i32, cr: i32) -> u16 {
    let s = |v: i32| fp::frsp(f64::from(v));
    let red = fp::frsp(fp::fmadd(1.402, f64::from(cr), f64::from(lum)));
    let green = fp::fnmsubs(
        f64::from(0.7139f32),
        s(cr),
        fp::fnmsubs(f64::from(0.3441f32), s(cb), s(lum)),
    );
    let blue = fp::frsp(fp::fnmsub(
        0.0012,
        f64::from(cr),
        fp::fmadds(f64::from(1.7718f32), s(cb), s(lum)),
    ));
    let (r, g, b) = (clamp(red), clamp(green), clamp(blue));
    (((r << 8) & 0xF800) | ((g << 3) & 0x7E0) | (b >> 3)) as u16
}

/// `fn_803B61B4`: an 8 by 8 block's inverse DCT in place, rows then columns, each result a
/// quarter of the transform's (`>> 2`).
#[doc(alias = "fn_803B61B4")]
pub fn idct(w: &mut [i32; 64]) {
    for row in 0..8 {
        idct_pass(w, row * 8, 1);
    }
    for col in 0..8 {
        idct_pass(w, col, 8);
    }
    for v in w.iter_mut() {
        *v >>= 2;
    }
}

/// One pass of [`idct`] over the eight values from `at`, `step` apart, as the machine code
/// computes it. Its constants are the original's doubles.
#[allow(clippy::approx_constant)]
fn idct_pass(w: &mut [i32; 64], at: usize, step: usize) {
    let v = |i: usize| w[at + i * step];
    let d = f64::from;
    let (v0, v1, v2, v3, v4, v5, v6, v7) = (v(0), v(1), v(2), v(3), v(4), v(5), v(6), v(7));
    let odd0 = fp::frsp(fp::fmsub(0.980785, d(v7), fp::fmul(0.19509, d(v1))));
    let odd1 = fp::frsp(fp::fmsub(0.83147, d(v5), fp::fmul(0.55557, d(v3))));
    let odd2 = fp::frsp(fp::fmadd(0.55557, d(v5), fp::fmul(0.83147, d(v3))));
    let odd3 = fp::frsp(fp::fmadd(0.19509, d(v7), fp::fmul(0.980785, d(v1))));
    let even_sum = fp::frsp(fp::fmul(0.707107, d(v0.wrapping_add(v4))));
    let even_diff = fp::frsp(fp::fmul(0.707107, d(v0.wrapping_sub(v4))));
    let pair_sum = fp::fadds(odd0, odd1);
    let pair_diff = fp::fadds(fp::fneg(odd2), odd3);
    let odd_sum = fp::fadds(odd2, odd3);
    let rot_diff = fp::frsp(fp::fmadd(
        fp::fneg(0.92388),
        d(v6),
        fp::fmul(0.382683, d(v2)),
    ));
    let rot_sum = fp::frsp(fp::fmadd(0.382683, d(v6), fp::fmul(0.92388, d(v2))));
    let odd_rot_diff = fp::frsp(fp::fmul(0.707107, fp::fadds(fp::fneg(pair_sum), pair_diff)));
    let even0 = fp::fadds(even_sum, rot_sum);
    let odd_diff = fp::fadds(fp::fneg(odd0), odd1);
    let odd_rot_sum = fp::frsp(fp::fmul(0.707107, fp::fadds(pair_sum, pair_diff)));
    let even1 = fp::fadds(even_diff, rot_diff);
    let even2 = fp::fsubs(even_diff, rot_diff);
    let even3 = fp::fsubs(even_sum, rot_sum);
    let out = [
        fp::fadds(even0, odd_sum),
        fp::fadds(even1, odd_rot_diff),
        fp::fadds(even2, odd_rot_sum),
        fp::fadds(even3, odd_diff),
        fp::fsubs(even3, odd_diff),
        fp::fsubs(even2, odd_rot_sum),
        fp::fsubs(even1, odd_rot_diff),
        fp::fsubs(even0, odd_sum),
    ];
    for (i, r) in out.into_iter().enumerate() {
        w[at + i * step] = fp::fctiwz(r);
    }
}

/// `hsd_803B6BE4`: a stream of `size` bytes (`src(i)` its byte `i`, read up to one past its
/// end) decoded into `dst`, a GX RGB565 image: its size in bytes (width by height by 2), or 0
/// when the stream ends or breaks before the image does, `dst` keeping the macroblocks
/// written until then.
#[doc(alias = "hsd_803B6BE4")]
pub fn decode(d: &mut Decoder, src: impl FnMut(u32) -> u8, size: i32, dst: &mut [u8]) -> i32 {
    decode_counted(d, src, size, dst).result
}

/// What a decode did: its result, the stream's width and how many macroblocks it stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decoded {
    pub result: i32,
    pub width: i32,
    pub stored: u32,
}

/// [`decode`], with what it stored.
pub fn decode_counted(
    d: &mut Decoder,
    mut src: impl FnMut(u32) -> u8,
    size: i32,
    dst: &mut [u8],
) -> Decoded {
    decode_inner(d, move |i| Some(src(i)), size, dst, false)
}

/// Like [`decode_counted`], but treats `None` from `src` and out-of-range coefficient/table
/// indices as a truncated/corrupt stream stop instead of panicking.
pub fn decode_counted_checked(
    d: &mut Decoder,
    src: impl FnMut(u32) -> Option<u8>,
    size: i32,
    dst: &mut [u8],
) -> Decoded {
    decode_inner(d, src, size, dst, true)
}

fn decode_inner(
    d: &mut Decoder,
    src: impl FnMut(u32) -> Option<u8>,
    size: i32,
    dst: &mut [u8],
    checked: bool,
) -> Decoded {
    d.size = size;
    d.next = 0;
    d.prev_dc = [0; 3];
    d.bits_left = 0;
    let mut run = Run {
        d,
        src,
        dst,
        width: 0,
        stored: 0,
        checked,
    };
    let result = run.decode().unwrap_or(0);
    Decoded {
        result,
        width: run.width,
        stored: run.stored,
    }
}

/// The bytes of a `width` wide image (GX's 4 by 4 tiles of 2 bytes) its first `stored`
/// macroblocks cover, as spans (from, to), a tile row of a macroblock each.
pub fn stored_spans(width: i32, stored: u32) -> Vec<(u32, u32)> {
    let per_row = ((width + 15) / 16).max(1) as u32;
    let tiles = per_row * 4;
    let mut v = Vec::new();
    for m in 0..stored {
        let (x, y) = ((m % per_row) * 4, (m / per_row) * 4);
        for r in 0..4 {
            let lo = ((y + r) * tiles + x) * 32;
            v.push((lo, lo + 128));
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corrupt_and_oversized_streams_stop_cleanly_without_panicking() {
        let mut d = Decoder::default();
        let mut dst = vec![0u8; 512];
        // Truncated stream with large declared size stops cleanly when src returns None.
        let short = [0xFF, 0xDB, 0x00, 0x43, 0x00, 0x01];
        let done =
            decode_counted_checked(&mut d, |i| short.get(i as usize).copied(), 99999, &mut dst);
        assert_eq!(done.result, 0);
        assert_eq!(done.stored, 0);

        // Oversized SOF0 dimensions exceeding dst stop cleanly before storing blocks.
        let mut oversized = Vec::new();
        oversized.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x00]);
        oversized.extend_from_slice(&[1u8; 64]);
        oversized.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x01]);
        oversized.extend_from_slice(&[1u8; 64]);
        // SOF0 marker + 3 header bytes + height=4096 (0x1000) + width=4096 (0x1000) + 12 bytes
        oversized.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08, 0x10, 0x00, 0x10, 0x00]);
        oversized.extend_from_slice(&[0u8; 16]);
        let done = decode_counted_checked(
            &mut d,
            |i| oversized.get(i as usize).copied(),
            oversized.len() as i32,
            &mut dst,
        );
        assert_eq!(done.result, 0);
        assert_eq!(done.stored, 0);

        // Malformed AC zero-run underflow (`bits(run) == 0` -> `zeros = u32::MAX`) must stop
        // cleanly in checked mode instead of walking past the coefficient work area and panicking.
        let mut bad_run = Vec::new();
        bad_run.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x00]);
        bad_run.extend_from_slice(&[1u8; 64]);
        bad_run.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x01]);
        bad_run.extend_from_slice(&[1u8; 64]);
        // SOF0 16x16 image + SOS header + crafted bitstream:
        // DC luma size=0 ('00'), AC run=1 ('01'), bits(1)=0 ('0') -> zeros = 0u32.wrapping_sub(1).
        bad_run.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00, 0x10, 0x00, 0x10]);
        bad_run.extend_from_slice(&[0u8; 10]);
        bad_run.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x0C]);
        bad_run.extend_from_slice(&[0u8; 10]);
        bad_run.extend_from_slice(&[0b0001_0000, 0x00, 0x00, 0x00]);
        let mut dst16 = vec![0u8; 16 * 16 * 2];
        let done = decode_counted_checked(
            &mut d,
            |i| bad_run.get(i as usize).copied(),
            bad_run.len() as i32,
            &mut dst16,
        );
        assert_eq!(done.result, 0);
    }
}
