//! Memo tables for pure float routines: a result computed for some inputs is reused when the
//! same input bits come again in the same float mode. Only for functions whose result depends
//! on nothing but their arguments' bits and `gekko_fp`'s mode, so a hit gives the bits a call
//! would. The tables are per thread, hold no game state, and nothing reads them but the
//! function they serve (`docs/performance.md`).

use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
use std::thread::LocalKey;

#[derive(Clone, Copy)]
struct Slot<K: Copy, V: Copy> {
    /// `0` means empty; otherwise `hash | 1` so misses reject on a single 64-bit compare without
    /// loading or comparing multi-word keys.
    hash: u64,
    entry: MaybeUninit<(K, V)>,
}

impl<K: Copy, V: Copy> Slot<K, V> {
    #[inline]
    const fn empty() -> Self {
        Self {
            hash: 0,
            entry: MaybeUninit::uninit(),
        }
    }
}

mod sealed {
    /// Seals [`super::MemoKey`] to primitive non-reentrant key types so safe code can never
    /// implement a reentrant `key_eq` that aliases [`super::Memo`]'s `UnsafeCell` storage.
    pub trait Sealed {}
    impl<const N: usize> Sealed for [u32; N] {}
    impl Sealed for u32 {}
    impl Sealed for u64 {}
}

/// Inline word-array equality via XOR-OR so LLVM never lowers 40–56 byte key checks in
/// [`Memo::lookup`] to a PLT `libc::memcmp` call. Sealed to primitive non-reentrant types.
pub(crate) trait MemoKey: sealed::Sealed + Copy + Eq {
    fn key_eq(&self, other: &Self) -> bool;
}

impl<const N: usize> MemoKey for [u32; N] {
    #[inline(always)]
    fn key_eq(&self, other: &Self) -> bool {
        let mut diff = 0u32;
        let mut i = 0;
        while i < N {
            diff |= self[i] ^ other[i];
            i += 1;
        }
        diff == 0
    }
}

impl MemoKey for u32 {
    #[inline(always)]
    fn key_eq(&self, other: &Self) -> bool {
        *self == *other
    }
}

impl MemoKey for u64 {
    #[inline(always)]
    fn key_eq(&self, other: &Self) -> bool {
        *self == *other
    }
}

/// A direct-mapped table of `2^BITS` slots: each key has one slot, and a new key there
/// replaces the old. Uses `UnsafeCell` instead of `RefCell` since `lookup` and `insert` are
/// thread-local and never invoke user code while accessing `slots`.
pub(crate) struct Memo<K: Copy, V: Copy, const BITS: u32> {
    slots: UnsafeCell<Vec<Slot<K, V>>>,
}

impl<K: MemoKey, V: Copy, const BITS: u32> Memo<K, V, BITS> {
    pub(crate) const fn new() -> Self {
        Memo {
            slots: UnsafeCell::new(Vec::new()),
        }
    }

    /// The value for `key`, from the table or from `f` (which then fills its slot).
    #[inline]
    pub(crate) fn get(
        table: &'static LocalKey<Self>,
        key: K,
        hash: u64,
        f: impl FnOnce() -> V,
    ) -> V {
        if let Some(v) = Self::lookup(table, &key, hash) {
            return v;
        }
        let v = f();
        Self::insert(table, key, hash, v);
        v
    }

    /// The value held for `key`, if its slot holds it.
    #[inline]
    pub(crate) fn lookup(table: &'static LocalKey<Self>, key: &K, hash: u64) -> Option<V> {
        let i = (hash >> (64 - BITS)) as usize;
        let tag = hash | 1;
        table.with(|t| {
            // SAFETY: thread-local only; no user code runs while reading `slots`.
            let slots = unsafe { &*t.slots.get() };
            if slots.is_empty() {
                return None;
            }
            // SAFETY: `slots` is either empty or has length `1 << BITS`, and `i < 1 << BITS`.
            let slot = unsafe { slots.get_unchecked(i) };
            if slot.hash != tag {
                return None;
            }
            // SAFETY: `slot.hash != 0` guarantees `slot.entry` was initialized by `insert`.
            let (k, v) = unsafe { slot.entry.assume_init_ref() };
            k.key_eq(key).then_some(*v)
        })
    }

    /// Holds `v` for `key` in its slot, replacing what the slot held.
    #[inline]
    pub(crate) fn insert(table: &'static LocalKey<Self>, key: K, hash: u64, v: V) {
        let i = (hash >> (64 - BITS)) as usize;
        let tag = hash | 1;
        table.with(|t| {
            // SAFETY: thread-local only; no user code runs while writing `slots`.
            let slots = unsafe { &mut *t.slots.get() };
            if slots.is_empty() {
                Self::init_slots(slots);
            }
            // SAFETY: `slots.len() == 1 << BITS` and `i < 1 << BITS`.
            unsafe {
                *slots.get_unchecked_mut(i) = Slot {
                    hash: tag,
                    entry: MaybeUninit::new((key, v)),
                };
            }
        });
    }

    #[cold]
    #[inline(never)]
    fn init_slots(slots: &mut Vec<Slot<K, V>>) {
        *slots = vec![Slot::empty(); 1 << BITS];
    }
}

/// Compact direct-mapped table keyed by a non-zero `u64` (0 marks an empty slot), avoiding
/// `Option` discriminant padding on tight scalar memos (`sin`, `cos`, `sincos`).
pub(crate) struct MemoU64<V, const BITS: u32> {
    slots: UnsafeCell<Vec<(u64, V)>>,
}

impl<V: Copy + Default, const BITS: u32> MemoU64<V, BITS> {
    pub(crate) const fn new() -> Self {
        MemoU64 {
            slots: UnsafeCell::new(Vec::new()),
        }
    }

    #[inline]
    pub(crate) fn get(table: &'static LocalKey<Self>, key: u64, f: impl FnOnce() -> V) -> V {
        debug_assert!(key != 0, "MemoU64 reserves key 0 for empty slots");
        let i = (key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - BITS)) as usize;
        let hit = table.with(|t| {
            // SAFETY: thread-local only; no user code runs while reading `slots`.
            let slots = unsafe { &*t.slots.get() };
            if slots.is_empty() {
                return None;
            }
            // SAFETY: `slots.len() == 1 << BITS` and `i < 1 << BITS`.
            let &(k, v) = unsafe { slots.get_unchecked(i) };
            (k == key).then_some(v)
        });
        if let Some(v) = hit {
            return v;
        }
        let v = f();
        let need_init = table.with(|t| {
            // SAFETY: thread-local only; no user code runs while checking `is_empty`.
            unsafe { (*t.slots.get()).is_empty() }
        });
        if need_init {
            // Compute `V::default()` outside any borrow of `t.slots` so even a reentrant
            // `Default` implementation cannot create an aliasing borrow of the `UnsafeCell`.
            let fresh = Self::alloc_slots();
            table.with(|t| {
                // SAFETY: thread-local only; no user code runs while writing `slots`.
                let slots = unsafe { &mut *t.slots.get() };
                if slots.is_empty() {
                    *slots = fresh;
                }
                // SAFETY: `slots.len() == 1 << BITS` and `i < 1 << BITS`.
                unsafe {
                    *slots.get_unchecked_mut(i) = (key, v);
                }
            });
            return v;
        }
        table.with(|t| {
            // SAFETY: thread-local only; no user code runs while writing `slots`.
            let slots = unsafe { &mut *t.slots.get() };
            // SAFETY: `slots.len() == 1 << BITS` and `i < 1 << BITS`.
            unsafe {
                *slots.get_unchecked_mut(i) = (key, v);
            }
        });
        v
    }

    #[cold]
    #[inline(never)]
    fn alloc_slots() -> Vec<(u64, V)> {
        vec![(0, V::default()); 1 << BITS]
    }
}

/// A hash of the words of a key, consuming two `u32` words per multiply.
#[inline]
pub(crate) fn hash(words: &[u32]) -> u64 {
    const K: u64 = 0x517C_C1B7_2722_0A95;
    let mut h = 0u64;
    let (chunks, rem) = words.as_chunks::<2>();
    for &[lo, hi] in chunks {
        let pair = u64::from(lo) | (u64::from(hi) << 32);
        h = (h.rotate_left(5) ^ pair).wrapping_mul(K);
    }
    if let Some(&last) = rem.first() {
        h = (h.rotate_left(5) ^ u64::from(last)).wrapping_mul(K);
    }
    h
}

/// Non-zero `u64` key packing a `f32`'s bits and the current float mode for [`MemoU64`].
#[inline]
pub(crate) fn f32_key(x: f32) -> u64 {
    u64::from(x.to_bits()) | ((u64::from(mode()) + 1) << 32)
}

/// The current float mode as a key word.
#[inline]
pub(crate) fn mode() -> u32 {
    gekko_fp::fp_mode() as u32
}

#[cfg(test)]
mod tests {
    use gekko_fp::{FpMode, set_fp_mode};

    use crate::math;
    use crate::mtx::Mtx34;
    use crate::vec::Vec3;

    const MODES: [FpMode; 2] = [FpMode::Hardware, FpMode::Slippi];

    struct Bits(u64);

    impl Bits {
        fn next(&mut self) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 32) as u32
        }

        /// Any single, or one in the game's ranges (2^-8 to 2^8, either sign) half the time.
        fn float(&mut self) -> f32 {
            let b = self.next();
            if b & 1 == 0 {
                f32::from_bits(b)
            } else {
                f32::from_bits((b & 0x807F_FFFF) | ((119 + (b >> 24) % 16) << 23))
            }
        }

        fn vec(&mut self) -> Vec3 {
            Vec3::new(self.float(), self.float(), self.float())
        }

        /// One in the game's ranges, so a change to any bit shows in what it's used for.
        fn game(&mut self) -> f32 {
            let b = self.next();
            f32::from_bits((b & 0x807F_FFFF) | ((119 + (b >> 24) % 16) << 23))
        }

        fn game_vec(&mut self) -> Vec3 {
            Vec3::new(self.game(), self.game(), self.game())
        }
    }

    /// Many more inputs than slots, each asked for again soon after (a hit) and again much
    /// later (usually replaced by then): every answer must be the uncached routine's. (The
    /// sine's and cosine's tables are keyed by the float mode like the others, though no single
    /// gives either different bits in the two modes: all 2^32 were tried once.)
    #[test]
    fn sin_and_cos_match_uncached() {
        for mode in MODES {
            set_fp_mode(mode);
            let mut rng = Bits(0x2545_F491_4F6C_DD1D);
            let xs: Vec<f32> = (0..50_000).map(|_| rng.float()).collect();
            for pass in 0..2 {
                for (i, &x) in xs.iter().enumerate() {
                    for y in [x, xs[i / 2]] {
                        let (s, c) = (math::sin_uncached(y), math::cos_uncached(y));
                        assert_eq!(
                            math::sin(y).to_bits(),
                            s.to_bits(),
                            "sin {y:?} {mode:?} {pass}"
                        );
                        assert_eq!(
                            math::cos(y).to_bits(),
                            c.to_bits(),
                            "cos {y:?} {mode:?} {pass}"
                        );
                        let (sc_s, sc_c) = math::sincos(y);
                        assert_eq!(
                            (sc_s.to_bits(), sc_c.to_bits()),
                            (s.to_bits(), c.to_bits()),
                            "sincos {y:?} {mode:?} {pass}"
                        );
                    }
                }
            }
        }
        set_fp_mode(FpMode::Hardware);
    }

    /// Many more inputs than slots, each asked for again soon after (a hit) and again much
    /// later (usually replaced by then): every answer must be the uncached routine's.
    #[test]
    fn srt_matches_uncached() {
        for mode in MODES {
            set_fp_mode(mode);
            let mut rng = Bits(0x9E37_79B9_7F4A_7C15);
            let cases: Vec<_> = (0..20_000)
                .map(|i| {
                    let parent = (i % 3 != 0).then(|| rng.vec());
                    (rng.vec(), rng.vec(), rng.vec(), parent)
                })
                .collect();
            for pass in 0..2 {
                for (i, &(s, r, t, p)) in cases.iter().enumerate() {
                    for (s, r, t, p) in [(s, r, t, p), cases[i / 2]] {
                        let want = Mtx34::srt_uncached(s, r, t, p);
                        let got = Mtx34::srt(s, r, t, p);
                        assert_eq!(
                            bits(&got),
                            bits(&want),
                            "{s:?} {r:?} {t:?} {p:?} {mode:?} {pass}"
                        );
                    }
                }
            }
        }
        set_fp_mode(FpMode::Hardware);
    }

    /// The same input in the other float mode, or without the parent's scale, isn't a hit.
    #[test]
    fn srt_keys_mode_and_parent_scale() {
        let mut rng = Bits(7);
        let (s, t) = (Vec3::new(1.0, 2.0, 3.0), Vec3::default());
        let r = (0..10_000)
            .map(|_| rng.vec())
            .find(|&r| {
                set_fp_mode(FpMode::Slippi);
                let slippi = bits(&Mtx34::srt_uncached(s, r, t, None));
                set_fp_mode(FpMode::Hardware);
                slippi != bits(&Mtx34::srt_uncached(s, r, t, None))
            })
            .expect("a rotation whose matrix differs between the modes");
        for mode in [FpMode::Hardware, FpMode::Slippi, FpMode::Hardware] {
            set_fp_mode(mode);
            let want = bits(&Mtx34::srt_uncached(s, r, t, None));
            assert_eq!(bits(&Mtx34::srt(s, r, t, None)), want, "{mode:?}");
        }
        set_fp_mode(FpMode::Hardware);
        for p in [None, Some(Vec3::default()), None] {
            let want = bits(&Mtx34::srt_uncached(s, r, t, p));
            assert_eq!(bits(&Mtx34::srt(s, r, t, p)), want, "{p:?}");
        }
    }

    /// The camera's routines a frame asks again and again (`Mtx34::look_at`,
    /// `Mtx44::perspective`, the up vector of a roll): many more inputs than slots, each asked
    /// again soon after and much later, in both float modes, every answer the uncached one's.
    #[test]
    fn camera_routines_match_uncached() {
        use crate::hsd::cobj::{up_of_roll, up_of_roll_uncached};
        use crate::mtx::Mtx44;
        let v = |v: Vec3| [v.x, v.y, v.z].map(f32::to_bits);
        let m44 = |m: &Mtx44| m.m.map(|row| row.map(f32::to_bits));
        for mode in MODES {
            set_fp_mode(mode);
            let mut rng = Bits(0xD1B5_4A32_D192_ED03);
            let cases: Vec<_> = (0..5_000)
                .map(|_| {
                    let fov = 1.0 + (rng.next() % 1700) as f32 / 10.0;
                    let near = 0.1 + (rng.next() % 1000) as f32;
                    let persp = (fov, rng.float(), near, near + 1.0 + rng.float().abs());
                    (rng.vec(), rng.vec(), rng.vec(), rng.float(), persp)
                })
                .collect();
            for pass in 0..2 {
                for (i, &(eye, up, target, roll, (fov, aspect, n, f))) in cases.iter().enumerate() {
                    for (eye, up, target, roll, (fov, aspect, n, f)) in
                        [(eye, up, target, roll, (fov, aspect, n, f)), cases[i / 2]]
                    {
                        let what = format!("{mode:?} {pass} {i}");
                        assert_eq!(
                            bits(&Mtx34::look_at(eye, up, target)),
                            bits(&Mtx34::look_at_uncached(eye, up, target)),
                            "look_at {what}"
                        );
                        assert_eq!(
                            m44(&Mtx44::perspective(fov, aspect, n, f)),
                            m44(&Mtx44::perspective_uncached(fov, aspect, n, f)),
                            "perspective {what}"
                        );
                        assert_eq!(
                            v(up_of_roll(eye, roll)),
                            v(up_of_roll_uncached(eye, roll)),
                            "up {what}"
                        );
                    }
                }
            }
        }
        set_fp_mode(FpMode::Hardware);
    }

    fn quat(rng: &mut Bits, f: fn(&mut Bits) -> f32) -> crate::quat::Quat {
        crate::quat::Quat {
            x: f(rng),
            y: f(rng),
            z: f(rng),
            w: f(rng),
        }
    }

    fn mtx(rng: &mut Bits, f: fn(&mut Bits) -> f32) -> Mtx34 {
        let mut m = Mtx34::default();
        for v in m.m.iter_mut().flatten() {
            *v = f(rng);
        }
        m
    }

    /// `Mtx34::concat`'s two paths on the same inputs, bit for bit, in both float modes: the
    /// wide lanes (`gekko_fp::mtx_concat`, where the processor has AVX2 and FMA3), the scalar
    /// lanes the dispatch takes with them off (`set_wide_lanes(false)`, as on any other
    /// processor), and the scalar lanes with the portable fused multiply-add (no FMA3). The
    /// inputs: matrices of the game's values (the wide lanes' ground), of any bits, of the
    /// edge cases alone (quiet and signaling NaNs with payloads, infinities, zeros of both
    /// signs, subnormals, the largest and smallest normals) and mixed into game values, with
    /// zeros and ones mixed in, and sums the Gekko's double rounding fix-up decides.
    #[test]
    fn concat_paths_agree() {
        const EDGES: [u32; 14] = [
            0x7FC0_0000,
            0xFFC0_0001,
            0x7F80_0001,
            0x7FA5_5A5A,
            0x7F80_0000,
            0xFF80_0000,
            0x0000_0000,
            0x8000_0000,
            0x0000_0001,
            0x807F_FFFF,
            0x0040_0000,
            0x7F7F_FFFF,
            0x0080_0000,
            0x8080_0000,
        ];
        let zero_one = |rng: &mut Bits| match rng.next() % 6 {
            0 => 0.0,
            1 => -0.0,
            2 => 1.0,
            _ => rng.game(),
        };
        let edge = |rng: &mut Bits| f32::from_bits(EDGES[rng.next() as usize % EDGES.len()]);
        let some_edges = |rng: &mut Bits| {
            if rng.next().is_multiple_of(12) {
                f32::from_bits(EDGES[rng.next() as usize % EDGES.len()])
            } else {
                rng.game()
            }
        };
        let mut wide_ran = 0;
        let mut check = |a: &Mtx34, b: &Mtx34, what: &str| {
            gekko_fp::set_wide_lanes(true);
            wide_ran += usize::from(gekko_fp::mtx_concat(&a.m, &b.m).is_some());
            let wide = bits(&a.concat(b));
            gekko_fp::set_wide_lanes(false);
            let scalar = bits(&a.concat(b));
            gekko_fp::set_wide_lanes(true);
            gekko_fp::set_portable_fma(true);
            let portable = bits(&a.concat(b));
            gekko_fp::set_portable_fma(false);
            assert_eq!(wide, scalar, "{a:?} · {b:?} {what}: wide against scalar");
            assert_eq!(
                wide, portable,
                "{a:?} · {b:?} {what}: against the portable FMA"
            );
            assert_eq!(wide, bits(&a.concat_scalar(b)), "{a:?} · {b:?} {what}");
        };
        for mode in MODES {
            set_fp_mode(mode);
            let mut rng = Bits(0x6A09_E667_F3BC_C909);
            for i in 0..100_000 {
                let f: fn(&mut Bits) -> f32 = match i % 5 {
                    0 | 1 => Bits::game,
                    2 => Bits::float,
                    3 => zero_one,
                    _ if i % 10 == 4 => edge,
                    _ => some_edges,
                };
                let (a, b) = (mtx(&mut rng, f), mtx(&mut rng, f));
                check(&a, &b, &format!("{mode:?} {i}"));
            }
            // 2^-12 (1 + 2^-23) · 2^-12 (1 - 2^-23) added to 1 + 2^-23 rounds in double to
            // exactly halfway between two singles, from below: the Gekko keeps the lower.
            let mut a = Mtx34::IDENTITY;
            a.m[0][1] = f32::from_bits(0x3980_0001);
            let mut b = Mtx34::IDENTITY;
            b.m[0][0] = f32::from_bits(0x3F80_0001);
            b.m[1][0] = f32::from_bits(0x397F_FFFE);
            check(&a, &b, &format!("{mode:?} halfway"));
            if mode == FpMode::Hardware {
                assert_eq!(a.concat(&b).m[0][0].to_bits(), 0x3F80_0001);
            }
        }
        set_fp_mode(FpMode::Hardware);
        gekko_fp::set_wide_lanes(true);
        if gekko_fp::wide_lanes() {
            assert!(wide_ran > 100_000, "the wide lanes ran {wide_ran} times");
        }
    }

    /// A joint's made matrix: its flags, scale, rotation, translation, parent's scale and
    /// parent's matrix.
    type Made = (
        u32,
        Vec3,
        crate::quat::Quat,
        Vec3,
        Option<Vec3>,
        Option<Mtx34>,
    );

    fn made(slot: u32, (f, s, r, t, ps, p): Made) -> Mtx34 {
        crate::hsd::jobj::made_matrix(slot, f, s, r, t, ps, p.as_ref())
    }

    fn made_uncached((f, s, r, t, ps, p): Made) -> Mtx34 {
        crate::hsd::jobj::made_matrix_uncached(f, s, r, t, ps, p.as_ref())
    }

    /// Joints made in many slots (more than the table holds, so slots collide), each made
    /// again at once (a hit) and again much later from another slot: every answer must be the
    /// uncached routine's, in both float modes.
    #[test]
    fn made_matrix_matches_uncached() {
        use crate::hsd::jobj::USE_QUATERNION;
        for mode in MODES {
            set_fp_mode(mode);
            let mut rng = Bits(0xD1B5_4A32_D192_ED03);
            let cases: Vec<Made> = (0..20_000)
                .map(|i| {
                    let flags = if i % 5 == 0 { USE_QUATERNION } else { 0 };
                    let ps = (i % 3 != 0).then(|| rng.vec());
                    let p = (i % 4 != 0).then(|| mtx(&mut rng, Bits::float));
                    (
                        flags,
                        rng.vec(),
                        quat(&mut rng, Bits::float),
                        rng.vec(),
                        ps,
                        p,
                    )
                })
                .collect();
            for pass in 0..2 {
                for (i, &c) in cases.iter().enumerate() {
                    for (slot, c) in [(i as u32, c), (i as u32, c), (i as u32 * 7, cases[i / 2])] {
                        assert_eq!(
                            bits(&made(slot, c)),
                            bits(&made_uncached(c)),
                            "{c:?} {mode:?} {pass}"
                        );
                    }
                }
            }
        }
        set_fp_mode(FpMode::Hardware);
    }

    /// Every input is part of the key: a joint made in one slot, then again with one input
    /// changed (each word of each, the float mode, the quaternion flag, a parent scale or
    /// parent coming or going), gets the uncached routine's matrix, never the kept one.
    #[test]
    fn made_matrix_keys_every_input() {
        use crate::hsd::jobj::USE_QUATERNION;
        let mut rng = Bits(0x8C3B_4D2E_11F0_7A65);
        let base: Made = (
            0,
            rng.game_vec(),
            quat(&mut rng, Bits::game),
            rng.game_vec(),
            Some(rng.game_vec()),
            Some(mtx(&mut rng, Bits::game)),
        );
        // A rotation (any singles) whose matrix differs between the float modes.
        let mode_case = (0..10_000)
            .map(|_| {
                (
                    base.0,
                    base.1,
                    quat(&mut rng, Bits::float),
                    base.3,
                    base.4,
                    base.5,
                )
            })
            .find(|&c| {
                set_fp_mode(FpMode::Slippi);
                let slippi = bits(&made_uncached(c));
                set_fp_mode(FpMode::Hardware);
                slippi != bits(&made_uncached(c))
            })
            .expect("a rotation whose matrix differs between the modes");
        let bump = |v: f32| f32::from_bits(v.to_bits() ^ 0x1000);
        // Pairs: a joint made first, then the same joint with one input changed.
        let mut variants: Vec<(Made, Made)> = Vec::new();
        for k in 0..3 {
            let mut c = base;
            let s = [&mut c.1.x, &mut c.1.y, &mut c.1.z];
            *s[k] = bump(*s[k]);
            variants.push((base, c));
            let mut c = base;
            let t = [&mut c.3.x, &mut c.3.y, &mut c.3.z];
            *t[k] = bump(*t[k]);
            variants.push((base, c));
            let mut c = base;
            let ps = c.4.as_mut().unwrap();
            let ps = [&mut ps.x, &mut ps.y, &mut ps.z];
            *ps[k] = bump(*ps[k]);
            variants.push((base, c));
        }
        for flags in [0, USE_QUATERNION] {
            let from = (flags, base.1, base.2, base.3, base.4, base.5);
            for k in 0..4 {
                let mut c = from;
                let r = [&mut c.2.x, &mut c.2.y, &mut c.2.z, &mut c.2.w];
                *r[k] = bump(*r[k]);
                variants.push((from, c));
            }
        }
        for k in 0..12 {
            let mut c = base;
            let p = c.5.as_mut().unwrap();
            p.m[k / 4][k % 4] = bump(p.m[k / 4][k % 4]);
            variants.push((base, c));
        }
        let (f, s, r, t, ps, p) = base;
        variants.push((base, (USE_QUATERNION, s, r, t, ps, p)));
        // A quaternion whose w is zero, the word an Euler joint keys its w as.
        let r0 = crate::quat::Quat { w: 0.0, ..r };
        variants.push(((f, s, r0, t, ps, p), (USE_QUATERNION, s, r0, t, ps, p)));
        variants.push((base, (f, s, r, t, None, p)));
        variants.push((base, (f, s, r, t, ps, None)));
        // A parent scale or parent of all zeros, as their absence keys them.
        let (no_ps, no_p) = ((f, s, r, t, None, p), (f, s, r, t, ps, None));
        variants.push((no_ps, (f, s, r, t, Some(Vec3::default()), p)));
        variants.push((no_p, (f, s, r, t, ps, Some(Mtx34::default()))));
        for (i, (from, v)) in variants.into_iter().enumerate() {
            for mode in [FpMode::Hardware, FpMode::Slippi] {
                set_fp_mode(mode);
                made(9, from);
                assert_eq!(bits(&made(9, v)), bits(&made_uncached(v)), "{i} {mode:?}");
            }
        }
        // The same joint in the other float mode.
        set_fp_mode(FpMode::Hardware);
        made(9, mode_case);
        set_fp_mode(FpMode::Slippi);
        assert_eq!(
            bits(&made(9, mode_case)),
            bits(&made_uncached(mode_case)),
            "mode"
        );
        set_fp_mode(FpMode::Hardware);
    }

    /// `Mtx34::concat_translation` and `Mtx34::concat_scale` match `Mtx34::concat_scalar`
    /// bit for bit across game values, signed zeros, unit scale, subnormals, infinities, NaNs,
    /// and halfway sums in both float modes.
    #[test]
    fn concat_translation_and_scale_match_concat() {
        const EDGES: [u32; 14] = [
            0x7FC0_0000,
            0xFFC0_0001,
            0x7F80_0001,
            0x7FA5_5A5A,
            0x7F80_0000,
            0xFF80_0000,
            0x0000_0000,
            0x8000_0000,
            0x0000_0001,
            0x807F_FFFF,
            0x0040_0000,
            0x7F7F_FFFF,
            0x0080_0000,
            0x8080_0000,
        ];
        fn zero_one(rng: &mut Bits) -> f32 {
            match rng.next() % 7 {
                0 => 0.0,
                1 => -0.0,
                2 => 1.0,
                3 => -1.0,
                _ => rng.game(),
            }
        }
        fn edge(rng: &mut Bits) -> f32 {
            f32::from_bits(EDGES[rng.next() as usize % EDGES.len()])
        }
        fn some_edges(rng: &mut Bits) -> f32 {
            if rng.next().is_multiple_of(8) {
                edge(rng)
            } else {
                zero_one(rng)
            }
        }
        fn tiny_and_zero(rng: &mut Bits) -> f32 {
            match rng.next() % 8 {
                0 => 0.0,
                1 => -0.0,
                2 => 1.0,
                3 => -1.0,
                4 => 1e-30,
                5 => -1e-30,
                6 => 1e-20,
                _ => -1e-20,
            }
        }
        for mode in MODES {
            set_fp_mode(mode);
            let mut rng = Bits(0xA076_1D64_78BD_642F ^ mode as u64);
            for i in 0..100_000 {
                let f: fn(&mut Bits) -> f32 = match i % 6 {
                    0 => Bits::game,
                    1 => zero_one,
                    2 => Bits::float,
                    3 => some_edges,
                    4 => tiny_and_zero,
                    _ => edge,
                };
                let a = mtx(&mut rng, f);
                let (x, y, z) = if i % 7 == 0 {
                    (1.0, 1.0, 1.0)
                } else {
                    (f(&mut rng), f(&mut rng), f(&mut rng))
                };
                assert_eq!(
                    bits(&a.concat_translation(x, y, z)),
                    bits(&a.concat_scalar(&Mtx34::translation(x, y, z))),
                    "concat_translation {mode:?} {i} {a:?} ({x:?},{y:?},{z:?})"
                );
                assert_eq!(
                    bits(&a.concat_scale(x, y, z)),
                    bits(&a.concat_scalar(&Mtx34::scale(x, y, z))),
                    "concat_scale {mode:?} {i} {a:?} ({x:?},{y:?},{z:?})"
                );
            }
        }
        set_fp_mode(FpMode::Hardware);
    }

    #[test]
    #[allow(clippy::neg_cmp_op_on_partial_ord)]
    fn sqrt_and_vec_fast_paths_match_reference() {
        use gekko_fp as fp;
        fn ref_sqrt_reg(xr: f64, steps: usize) -> f64 {
            if !(xr > 0.0) {
                return xr;
            }
            let mut g = fp::frsqrte(xr);
            for _ in 0..steps {
                let gg = fp::fmul(g, g);
                let half = fp::fmul(0.5, g);
                g = fp::fmul(half, fp::fnmsub(xr, gg, 3.0));
            }
            fp::frsp(fp::fmul(xr, g))
        }
        const EDGES: [u32; 16] = [
            0x0000_0000,
            0x8000_0000,
            0x0000_0001,
            0x007F_FFFF,
            0x0080_0000,
            0x3F80_0000,
            0x7F7F_FFFF,
            0x7F80_0000,
            0xFF80_0000,
            0x7FC0_0000,
            0x7FC0_0001,
            0x7F80_0001,
            0xFFC0_0001,
            0xBF80_0000,
            0x8000_0001,
            0x8080_0000,
        ];
        for mode in MODES {
            set_fp_mode(mode);
            let mut rng = Bits(0x9E37_79B9_7F4A_7C15 ^ mode as u64);
            for &b in &EDGES {
                let x = f32::from_bits(b);
                let xr = fp::lfs(b);
                assert_eq!(
                    math::sqrt(x).to_bits(),
                    if !(xr > 0.0) {
                        b
                    } else {
                        fp::stfs(ref_sqrt_reg(xr, 3))
                    },
                    "sqrt edge {mode:?} {b:08X}"
                );
                assert_eq!(
                    math::sqrt_accurate(x).to_bits(),
                    if !(xr > 0.0) {
                        b
                    } else {
                        fp::stfs(ref_sqrt_reg(xr, 4))
                    },
                    "sqrt_accurate edge {mode:?} {b:08X}"
                );
                assert_eq!(
                    math::sqrt_reg(xr).to_bits(),
                    ref_sqrt_reg(xr, 3).to_bits(),
                    "sqrt_reg edge {mode:?} {b:08X}"
                );
            }
            for i in 0..50_000 {
                let b1 = if i % 4 == 0 {
                    EDGES[rng.next() as usize % EDGES.len()]
                } else {
                    rng.next()
                };
                let b2 = if i % 4 == 0 {
                    EDGES[rng.next() as usize % EDGES.len()]
                } else {
                    rng.next()
                };
                let x = f32::from_bits(b1);
                let y = f32::from_bits(b2);
                let xr = fp::lfs(b1);
                let yr = fp::lfs(b2);
                assert_eq!(
                    math::sqrt(x).to_bits(),
                    if !(xr > 0.0) {
                        b1
                    } else {
                        fp::stfs(ref_sqrt_reg(xr, 3))
                    },
                    "sqrt {mode:?} {i} {b1:08X}"
                );
                assert_eq!(
                    math::sqrt_accurate(x).to_bits(),
                    if !(xr > 0.0) {
                        b1
                    } else {
                        fp::stfs(ref_sqrt_reg(xr, 4))
                    },
                    "sqrt_accurate {mode:?} {i} {b1:08X}"
                );
                assert_eq!(
                    math::sqrt_reg(xr).to_bits(),
                    ref_sqrt_reg(xr, 3).to_bits(),
                    "sqrt_reg {mode:?} {i} {b1:08X}"
                );
                let v1 = Vec3::new(x, y, x);
                let v2 = Vec3::new(y, x, y);
                let add = v1 + v2;
                let sub = v1 - v2;
                let neg = -v1;
                assert_eq!(
                    add.x.to_bits(),
                    fp::stfs(fp::fadds(xr, yr)),
                    "add {mode:?} {i}"
                );
                assert_eq!(
                    sub.x.to_bits(),
                    fp::stfs(fp::fsubs(xr, yr)),
                    "sub {mode:?} {i}"
                );
                assert_eq!(neg.x.to_bits(), fp::stfs(fp::fneg(xr)), "neg {mode:?} {i}");
            }
        }
        set_fp_mode(FpMode::Hardware);
    }

    #[test]
    fn memo_u64_reentrant_default_is_sound() {
        use std::cell::Cell;

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        struct ReentrantVal(u32);

        thread_local! {
            static REENTERED: Cell<bool> = const { Cell::new(false) };
            static TABLE: super::MemoU64<ReentrantVal, 4> = const { super::MemoU64::new() };
        }

        impl Default for ReentrantVal {
            fn default() -> Self {
                if !REENTERED.with(|r| r.replace(true)) {
                    let inner = super::MemoU64::get(&TABLE, 2, || ReentrantVal(22));
                    assert_eq!(inner, ReentrantVal(22));
                }
                ReentrantVal(0)
            }
        }

        let outer = super::MemoU64::get(&TABLE, 1, || ReentrantVal(11));
        assert_eq!(outer, ReentrantVal(11));
        assert!(REENTERED.with(Cell::get));
        // Both keys remain readable from the initialized table.
        assert_eq!(
            super::MemoU64::get(&TABLE, 1, || ReentrantVal(99)),
            ReentrantVal(11)
        );
        assert_eq!(
            super::MemoU64::get(&TABLE, 2, || ReentrantVal(99)),
            ReentrantVal(22)
        );
    }

    fn bits(m: &Mtx34) -> [[u32; 4]; 3] {
        m.m.map(|row| row.map(f32::to_bits))
    }
}
