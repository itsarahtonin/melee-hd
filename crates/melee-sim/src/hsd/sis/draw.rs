//! Drawing a text (`HSD_SisLib_803A84BC` with its helpers in `hsd_3A76.c`): the interpreter
//! walks the text's SIS string, laying its glyphs out line by line, and, for a text that
//! types itself out, stops at the next glyph or line due and counts the delay down.
//!
//! What it changes is state: the typing state (`x60`, `x94`, `x98`, `x4B`), the layout it
//! leaves (`current_width`, `current_height`, `line_scale`), the state stack it pushes and pops
//! in the arena (and grows), and the string's start, which a page break moves. Its glyph
//! and background quads are the presentation's ([`TextDraw`]).

use gekko_fp as fp;
use melee_data::archive::Archives;

use super::{SisLib, SisPtr, Text, TextId};
use crate::fpu::{mem, reg};

/// `HSD_SisLib_8040CB00`: the default font's glyphs' left and right bearings, by glyph code
/// from 0x2000.
const DEFAULT_METRICS: [[u8; 2]; 288] = [
    [9, 8],
    [9, 12],
    [9, 8],
    [8, 8],
    [9, 8],
    [9, 8],
    [9, 8],
    [9, 8],
    [9, 8],
    [9, 8],
    [4, 3],
    [6, 5],
    [4, 4],
    [5, 3],
    [8, 6],
    [8, 6],
    [4, 3],
    [5, 3],
    [13, 11],
    [7, 6],
    [6, 4],
    [8, 6],
    [3, 1],
    [4, 3],
    [4, 3],
    [6, 4],
    [4, 2],
    [6, 4],
    [5, 4],
    [6, 5],
    [5, 3],
    [4, 3],
    [1, 0],
    [5, 4],
    [4, 3],
    [5, 4],
    [7, 6],
    [7, 6],
    [7, 6],
    [7, 6],
    [7, 6],
    [8, 9],
    [7, 6],
    [8, 7],
    [10, 10],
    [9, 12],
    [8, 6],
    [12, 12],
    [1, 0],
    [7, 6],
    [7, 6],
    [7, 6],
    [7, 6],
    [10, 9],
    [8, 7],
    [8, 9],
    [7, 5],
    [7, 6],
    [2, 1],
    [7, 6],
    [6, 6],
    [7, 6],
    [5, 5],
    [3, 2],
    [5, 5],
    [3, 2],
    [6, 6],
    [4, 4],
    [6, 5],
    [3, 2],
    [5, 3],
    [2, 0],
    [1, 0],
    [0, 0],
    [4, 4],
    [4, 0],
    [4, 5],
    [4, 3],
    [2, 2],
    [2, 0],
    [4, 4],
    [3, 0],
    [4, 3],
    [3, 0],
    [5, 3],
    [5, 3],
    [2, 2],
    [2, 0],
    [2, 2],
    [1, 0],
    [2, 2],
    [1, 0],
    [2, 2],
    [2, 0],
    [3, 3],
    [3, 0],
    [4, 5],
    [1, 2],
    [1, 0],
    [2, 2],
    [2, 0],
    [4, 4],
    [3, 0],
    [1, 1],
    [3, 2],
    [1, 0],
    [0, 0],
    [1, 1],
    [2, 1],
    [2, 0],
    [2, 0],
    [2, 1],
    [2, 0],
    [2, 0],
    [0, 0],
    [0, 0],
    [0, 0],
    [1, 0],
    [0, 0],
    [0, 1],
    [2, 1],
    [1, 0],
    [1, 0],
    [3, 3],
    [1, 1],
    [2, 1],
    [2, 2],
    [3, 2],
    [4, 4],
    [1, 1],
    [5, 5],
    [2, 2],
    [5, 5],
    [2, 2],
    [3, 3],
    [5, 5],
    [2, 2],
    [1, 0],
    [2, 3],
    [4, 4],
    [1, 1],
    [2, 3],
    [1, 1],
    [5, 4],
    [3, 1],
    [4, 6],
    [1, 3],
    [6, 5],
    [3, 2],
    [5, 4],
    [2, 2],
    [4, 5],
    [2, 1],
    [2, 2],
    [2, 0],
    [2, 2],
    [1, 0],
    [3, 2],
    [2, 0],
    [1, 1],
    [1, 0],
    [3, 4],
    [2, 0],
    [2, 2],
    [1, 0],
    [2, 1],
    [2, 1],
    [2, 1],
    [2, 0],
    [2, 2],
    [2, 0],
    [2, 3],
    [1, 0],
    [3, 2],
    [2, 0],
    [2, 2],
    [2, 0],
    [5, 5],
    [2, 2],
    [1, 0],
    [2, 2],
    [1, 0],
    [9, 3],
    [9, 2],
    [2, 2],
    [1, 1],
    [2, 2],
    [3, 2],
    [3, 6],
    [0, 0],
    [0, 0],
    [0, 0],
    [0, 4],
    [4, 0],
    [4, 2],
    [4, 3],
    [3, 0],
    [3, 0],
    [0, 0],
    [0, 1],
    [0, 0],
    [1, 1],
    [1, 1],
    [1, 1],
    [2, 2],
    [4, 4],
    [1, 1],
    [2, 3],
    [2, 2],
    [4, 4],
    [2, 1],
    [5, 5],
    [2, 2],
    [6, 6],
    [3, 4],
    [3, 3],
    [5, 5],
    [1, 1],
    [5, 3],
    [3, 3],
    [6, 6],
    [3, 3],
    [4, 3],
    [2, 2],
    [3, 0],
    [4, 5],
    [4, 0],
    [8, 8],
    [2, 18],
    [2, 19],
    [12, 13],
    [12, 13],
    [11, 10],
    [13, 12],
    [13, 12],
    [7, 6],
    [13, 12],
    [10, 8],
    [0, 0],
    [2, 1],
    [1, 0],
    [1, 1],
    [15, 15],
    [2, 23],
    [1, 16],
    [21, 0],
    [1, 20],
    [21, 0],
    [1, 19],
    [19, 0],
    [1, 18],
    [4, 3],
    [4, 3],
    [5, 4],
    [4, 3],
    [1, 1],
    [1, 0],
    [4, 2],
    [5, 5],
    [1, 0],
    [4, 3],
    [3, 2],
    [8, 6],
    [3, 2],
    [0, 0],
    [0, 1],
    [0, 0],
    [0, 0],
    [0, 1],
    [0, 0],
    [0, 0],
    [0, 0],
    [0, 0],
    [0, 0],
    [0, 0],
    [0, 0],
    [0, 0],
    [0, 0],
    [0, 0],
    [1, 1],
    [1, 1],
    [0, 0],
    [0, 0],
    [0, 0],
    [1, 2],
    [0, 0],
    [1, 1],
    [0, 0],
];

/// A state stack record's kinds (its last byte, with 0x80 marking a measurement's own).
const SCALE: u8 = 1;
const COLOR: u8 = 2;
const SIZE: u8 = 3;
const ALIGNMENT: u8 = 4;
const CURSOR: u8 = 5;

/// What a text draws: its background, if it has one, and its glyphs.
#[derive(melee_derive::CloneFrom, Debug, PartialEq, melee_derive::StateEq)]
pub struct TextDraw {
    pub text: TextId,
    /// Left, top, right, bottom (top and bottom down the screen), and the color.
    pub background: Option<([f32; 4], [u8; 4])>,
    pub glyphs: Vec<Glyph>,
    /// The quads' depth (`pos_z`).
    pub z: f32,
    /// The view the text is drawn in when the game moved the camera's view matrix for it (the
    /// staff roll's names, each in its joint's place); else the camera's own.
    pub view: Option<crate::mtx::Mtx34>,
}

impl TextDraw {
    /// No text's draw yet: storage for [`SisLib::layout_text_into`].
    pub fn empty() -> TextDraw {
        TextDraw {
            text: TextId(0),
            background: None,
            glyphs: Vec::new(),
            z: 0.0,
            view: None,
        }
    }
}

/// A glyph's quad: its code (below 0x4000 the default font's, else the text's font's), its
/// corners (top and bottom down the screen), texture coordinates and color.
#[derive(Clone, Copy, Debug, PartialEq, melee_derive::StateEq)]
pub struct Glyph {
    pub code: u16,
    pub rect: [f32; 4],
    pub uv: [f32; 4],
    pub color: [u8; 4],
}

fn add(p: SisPtr, n: u32) -> SisPtr {
    match p {
        SisPtr::Data(d) => SisPtr::Data(d.at(n)),
        SisPtr::Arena(a) => SisPtr::Arena(a + n),
        SisPtr::Static(a) => SisPtr::Static(a + n),
    }
}

/// An integer as the compiler converts it to a float (`frsp` of the exact value).
fn to_f(v: i32) -> f64 {
    fp::frsp(f64::from(v))
}

fn known<T: Copy>(v: Option<T>, what: &str) -> T {
    v.unwrap_or_else(|| panic!("a text's {what} read before anything wrote it"))
}

impl SisLib {
    #[inline]
    fn sis_u8(&self, data: &Archives, p: SisPtr) -> u8 {
        match p {
            SisPtr::Arena(a) => self.byte(a),
            SisPtr::Data(_) | SisPtr::Static(_) => self.sis_byte(data, p),
        }
    }

    #[inline]
    fn sis_u16(&self, data: &Archives, p: SisPtr) -> u16 {
        match p {
            SisPtr::Arena(a) => {
                let i = a as usize;
                u16::from_be_bytes([self.arena[i], self.arena[i + 1]])
            }
            SisPtr::Data(d) if self.written.is_empty() => data.u16(d),
            SisPtr::Static(a) => self.static_u16(a),
            _ => u16::from_be_bytes([self.sis_u8(data, p), self.sis_u8(data, add(p, 1))]),
        }
    }

    /// A jump's target (`SIS_GET_JUMP_TARGET`): a pointer in the string, which only an
    /// archive's relocations make.
    fn sis_jump(&self, data: &Archives, p: SisPtr) -> SisPtr {
        match p {
            SisPtr::Data(d) => SisPtr::Data(data.ptr(d).expect("a SIS jump's target")),
            other => panic!("a SIS jump outside loaded data ({other:?})"),
        }
    }

    /// A glyph's left and right bearings: the default font's below 0x4000, else the text's
    /// font's (`sis[1]`).
    fn metrics(&self, data: &Archives, font: u8, code: u16) -> (i32, i32) {
        if code < 0x4000 {
            let i = usize::from(code.wrapping_sub(0x2000));
            let m = DEFAULT_METRICS
                .get(i)
                .unwrap_or_else(|| panic!("glyph {code:#x} past the default font's metrics"));
            (i32::from(m[0]), i32::from(m[1]))
        } else {
            let table = self.font_tables[usize::from(font)]
                .unwrap_or_else(|| panic!("glyph {code:#x} in font {font}, which isn't loaded"));
            let widths = data.ptr(table.at(4)).expect("the font's glyph widths");
            let at = widths.at(2 * u32::from(code.wrapping_sub(0x4000)));
            (i32::from(data.u8(at)), i32::from(data.u8(at.at(1))))
        }
    }

    /// Makes room for `need` more bytes on the text's state stack, growing it by 16 into a
    /// new block, the old one's bytes copied and the rest cleared.
    fn stack_room(&mut self, t: TextId, need: u16) {
        let tx = self.text(t);
        let old_cap = tx.state_stack_capacity;
        if i32::from(old_cap) >= i32::from(tx.state_stack_used) + i32::from(need) {
            return;
        }
        let old = tx.state_stack.expect("a text's state stack");
        let cap = old_cap + 0x10;
        let new = self.alloc(i32::from(cap));
        let tx = self.text_mut(t);
        tx.state_stack = Some(new);
        tx.state_stack_capacity = cap;
        for i in 0..u32::from(old_cap) {
            let v = self.byte(old + i);
            self.set_byte(new + i, v);
        }
        for i in u32::from(old_cap)..u32::from(cap) {
            self.set_byte(new + i, 0);
        }
        self.free(old);
    }

    fn stack_push(&mut self, t: TextId, v: u8) {
        let tx = self.text_mut(t);
        let at = tx.state_stack.expect("a text's state stack") + u32::from(tx.state_stack_used);
        tx.state_stack_used = tx.state_stack_used.wrapping_add(1);
        self.set_byte(at, v);
    }

    /// Pushes a record of the text's state of kind `flags & 0x7F` (scale, color, size,
    /// alignment, or `cursor`), `HSD_SisLib_803A7684`. A cursor is saved as a token: the
    /// original saves the pointer, which, into loaded data, is a place in an archive
    /// ([`SisLib::saved_cursors`]).
    #[doc(alias = "HSD_SisLib_803A7684")]
    pub fn push_state(&mut self, t: TextId, cursor: SisPtr, flags: u8) {
        let fixed = |v: f32| fp::fctiwz(fp::fmuls(256.0, reg(v)));
        match flags & 0x7F {
            SCALE | SIZE => {
                self.stack_room(t, 5);
                let tx = self.text(t);
                let v = if flags & 0x7F == SCALE {
                    known(tx.spacing, "spacing")
                } else {
                    known(tx.scale, "scale")
                };
                for c in v {
                    self.stack_push(t, (fixed(c) >> 8) as u8);
                    self.stack_push(t, fixed(c) as u8);
                }
                self.stack_push(t, flags);
            }
            COLOR => {
                self.stack_room(t, 4);
                let c = known(self.text(t).active_color, "color");
                for v in &c[..3] {
                    self.stack_push(t, *v);
                }
                self.stack_push(t, flags);
            }
            ALIGNMENT => {
                self.stack_room(t, 2);
                let a = known(self.text(t).alignment, "alignment");
                self.stack_push(t, a);
                self.stack_push(t, flags);
            }
            CURSOR => {
                self.stack_room(t, 5);
                let token = self.saved_cursors.len() as u32;
                self.saved_cursors.push(cursor);
                for b in token.to_be_bytes() {
                    self.stack_push(t, b);
                }
                self.stack_push(t, flags);
            }
            _ => {}
        }
    }

    /// Pops the topmost record of kind `flags & 0x7F` back into the text's state, removing
    /// it when its 0x80 mark matches `flags`'s; a cursor record returns its cursor,
    /// `HSD_SisLib_803A7F0C`. The search starts one past the top: that byte is cleared, or,
    /// on a full stack, the next block header's first, a pointer's high byte, neither of
    /// which is a record's kind.
    #[doc(alias = "HSD_SisLib_803A7F0C")]
    pub fn pop_state(&mut self, t: TextId, flags: i32) -> Option<SisPtr> {
        let hi = flags & 0x80;
        let target = (flags & 0x7F) as u8;
        let tx = self.text(t);
        let st = tx.state_stack.expect("a text's state stack");
        let (used, cap) = (
            i32::from(tx.state_stack_used),
            i32::from(tx.state_stack_capacity),
        );
        let at = |s: &Self, pos: i32| -> u8 {
            if pos >= cap {
                assert!(pos == cap, "a state stack read past its block");
                0
            } else {
                s.byte(st + pos as u32)
            }
        };
        let s16 = |s: &Self, pos: i32| i16::from_be_bytes([at(s, pos), at(s, pos + 1)]);
        let u16_ = |s: &Self, pos: i32| u16::from_be_bytes([at(s, pos), at(s, pos + 1)]);
        let per256 = |v: i32| mem(fp::fdivs(to_f(v), 256.0));
        let mut pos = used;
        let mut result = None;
        let mut remove = 0;
        while pos >= 0 {
            let entry = at(self, pos);
            let entry_hi = i32::from(entry) & 0x80;
            let kind = entry & 0x7F;
            let found = match kind {
                SCALE | SIZE => {
                    pos -= 4;
                    if target == kind {
                        let v = if kind == SCALE {
                            [
                                per256(i32::from(s16(self, pos))),
                                per256(i32::from(s16(self, pos + 2))),
                            ]
                        } else {
                            [
                                per256(i32::from(u16_(self, pos))),
                                per256(i32::from(u16_(self, pos + 2))),
                            ]
                        };
                        let tx = self.text_mut(t);
                        if kind == SCALE {
                            tx.spacing = Some(v);
                        } else {
                            tx.scale = Some(v);
                        }
                        Some(5)
                    } else {
                        None
                    }
                }
                COLOR => {
                    pos -= 3;
                    if target == COLOR {
                        let rgb = [at(self, pos), at(self, pos + 1), at(self, pos + 2)];
                        let tx = self.text_mut(t);
                        let mut c = known(tx.active_color, "color");
                        c[..3].copy_from_slice(&rgb);
                        tx.active_color = Some(c);
                        Some(4)
                    } else {
                        None
                    }
                }
                ALIGNMENT => {
                    pos -= 1;
                    if target == ALIGNMENT {
                        let a = at(self, pos);
                        self.text_mut(t).alignment = Some(a);
                        Some(2)
                    } else {
                        None
                    }
                }
                CURSOR => {
                    pos -= 4;
                    if target == CURSOR {
                        let token = u32::from_be_bytes([
                            at(self, pos),
                            at(self, pos + 1),
                            at(self, pos + 2),
                            at(self, pos + 3),
                        ]);
                        result = Some(self.saved_cursors[token as usize]);
                        Some(5)
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some(size) = found {
                if hi == entry_hi {
                    remove = size;
                }
                break;
            }
            pos -= 1;
        }
        if remove != 0 {
            while pos + remove < used {
                let v = self.byte(st + (pos + remove) as u32);
                self.set_byte(st + pos as u32, v);
                pos += 1;
            }
            while pos < used {
                self.set_byte(st + pos as u32, 0);
                pos += 1;
            }
            let tx = self.text_mut(t);
            tx.state_stack_used = (used - remove) as u16;
        }
        result
    }

    /// Clears the state stack above its top.
    #[inline]
    fn clear_stack_above(&mut self, t: TextId) {
        let tx = self.text(t);
        let st = tx.state_stack.expect("a text's state stack");
        let lo = (st + u32::from(tx.state_stack_used)) as usize;
        let hi = (st + u32::from(tx.state_stack_capacity)) as usize;
        if lo < hi {
            self.arena[lo..hi].fill(0);
            self.mark(lo as u32, (hi - lo) as u32, true);
        }
    }

    /// The width and height of the line from `cursor` to its end, `HSD_SisLib_803A8134`:
    /// scale, spacing and kerning changes in the line apply as it's measured, and the text's
    /// state and stack are as they were after (a grown stack stays grown).
    #[doc(alias = "HSD_SisLib_803A8134")]
    pub fn measure_line(&mut self, data: &Archives, t: TextId, cursor: SisPtr) -> (f32, f32) {
        let ti = self.texts.index_of(&t.0).expect("a live text");
        let tx = self.texts.value_at(ti);
        let (saved_scale, saved_spacing) = (known(tx.scale, "scale"), known(tx.spacing, "spacing"));
        let mut scale = saved_scale;
        let mut spacing_x = saved_spacing[0];
        let mut kerning = known(tx.kerning, "kerning") != 0;
        let saved_used = tx.state_stack_used;
        let has_alloc = tx.alloc_data.is_some();
        let font = tx.font;
        let mut w = 0.0f32;
        let mut h = mem(fp::fmuls(32.0, reg(saved_scale[1])));
        let mut c = cursor;
        #[cfg(target_arch = "x86_64")]
        let hw_fast = fp::hw_fma_fast();
        loop {
            let op = self.sis_u8(data, c);
            match op {
                0 => match self.pop_state(t, 0x85) {
                    Some(p) => {
                        c = add(p, 5);
                        continue;
                    }
                    None => break,
                },
                1 | 2 | 3 | 7 => break,
                9 | 8 => {
                    if op == 9 {
                        self.push_state(t, c, 0x85);
                    }
                    c = self.sis_jump(data, add(c, 1));
                    continue;
                }
                14 => {
                    self.push_state(t, c, 0x83);
                    let x = self.sis_u16(data, add(c, 1));
                    let y = self.sis_u16(data, add(c, 3));
                    let s = [x, y].map(|v| mem(fp::fmuls(to_f(i32::from(v)), 1.0 / 256.0)));
                    self.texts.value_at_mut(ti).scale = Some(s);
                    scale = s;
                    c = add(c, 4);
                }
                15 => {
                    self.pop_state(t, 0x83);
                    scale = known(self.texts.value_at(ti).scale, "scale");
                }
                6 => c = add(c, 4),
                10 => {
                    if !has_alloc || !kerning {
                        self.push_state(t, c, 0x81);
                        let x = self.sis_u16(data, add(c, 1)) as i16;
                        let tx = self.texts.value_at_mut(ti);
                        let mut sp = known(tx.spacing, "spacing");
                        sp[0] = mem(fp::fmuls(to_f(i32::from(x)), 1.0 / 256.0));
                        tx.spacing = Some(sp);
                        spacing_x = sp[0];
                    }
                    c = add(c, 4);
                }
                11 => {
                    if !has_alloc || !kerning {
                        self.pop_state(t, 0x81);
                        spacing_x = known(self.texts.value_at(ti).spacing, "spacing")[0];
                    }
                }
                12 => c = add(c, 3),
                5 => c = add(c, 2),
                22 => kerning = true,
                23 => kerning = false,
                26 | 0x20.. => {
                    let advance = if op == 26 { 16.0 } else { 32.0 };
                    let bearings = (op != 26 && kerning).then(|| {
                        let code = self.sis_u16(data, c);
                        self.metrics(data, font, code)
                    });
                    #[cfg(target_arch = "x86_64")]
                    if hw_fast {
                        // SAFETY: `hw_fast` checked `fp::hw_fma_fast()`.
                        (w, h) = unsafe {
                            measure_advance_hw(w, h, scale, spacing_x, advance, bearings)
                        };
                    } else {
                        (w, h) =
                            measure_advance_portable(w, h, scale, spacing_x, advance, bearings);
                    }
                    #[cfg(not(target_arch = "x86_64"))]
                    {
                        (w, h) =
                            measure_advance_portable(w, h, scale, spacing_x, advance, bearings);
                    }
                    if op != 26 {
                        c = add(c, 1);
                    }
                }
                _ => {}
            }
            c = add(c, 1);
        }
        w = mem(fp::fsubs(reg(w), reg(spacing_x)));
        let tx = self.texts.value_at_mut(ti);
        tx.scale = Some(saved_scale);
        let mut sp = known(tx.spacing, "spacing");
        sp[0] = saved_spacing[0];
        tx.spacing = Some(sp);
        tx.state_stack_used = saved_used;
        self.clear_stack_above(t);
        (w, h)
    }

    /// The line's scale and start for its measured width, `sisFitLineToBox`: a line wider
    /// than the box, with fitting on, shrinks into it from the left; any other is aligned.
    fn fit_line(&mut self, t: TextId, width: f32) {
        let tx = self.text_mut(t);
        let bx = tx.box_size[0];
        if known(tx.fitting, "fitting") == 1 && reg(bx) < reg(width) {
            tx.current_width = Some(0.0);
            tx.line_scale = Some(mem(fp::fdivs(reg(bx), reg(width))));
        } else {
            tx.line_scale = Some(1.0);
            let rest = fp::fsubs(reg(bx), reg(width));
            tx.current_width = Some(match known(tx.alignment, "alignment") {
                1 => mem(fp::fmuls(0.5, rest)),
                2 => mem(rest),
                _ => 0.0,
            });
        }
    }

    /// Lays a text out and runs its typing for the frame, the interpreter of
    /// `HSD_SisLib_803A84BC` drawn through a GObj (the caller has checked it's shown, and
    /// runs its render callback); returns its quads.
    #[doc(alias = "HSD_SisLib_803A84BC")]
    pub fn layout_text(&mut self, data: &Archives, t: TextId) -> TextDraw {
        let mut out = TextDraw::empty();
        self.layout_text_into(data, t, &mut out);
        out
    }

    /// [`SisLib::layout_text`] into `out`, whose glyph list's storage it reuses.
    pub fn layout_text_into(&mut self, data: &Archives, t: TextId, out: &mut TextDraw) {
        self.layout_text_inner(data, t, Some(out));
    }

    /// Runs the text interpreter's state-mutating pass (line measurement/fitting, typing cursor,
    /// delays, stack ops, and width/height updates) without building background/clip rectangles
    /// or glyph quads.
    pub fn layout_text_state_only(&mut self, data: &Archives, t: TextId) {
        self.layout_text_inner(data, t, None);
    }

    fn layout_text_inner(&mut self, data: &Archives, t: TextId, mut out: Option<&mut TextDraw>) {
        let ti = self.texts.index_of(&t.0).expect("a live text");
        let (pos, font_size, box_size, bg_color, clips, clip_margins, has_alloc, sis_buffer) = {
            let tx = self.texts.value_at(ti);
            (
                tx.pos,
                tx.font_size,
                tx.box_size,
                tx.bg_color,
                tx.clips,
                tx.clip_margins,
                tx.alloc_data.is_some(),
                tx.sis_buffer,
            )
        };
        let (px, py) = (reg(pos.x), reg(pos.y));
        let (fx, fy) = (reg(font_size[0]), reg(font_size[1]));
        let (bx, by) = (reg(box_size[0]), reg(box_size[1]));
        let clip = if let Some(out) = out.as_deref_mut() {
            out.text = t;
            out.background = None;
            out.glyphs.clear();
            out.z = pos.z;
            out.view = None;
            if bg_color[3] != 0 {
                let right = mem(fp::fmadds(bx, fx, px));
                let bottom = mem(fp::fmadds(by, fy, py));
                out.background = Some(([pos.x, pos.y, right, bottom], bg_color));
            }
            (clips != 0).then(|| {
                let margins = clip_margins.map(reg);
                [
                    fp::fmadds(margins[2], fx, px),
                    fp::fmadds(margins[0], fy, py),
                    fp::fmadds(fx, fp::fsubs(bx, margins[3]), px),
                    fp::fmadds(fy, fp::fsubs(by, margins[1]), py),
                ]
            })
        } else {
            None
        };
        if has_alloc {
            let tx = self.texts.value_at_mut(ti);
            tx.spacing = Some(tx.default_spacing);
            tx.alignment = Some(tx.default_alignment);
            tx.kerning = Some(tx.default_kerning);
            tx.fitting = Some(tx.default_fitting);
        }
        let mut c = sis_buffer.expect("a shown text's string");
        // The line's height from the last measurement (`line_height_out`), which only a
        // started line's drawing reads.
        let mut lh = 0.0f32;
        'restart: loop {
            let tx = self.texts.value_at_mut(ti);
            tx.current_height = Some(0.0);
            let mut line_started = false;
            let saved_scale = known(tx.scale, "scale");
            let saved_color = known(tx.active_color, "color");
            let saved_spacing = known(tx.spacing, "spacing");
            let saved_alignment = known(tx.alignment, "alignment");
            let saved_fitting = known(tx.fitting, "fitting");
            let saved_kerning = known(tx.kerning, "kerning");
            let mut line_delay = known(tx.line_delay, "line delay");
            let mut char_delay = known(tx.char_delay, "character delay");
            let mut skip = known(tx.typed_count, "typed count");
            let saved_used = tx.state_stack_used;
            loop {
                let tx = self.texts.value_at(ti);
                let at_typed = known(tx.typing_cursor, "typing cursor") == Some(c);
                if at_typed && known(tx.typing_stop, "typing stop") != 0 {
                    break;
                }
                if at_typed && known(tx.typing_delay, "typing delay") != 0 {
                    let tx = self.texts.value_at_mut(ti);
                    tx.typing_delay = Some(known(tx.typing_delay, "typing delay") - 1);
                    break;
                }
                // A glyph or line typed, unless it was before: the typing stops after it.
                let mut typed = |s: &mut Self, delay: Option<u32>, next: SisPtr| {
                    if skip != 0 {
                        skip -= 1;
                    } else {
                        let tx = s.texts.value_at_mut(ti);
                        tx.typed_count = Some(known(tx.typed_count, "typed count").wrapping_add(1));
                        match delay {
                            Some(d) => tx.typing_delay = Some(d),
                            None => tx.typing_stop = Some(1),
                        }
                        tx.typing_cursor = Some(Some(next));
                    }
                };
                let op = self.sis_u8(data, c);
                match op {
                    0 => match self.pop_state(t, CURSOR.into()) {
                        Some(p) => c = add(p, 4),
                        None => break,
                    },
                    1 | 2 => {
                        if op == 1 {
                            let tx = self.texts.value_at_mut(ti);
                            tx.typing_cursor = Some(None);
                            tx.active_color = Some(tx.text_color);
                            tx.scale = Some(tx.default_scale);
                            tx.spacing = Some(tx.default_spacing);
                            tx.line_delay = Some(tx.default_line_delay);
                            tx.char_delay = Some(tx.default_char_delay);
                            tx.alignment = Some(tx.default_alignment);
                            tx.kerning = Some(tx.default_kerning);
                            tx.fitting = Some(tx.default_fitting);
                            tx.typing_delay = Some(0);
                            tx.typing_stop = Some(0);
                            tx.state_stack_used = 0;
                            self.clear_stack_above(t);
                        }
                        c = add(c, 1);
                        let tx = self.texts.value_at_mut(ti);
                        tx.typed_count = Some(0);
                        tx.sis_buffer = Some(c);
                        continue 'restart;
                    }
                    3 => {
                        let tx = self.texts.value_at(ti);
                        let (scale, spacing) =
                            (known(tx.scale, "scale"), known(tx.spacing, "spacing"));
                        if !line_started {
                            lh = mem(fp::fmuls(32.0, reg(scale[1])));
                        }
                        line_started = false;
                        let inner = fp::fmadds(reg(scale[1]), reg(spacing[1]), reg(lh));
                        let h = known(tx.current_height, "height");
                        let h = mem(fp::fmadds(fy, inner, reg(h)));
                        self.texts.value_at_mut(ti).current_height = Some(h);
                        typed(self, Some(u32::from(char_delay)), add(c, 1));
                    }
                    4 => typed(self, None, add(c, 1)),
                    5 => {
                        let d = self.sis_u16(data, add(c, 1));
                        typed(self, Some(u32::from(d)), add(c, 3));
                        c = add(c, 2);
                    }
                    6 => {
                        line_delay = self.sis_u16(data, add(c, 1));
                        char_delay = self.sis_u16(data, add(c, 3));
                        c = add(c, 4);
                    }
                    7 => {
                        line_started = true;
                        let (w, h) = self.measure_line(data, t, add(c, 5));
                        lh = h;
                        let xo = to_f(i32::from(self.sis_u16(data, add(c, 1)) as i16));
                        let y = self.sis_u16(data, add(c, 3)) as i16;
                        let tx = self.texts.value_at_mut(ti);
                        let line_scale = if known(tx.fitting, "fitting") == 1 && bx < reg(w) {
                            mem(fp::fdivs(bx, reg(w)))
                        } else {
                            1.0
                        };
                        tx.line_scale = Some(line_scale);
                        tx.current_width = Some(match known(tx.alignment, "alignment") {
                            1 => mem(fp::fnmsubs(0.5, fp::fmuls(reg(w), reg(line_scale)), xo)),
                            2 => mem(fp::fnmsubs(reg(w), reg(line_scale), xo)),
                            _ => mem(xo),
                        });
                        tx.current_height = Some(mem(fp::fmuls(to_f(i32::from(y)), fy)));
                        c = add(c, 4);
                    }
                    8 | 9 => {
                        if op == 9 {
                            self.push_state(t, c, CURSOR);
                        }
                        c = self.sis_jump(data, add(c, 1));
                        continue;
                    }
                    10 => {
                        if !has_alloc || saved_kerning == 0 {
                            self.push_state(t, c, SCALE);
                            let x = self.sis_u16(data, add(c, 1)) as i16;
                            let y = self.sis_u16(data, add(c, 3)) as i16;
                            let s = [x, y].map(|v| mem(fp::fmuls(to_f(i32::from(v)), 1.0 / 256.0)));
                            self.texts.value_at_mut(ti).spacing = Some(s);
                        }
                        c = add(c, 4);
                    }
                    11 => {
                        if !has_alloc || saved_kerning == 0 {
                            self.pop_state(t, SCALE.into());
                        }
                    }
                    12 => {
                        self.push_state(t, c, COLOR);
                        let rgb = [1, 2, 3].map(|i| self.sis_u8(data, add(c, i)));
                        let tx = self.texts.value_at_mut(ti);
                        let mut col = known(tx.active_color, "color");
                        col[..3].copy_from_slice(&rgb);
                        tx.active_color = Some(col);
                        c = add(c, 3);
                    }
                    13 => {
                        self.pop_state(t, COLOR.into());
                    }
                    14 => {
                        self.push_state(t, c, SIZE);
                        let x = self.sis_u16(data, add(c, 1));
                        let y = self.sis_u16(data, add(c, 3));
                        let s = [x, y].map(|v| mem(fp::fmuls(to_f(i32::from(v)), 1.0 / 256.0)));
                        self.texts.value_at_mut(ti).scale = Some(s);
                        c = add(c, 4);
                    }
                    15 => {
                        self.pop_state(t, SIZE.into());
                    }
                    16 | 18 | 20 => {
                        self.push_state(t, c, ALIGNMENT);
                        self.texts.value_at_mut(ti).alignment = Some(match op {
                            16 => 1,
                            18 => 0,
                            _ => 2,
                        });
                    }
                    17 | 19 | 21 => {
                        self.pop_state(t, ALIGNMENT.into());
                    }
                    22 => self.texts.value_at_mut(ti).kerning = Some(1),
                    23 => self.texts.value_at_mut(ti).kerning = Some(0),
                    24 => self.texts.value_at_mut(ti).fitting = Some(1),
                    25 => self.texts.value_at_mut(ti).fitting = Some(0),
                    26 => {
                        if !line_started {
                            line_started = true;
                            let (w, h) = self.measure_line(data, t, c);
                            lh = h;
                            self.fit_line(t, w);
                        }
                        let tx = self.texts.value_at_mut(ti);
                        let (scale, spacing) =
                            (known(tx.scale, "scale"), known(tx.spacing, "spacing"));
                        let cw = known(tx.current_width, "width");
                        let step =
                            fp::fmul(f64::from(scale[0]), fp::fadd(16.0, f64::from(spacing[0])));
                        let line_scale = known(tx.line_scale, "line scale");
                        tx.current_width = Some(mem(fp::frsp(fp::fmadd(
                            f64::from(line_scale),
                            step,
                            f64::from(cw),
                        ))));
                        typed(self, Some(u32::from(line_delay)), add(c, 1));
                    }
                    0x20.. => {
                        if !line_started {
                            line_started = true;
                            let (w, h) = self.measure_line(data, t, c);
                            lh = h;
                            self.fit_line(t, w);
                        }
                        let code = self.sis_u16(data, c);
                        let glyph = self.lay_glyph(data, ti, code, lh, clip, out.is_some());
                        if let (Some(out), Some(g)) = (out.as_deref_mut(), glyph) {
                            out.glyphs.push(g);
                        }
                        typed(self, Some(u32::from(line_delay)), add(c, 2));
                        c = add(c, 1);
                    }
                    _ => {}
                }
                c = add(c, 1);
            }
            // `render_done`.
            let tx = self.texts.value_at_mut(ti);
            let mut col = known(tx.active_color, "color");
            col[..3].copy_from_slice(&saved_color[..3]);
            tx.active_color = Some(col);
            tx.scale = Some(saved_scale);
            tx.spacing = Some(saved_spacing);
            tx.alignment = Some(saved_alignment);
            tx.kerning = Some(saved_kerning);
            tx.fitting = Some(saved_fitting);
            tx.state_stack_used = saved_used;
            self.clear_stack_above(t);
            return;
        }
    }

    /// A glyph's quad, clipped to the text's box (`x4E`) or left out past it, and the
    /// line's width past it.
    fn lay_glyph(
        &mut self,
        data: &Archives,
        ti: usize,
        code: u16,
        lh: f32,
        clip: Option<[f64; 4]>,
        draw: bool,
    ) -> Option<Glyph> {
        let tx: &Text = self.texts.value_at(ti);
        let (scale, spacing) = (known(tx.scale, "scale"), known(tx.spacing, "spacing"));
        let kerning = known(tx.kerning, "kerning") != 0;
        let cw = known(tx.current_width, "width");
        let ch = known(tx.current_height, "height");
        let line_scale = known(tx.line_scale, "line scale");
        let (pos_x, pos_y) = (tx.pos.x, tx.pos.y);
        let (fs_x, fs_y) = (tx.font_size[0], tx.font_size[1]);
        let color = known(tx.active_color, "color");
        let font = tx.font;
        let bearings = kerning.then(|| self.metrics(data, font, code));
        #[cfg(target_arch = "x86_64")]
        if fp::hw_fma_fast() {
            // SAFETY: `hw_fma_fast()` verifies AVX2 + FMA3 and `FpMode::Hardware`.
            let (quad, next_cw) = unsafe {
                lay_glyph_hw(
                    code, scale, spacing, cw, ch, line_scale, pos_x, pos_y, fs_x, fs_y, lh, color,
                    bearings, clip, draw,
                )
            };
            self.texts.value_at_mut(ti).current_width = Some(next_cw);
            return quad;
        }
        let (fx, fy) = (reg(fs_x), reg(fs_y));
        let quad = if draw {
            let mut gx = fp::fmadds(reg(cw), fx, reg(pos_x));
            if let Some((l, _)) = bearings {
                gx = fp::fnmsubs(fx, fp::fmuls(reg(scale[0]), to_f(l - 1)), gx);
            }
            let size = fp::fmuls(32.0, reg(scale[1]));
            let wide = fp::fmuls(fp::fmuls(32.0, reg(scale[0])), fx);
            let mut right = fp::fmadds(reg(line_scale), wide, gx);
            let mut top = fp::fmadds(fy, fp::fsubs(reg(lh), size), fp::fadds(reg(pos_y), reg(ch)));
            let gh = fp::fmuls(size, fy);
            let mut bottom = fp::fadds(top, gh);
            let mut uv = [0.0, 0.0, 1.0, 1.0];
            let mut glyph = Some(());
            if let Some([min_x, min_y, max_x, max_y]) = clip {
                if min_x > right || max_x < gx || min_y > bottom || max_y < top {
                    glyph = None;
                } else {
                    if min_x > gx {
                        let d = fp::fsubs(min_x, gx);
                        uv[0] = mem(fp::fdivs(d, wide));
                        gx = fp::fadds(gx, d);
                    }
                    if max_x < right {
                        let d = fp::fsubs(right, max_x);
                        uv[2] = mem(fp::fsubs(1.0, fp::fdivs(d, wide)));
                        right = fp::fsubs(right, d);
                    }
                    if min_y > top {
                        let d = fp::fsubs(min_y, top);
                        uv[1] = mem(fp::fdivs(d, gh));
                        top = fp::fadds(top, d);
                    }
                    if max_y < bottom {
                        let d = fp::fsubs(bottom, max_y);
                        uv[3] = mem(fp::fsubs(1.0, fp::fdivs(d, gh)));
                        bottom = fp::fsubs(bottom, d);
                    }
                }
            }
            glyph.map(|()| Glyph {
                code,
                rect: [mem(gx), mem(top), mem(right), mem(bottom)],
                uv,
                color,
            })
        } else {
            None
        };
        // `glyph_draw_done`.
        let mut cw = fp::fmadds(
            reg(line_scale),
            fp::fmuls(reg(scale[0]), fp::fadds(32.0, reg(spacing[0]))),
            reg(cw),
        );
        if let Some((l, r)) = bearings {
            cw = fp::fnmsubs(
                reg(line_scale),
                fp::fmuls(reg(scale[0]), to_f(l + r - 2)),
                cw,
            );
        }
        self.texts.value_at_mut(ti).current_width = Some(mem(cw));
        quad
    }
}

#[inline]
fn measure_advance_portable(
    mut w: f32,
    mut h: f32,
    scale: [f32; 2],
    spacing_x: f32,
    advance: f64,
    bearings: Option<(i32, i32)>,
) -> (f32, f32) {
    w = mem(fp::fmadds(
        reg(scale[0]),
        fp::fadds(advance, reg(spacing_x)),
        reg(w),
    ));
    if let Some((l, r)) = bearings {
        w = mem(fp::fnmsubs(reg(scale[0]), to_f(l + r - 2), reg(w)));
    }
    let lh = fp::fmuls(32.0, reg(scale[1]));
    if reg(h) < lh {
        h = mem(lh);
    }
    (w, h)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn measure_advance_hw(
    w: f32,
    h: f32,
    scale: [f32; 2],
    spacing_x: f32,
    advance: f64,
    bearings: Option<(i32, i32)>,
) -> (f32, f32) {
    let sx = reg(scale[0]);
    let mut w = fp::hw::fmadds_c32(sx, fp::hw::fadds(advance, reg(spacing_x)), reg(w));
    if let Some((l, r)) = bearings {
        w = fp::hw::fnmsubs_c32(sx, fp::hw::frsp(f64::from(l + r - 2)), w);
    }
    let lh = fp::hw::fmuls_c32(32.0, reg(scale[1]));
    let h = if reg(h) < lh {
        fp::hw::mem_single_hw(lh)
    } else {
        h
    };
    (fp::hw::mem_single_hw(w), h)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[allow(clippy::too_many_arguments)]
unsafe fn lay_glyph_hw(
    code: u16,
    scale: [f32; 2],
    spacing: [f32; 2],
    cw_in: f32,
    ch: f32,
    line_scale: f32,
    pos_x: f32,
    pos_y: f32,
    fs_x: f32,
    fs_y: f32,
    lh: f32,
    color: [u8; 4],
    bearings: Option<(i32, i32)>,
    clip: Option<[f64; 4]>,
    draw: bool,
) -> (Option<Glyph>, f32) {
    let (sx, sy) = (reg(scale[0]), reg(scale[1]));
    let ls = reg(line_scale);
    let quad = if draw {
        let (fx, fy) = (reg(fs_x), reg(fs_y));
        let mut gx = fp::hw::fmadds_c32(reg(cw_in), fx, reg(pos_x));
        if let Some((l, _)) = bearings {
            gx = fp::hw::fnmsubs_c32(
                fx,
                fp::hw::fmuls_c32(sx, fp::hw::frsp(f64::from(l - 1))),
                gx,
            );
        }
        let size = fp::hw::fmuls_c32(32.0, sy);
        let wide = fp::hw::fmuls_c32(fp::hw::fmuls_c32(32.0, sx), fx);
        let mut right = fp::hw::fmadds_c32(ls, wide, gx);
        let mut top = fp::hw::fmadds_c32(
            fy,
            fp::hw::fsubs(reg(lh), size),
            fp::hw::fadds(reg(pos_y), reg(ch)),
        );
        let gh = fp::hw::fmuls_c32(size, fy);
        let mut bottom = fp::hw::fadds(top, gh);
        let mut uv = [0.0, 0.0, 1.0, 1.0];
        let mut glyph = Some(());
        if let Some([min_x, min_y, max_x, max_y]) = clip {
            if min_x > right || max_x < gx || min_y > bottom || max_y < top {
                glyph = None;
            } else {
                if min_x > gx {
                    let d = fp::hw::fsubs(min_x, gx);
                    uv[0] = fp::hw::fdivs_f32(d, wide);
                    gx = fp::hw::fadds(gx, d);
                }
                if max_x < right {
                    let d = fp::hw::fsubs(right, max_x);
                    uv[2] = fp::hw::fsubs_f32(1.0, fp::hw::fdivs(d, wide));
                    right = fp::hw::fsubs(right, d);
                }
                if min_y > top {
                    let d = fp::hw::fsubs(min_y, top);
                    uv[1] = fp::hw::fdivs_f32(d, gh);
                    top = fp::hw::fadds(top, d);
                }
                if max_y < bottom {
                    let d = fp::hw::fsubs(bottom, max_y);
                    uv[3] = fp::hw::fsubs_f32(1.0, fp::hw::fdivs(d, gh));
                    bottom = fp::hw::fsubs(bottom, d);
                }
            }
        }
        glyph.map(|()| Glyph {
            code,
            rect: [
                fp::hw::mem_single_hw(gx),
                fp::hw::mem_single_hw(top),
                fp::hw::mem_single_hw(right),
                fp::hw::mem_single_hw(bottom),
            ],
            uv,
            color,
        })
    } else {
        None
    };
    let mut cw = fp::hw::fmadds_c32(
        ls,
        fp::hw::fmuls_c32(sx, fp::hw::fadds(32.0, reg(spacing[0]))),
        reg(cw_in),
    );
    if let Some((l, r)) = bearings {
        cw = fp::hw::fnmsubs_c32(
            ls,
            fp::hw::fmuls_c32(sx, fp::hw::frsp(f64::from(l + r - 2))),
            cw,
        );
    }
    (quad, fp::hw::mem_single_hw(cw))
}
