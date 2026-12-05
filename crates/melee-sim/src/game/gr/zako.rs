//! The stage's enemy spawner, `melee/gr/grzakogenerator.c`: 81 spawn slots tied to points of
//! interest, which spawn their enemy (or a stage's trophy) when their point is inside the blast
//! zones and, unless forced, off camera. Every stage runs one; Final Destination's has no enemy
//! table and no such points, so its scan finds nothing.

// NaN takes the original's branches, which negated comparisons spell out.
#![allow(clippy::neg_cmp_op_on_partial_ord)]

use gekko_fp as fp;
use melee_data::archive::{Archives as DataArchives, DataRef};

use super::super::state::{Game, Running};
use super::stage;
use crate::fpu::reg;
use crate::game::it::ItKind;
use crate::hsd::gobj::GObjId;

/// A spawn slot (`grZakoGenerator_Entry`).
#[derive(melee_derive::CloneFrom, Debug, Default, PartialEq, melee_derive::StateEq)]
pub struct Slot {
    /// The point of interest it spawns at, or -1 for a free slot.
    pub point: i16,
    /// Ticks until it spawns, or -1 never.
    pub timer: i16,
    /// What it spawned, while that lives.
    pub item: Option<GObjId>,
    /// The trophy a coin slot holds (`x8`). The slots' setup (`grZakoGenerator_801CA67C`)
    /// leaves it as the heap block held it (the heap's image's word, none where it doesn't
    /// know it), and it's read only for a trophy point's slot, which
    /// `grZakoGenerator_801CAEB0` writes first (engine.md).
    #[doc(alias("x8"))]
    pub trophy: Option<i32>,
}

/// The spawner's globals (`lbl_8049F030`).
#[derive(melee_derive::CloneFrom, Debug, Default, PartialEq, melee_derive::StateEq)]
pub struct Zako {
    /// The stage's enemy table (`grZakoGenerator_SpawnDesc` entries), if it has one.
    pub spawns: Option<DataRef>,
    /// The slots (`grZakoGenerator_Data`, a heap block), once the spawner has started.
    pub slots: Option<Vec<Slot>>,
    /// Where the next scan starts (`x8`).
    pub cursor: i16,
    /// `xA`'s bits, `b0` (scanning on) first.
    pub flags: u8,
    /// The slots' block in the scene's heap, 0 where the model doesn't know it.
    pub addr: u32,
}

impl Zako {
    pub fn active(&self) -> bool {
        self.flags & 0x80 != 0
    }
}

/// The slots, set up as `grZakoGenerator_801CA67C` allocates them: 80 slots for points
/// 0x20 on, and one free; scanning on from slot 0.
#[doc(alias = "grZakoGenerator_801CA67C")]
pub fn new_slots(game: &mut Game, data: &DataArchives) -> Vec<Slot> {
    // The slots' block (`grZakoGenerator_Data`), which the scene's heap keeps.
    let at = crate::hsd::heap::mem_alloc(0x3CC);
    game.gr.zako.addr = at;
    // Each slot's trophy word as the block held it, where the heap's image knows it.
    let left = crate::game::leftovers::bytes_known(data, at, 0x3CC);
    let trophy_left = |i: usize| {
        let (b, k) = left.as_ref()?;
        let r = 0xC * i + 8..0xC * i + 0xC;
        k[r.clone()]
            .iter()
            .all(|&k| k)
            .then(|| i32::from_be_bytes(b[r].try_into().expect("a word")))
    };
    let mut slots: Vec<Slot> = (0..80)
        .map(|i| Slot {
            point: i + 0x20,
            trophy: trophy_left(i as usize),
            ..Slot::default()
        })
        .collect();
    slots.push(Slot {
        point: -1,
        trophy: trophy_left(80),
        ..Slot::default()
    });
    game.gr.zako.flags |= 0x80;
    game.gr.zako.cursor = 0;
    slots
}

/// Starts the spawner with a stage's enemy table, `grZakoGenerator_801CAE04`: its GObj and
/// process.
#[doc(alias = "grZakoGenerator_801CAE04")]
pub fn start(game: &mut Game, data: &DataArchives, spawns: Option<DataRef>) -> GObjId {
    let slots = new_slots(game, data);
    let gobj = game.world.create(2, 4, 0);
    game.world
        .setup_proc(gobj, super::super::handles::CodeRef(0x801C_ADBC), 0);
    game.gr.zako.spawns = spawns;
    game.gr.zako.slots = Some(slots);
    gobj
}

/// The spawner's process, `fn_801CADBC`: a scan that spawns only off camera.
#[doc(alias = "fn_801CADBC")]
pub fn proc(r: &mut Running, _gobj: GObjId) {
    scan(r, false);
}

/// Scans the slots once around from the cursor, `grZakoGenerator_801CA8B4`: free slots of
/// living spawns are skipped, waiting ones count down, and a due one spawns if its point is
/// inside the blast zones and, unless `anywhere`, outside the area between the blast zones
/// and the camera limits' midpoints.
#[doc(alias = "grZakoGenerator_801CA8B4")]
pub fn scan(r: &mut Running, anywhere: bool) {
    let data = r.data;
    let game = &mut *r.game;
    if game.gr.zako.slots.is_none() || !game.gr.zako.active() {
        return;
    }
    let right = reg(stage::blast_right(game));
    let left = reg(stage::blast_left(game));
    let top = reg(stage::blast_top(game));
    let bottom = reg(stage::blast_bottom(game));
    let mid = |a: f64, b: f32| fp::fmuls(0.5, fp::fadds(a, reg(b)));
    let cam_right = mid(right, stage::cam_right(game));
    let cam_left = mid(left, stage::cam_left(game));
    let cam_top = mid(top, stage::cam_top(game));
    let cam_bottom = mid(bottom, stage::cam_bottom(game));
    let start = i32::from(game.gr.zako.cursor);
    let mut idx = start;
    for _ in 0..0xFF {
        let game = &mut *r.game;
        let slot = &game.gr.zako.slots.as_ref().unwrap()[idx as usize];
        if slot.point != -1 && slot.item.is_none() && slot.timer != -1 {
            if slot.timer > 0 {
                game.gr.zako.slots.as_mut().unwrap()[idx as usize].timer -= 1;
            } else if let Some(pos) = super::ground::point(game, data, slot.point.into()) {
                let (x, y) = (reg(pos.x), reg(pos.y));
                let off_camera =
                    !(cam_left < x) || !(x < cam_right) || !(cam_bottom < y) || !(y < cam_top);
                if left < x && x < right && bottom < y && y < top && (anywhere || off_camera) {
                    let slot = &game.gr.zako.slots.as_ref().unwrap()[idx as usize];
                    let k = slot.point;
                    if (0xDC..=0xFB).contains(&k) {
                        let trophy = slot
                            .trophy
                            .expect("stale read: a spawner slot's trophy (x8) before it's written");
                        if trophy != -1
                            && let Some(item) = trophy_at_point(r, trophy, k.into())
                        {
                            r.game.gr.zako.slots.as_mut().unwrap()[idx as usize].item = Some(item);
                        }
                    } else if let Some(spawns) = game.gr.zako.spawns {
                        let desc = spawns.at(4 * u32::from((k - 0x20) as u16));
                        let kind = i32::from(data.u16(desc));
                        let variant = i32::from(data.u8(desc.at(2)));
                        if let Some(item) = spawn_enemy(r, kind, variant, pos) {
                            r.game.gr.zako.slots.as_mut().unwrap()[idx as usize].item = Some(item);
                            crate::game::it::zako::common(r.game, item).set_idx(idx);
                        }
                    }
                }
            }
        }
        idx += 1;
        if idx >= 0x51 {
            idx = 0;
        }
        if idx == start {
            break;
        }
    }
    r.game.gr.zako.cursor = idx as i16;
}

/// A trophy's coin at a stage point, `Ground_801C58E0`: the point's place
/// (`Ground_801C2D24`), the coin holding the trophy (`it_802F2094`) and the trophy's mark
/// taken off (`Toy_80304A58`).
#[doc(alias = "Ground_801C58E0")]
fn trophy_at_point(r: &mut Running, trophy: i32, point: i32) -> Option<GObjId> {
    let pos = super::ground::point(r.game, r.data, point)
        .expect("stale read: Ground_801C58E0's point before it's written");
    let item = super::super::it::kinds::trophycoin::spawn(r, None, pos, trophy, 0);
    r.toy_unmark(trophy);
    item
}

/// One of the spawner's enemies at `pos`, by its table's kind and number (`x2`), as
/// `grZakoGenerator_801CA8B4` spawns them: none for a kind the switch doesn't name.
fn spawn_enemy(r: &mut Running, kind: i32, variant: i32, pos: crate::vec::Vec3) -> Option<GObjId> {
    use crate::game::it::{kinds, zako as itzako};
    match ItKind::of(kind) {
        ItKind::Goomba | ItKind::Octorok | ItKind::Topi | ItKind::PolarBear => {
            itzako::spawn(r, ItKind::from_raw(kind), Some(pos), None, None, true)
        }
        ItKind::ReDead => kinds::redead::spawn(r, pos, -1),
        ItKind::KoopaTroopa => kinds::koopa_troopa::spawn(r, variant, pos, None, -1),
        ItKind::KoopaParatroopa => kinds::koopa_paratroopa::spawn(r, variant, pos, -1),
        ItKind::LikeLike => kinds::like_like::spawn(r, variant, pos),
        _ => None,
    }
}

/// A scan that spawns on camera too, `grZakoGenerator_801CADE0`.
#[doc(alias = "grZakoGenerator_801CADE0")]
pub fn scan_anywhere(r: &mut Running) {
    scan(r, true);
}

/// Gives the free slot past the points' (slot 80, while free) a point of interest and a
/// trophy, `grZakoGenerator_801CAEB0`.
#[doc(alias = "grZakoGenerator_801CAEB0")]
pub fn set_trophy_slot(game: &mut Game, trophy: i32, point: i32) {
    let slots = game
        .gr
        .zako
        .slots
        .as_mut()
        .expect("grzakogenerator.c: slots");
    for slot in &mut slots[80..] {
        if slot.point == -1 {
            slot.point = point as i16;
            slot.trophy = Some(trophy);
            slot.item = None;
        }
    }
}

/// The spawner's half of a trophy's coin leaving (`grZakoGenerator_801CAC14` and
/// `grZakoGenerator_801CACB8`, from the item's destroy and KO callbacks): the trophy point's
/// slot (the last) forgets the coin, and frees its point too when `free_point` (a KO).
pub fn trophy_coin_left(game: &mut Game, coin: GObjId, free_point: bool) {
    let slots = game
        .gr
        .zako
        .slots
        .as_mut()
        .expect("grzakogenerator.c: slots");
    for slot in &mut slots[80..81] {
        if slot.item == Some(coin) {
            if free_point {
                slot.point = -1;
            }
            slot.item = None;
        }
    }
}

/// The spawner's half of an enemy's destroy callback (`grZakoGenerator_801CAC14`): its slot
/// `idx` forgets it and spawns again in 2 ticks.
pub fn enemy_destroyed(game: &mut Game, idx: i32) {
    let slot = &mut game
        .gr
        .zako
        .slots
        .as_mut()
        .expect("grzakogenerator.c: slots")[idx as usize];
    slot.item = None;
    slot.timer = 2;
}

/// The spawner's half of an enemy's KO (`grZakoGenerator_801CACB8`): its slot `idx` forgets
/// it, and spawns again in 0x708 ticks if the stage's enemy table says it respawns, else
/// never.
pub fn enemy_kod(game: &mut Game, data: &DataArchives, idx: i32) {
    let z = &mut game.gr.zako;
    let slots = z.slots.as_mut().expect("grzakogenerator.c: slots");
    let off = u32::from((slots[idx as usize].point - 0x20) as u16);
    slots[idx as usize].item = None;
    let spawns = z.spawns.expect("grzakogenerator.c: an enemy table");
    let respawn = data.u8(spawns.at(4 * off + 3));
    game.gr.zako.slots.as_mut().unwrap()[idx as usize].timer =
        if respawn == 1 { 0x708 } else { -1 };
}

/// Stops the spawner and clears its enemies, `grZakoGenerator_801CAF08`: scanning off, every
/// containers' monster and adventure enemy no one holds or grabbed destroyed (kinds 0x2B to
/// 0x2F and 0xD0 to 0xE7), and every coin.
#[doc(alias = "grZakoGenerator_801CAF08")]
pub fn clear_enemies(r: &mut Running) {
    r.game.gr.zako.flags &= !0x80;
    let mut cur = r.game.world.first_in(crate::game::it::P_LINK_ITEM);
    while let Some(c) = cur {
        let next = r.game.world.gobj(c).next;
        let kind = crate::game::it::item(r.game, c).kind;
        if (0x2B..0x30).contains(&kind.id()) || (0xD0..0xE8).contains(&kind.id()) {
            if crate::game::it::lib26b1::free_to_take(r.game, c) {
                crate::game::it::item::destroy(r, c);
            }
        } else if kind == ItKind::Trophy {
            crate::game::it::item::destroy(r, c);
        }
        cur = next;
    }
}

/// Turns the spawner's scanning on or off, `grZakoGenerator_801CAEF0`.
#[doc(alias = "grZakoGenerator_801CAEF0")]
pub fn set_active(game: &mut Game, on: bool) {
    let z = &mut game.gr.zako;
    z.flags = (z.flags & !0x80) | if on { 0x80 } else { 0 };
}

/// A spawn configuration (`grZakoGenerator_Config`, a heap block, with its spawns'): lines in
/// a stage object's joint (`spawn_descs`, a table in the executable, by address), where each
/// line crosses a height it calls back with the crossing and its index (always, or by chance
/// `x10`, or keeping one generator there when `x10` is negative).
#[derive(melee_derive::CloneFrom, Debug, PartialEq, melee_derive::StateEq)]
pub struct SpawnConfig {
    /// The block's address and its spawns' (`spawns`).
    pub addr: u32,
    pub spawns_addr: u32,
    pub descs: u32,
    pub count: i32,
    pub callback: super::super::handles::CodeRef,
    /// The chance a line calls back (`x10`): always when negative, keeping one generator there.
    #[doc(alias("x10"))]
    pub chance: f32,
    pub generator: Option<crate::hsd::generator::GeneratorId>,
    /// `x18`: set to 0, read by nothing.
    #[doc(alias("x18"))]
    pub spare: i32,
    /// Each line's ends in the world, last placed.
    pub spawns: Vec<[crate::vec::Vec3; 2]>,
}

/// A new spawn configuration, `grZakoGenerator_801CA394`: its console heap address (0 when the
/// allocator model is off) and its scene-local table index. Its spawns' block is uncleared heap,
/// written as each line is first placed (`grZakoGenerator_801CA43C`): until then it holds what the
/// block held, which a session's heap image knows (docs/engine.md, a session's heap leftovers),
/// else zero.
#[doc(alias = "grZakoGenerator_801CA394")]
pub fn new_config(
    game: &mut Game,
    data: &melee_data::archive::Archives,
    descs: u32,
    count: i32,
    callback: super::super::handles::CodeRef,
    chance: f32,
) -> (u32, u16) {
    let addr = crate::hsd::heap::mem_alloc(0x1C);
    let spawns_addr = crate::hsd::heap::mem_alloc((count * 0x18) as u32);
    let left = crate::hsd::heap::image_on()
        .then(|| {
            crate::hsd::heap::with(|h| {
                h.image
                    .leftover_bytes(data, spawns_addr, (count * 0x18) as u32)
                    .0
            })
        })
        .flatten();
    let spawns = (0..count as usize)
        .map(|i| {
            let f = |o: usize| {
                left.as_ref().map_or(0.0, |b| {
                    let at = 0x18 * i + o;
                    f32::from_bits(u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]))
                })
            };
            let v = |o: usize| crate::vec::Vec3 {
                x: f(o),
                y: f(o + 4),
                z: f(o + 8),
            };
            [v(0), v(0xC)]
        })
        .collect();
    let id =
        u16::try_from(game.gr.spawn_configs.len()).expect("grzakogenerator.c: too many configs");
    game.gr.spawn_configs.push(SpawnConfig {
        addr,
        spawns_addr,
        descs,
        count,
        callback,
        chance,
        generator: None,
        spare: 0,
        spawns,
    });
    (addr, id)
}

/// The spawn configuration at `addr`.
pub fn config(game: &mut Game, addr: u32) -> &mut SpawnConfig {
    game.gr
        .spawn_configs
        .iter_mut()
        .find(|c| c.addr == addr)
        .expect("grzakogenerator.c: a spawn configuration")
}

/// Runs a spawn configuration by its console address (for leaf checks and imported snapshots).
#[doc(alias = "grZakoGenerator_801CA43C")]
pub fn run_config(
    r: &mut Running,
    addr: u32,
    jobj: Option<crate::hsd::jobj::JObjId>,
    height: f32,
) -> i32 {
    run_config_id(r, addr, None, jobj, height)
}

/// Runs a spawn configuration, `grZakoGenerator_801CA43C`: looks it up by scene-local `id` when
/// present (so heapless Slippi matches where `addr == 0` still run Brinstar lava bubbles and
/// Corneria splashes and draw RNG identically), falling back to `addr` for imported snapshots.
pub fn run_config_id(
    r: &mut Running,
    addr: u32,
    id: Option<u16>,
    jobj: Option<crate::hsd::jobj::JObjId>,
    height: f32,
) -> i32 {
    if jobj.is_none() {
        return 0;
    }
    let idx = if let Some(id) = id {
        usize::from(id)
    } else if addr == 0 {
        return 0;
    } else {
        r.game
            .gr
            .spawn_configs
            .iter()
            .position(|c| c.addr == addr)
            .expect("grzakogenerator.c: a spawn configuration")
    };
    let c = &r.game.gr.spawn_configs[idx];
    let (descs, count) = (c.descs, c.count);
    let lines = match c.callback.0 {
        super::brinstar::STAGE_BUBBLES | super::brinstar::ISLAND_BUBBLES => {
            super::brinstar::lines(descs)
        }
        super::corneria::SPLASH_FRONT | super::corneria::SPLASH_BACK => {
            super::corneria::lines(descs)
        }
        other => panic!("a spawn configuration with callback {other:#010x}"),
    };
    for i in 0..count as usize {
        let p0 =
            crate::lb::joint::world_position(&mut r.game.objs, r.data, jobj, Some(lines[2 * i]));
        let p1 = crate::lb::joint::world_position(
            &mut r.game.objs,
            r.data,
            jobj,
            Some(lines[2 * i + 1]),
        );
        r.game.gr.spawn_configs[idx].spawns[i] = [p0, p1];
    }
    let h = reg(height);
    let mut spawned = 0;
    for i in 0..count {
        let c = &r.game.gr.spawn_configs[idx];
        let [p0, p1] = c.spawns[i as usize];
        let (chance, cb) = (reg(c.chance), c.callback);
        let (y0, y1) = (reg(p0.y), reg(p1.y));
        if !(y0 > h && y1 > h || y0 < h && y1 < h) {
            if chance < 0.0 || reg(r.game.objs.rng.draw_f32()) < chance {
                let dy = fp::fsubs(y1, y0);
                let t = if (if dy < 0.0 { fp::fneg(dy) } else { dy }) > reg(0.0001) {
                    fp::fdivs(fp::fsubs(h, y0), dy)
                } else {
                    reg(r.game.objs.rng.draw_f32())
                };
                let lerp = |a: f32, b: f32| {
                    crate::fpu::mem(fp::fmadds(t, fp::fsubs(reg(b), reg(a)), reg(a)))
                };
                let pos = crate::vec::Vec3::new(lerp(p0.x, p1.x), height, lerp(p0.z, p1.z));
                if chance < 0.0 {
                    unimplemented!("a spawn configuration that keeps its generator");
                }
                match cb.0 {
                    super::corneria::SPLASH_FRONT | super::corneria::SPLASH_BACK => {
                        super::corneria::splash(r, cb.0, pos)
                    }
                    _ => super::brinstar::lava_bubble(r, cb.0, pos, i),
                }
                spawned += 1;
            }
        } else if chance < 0.0 {
            unimplemented!("a spawn configuration that keeps its generator");
        }
    }
    spawned
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::handles::CodeRef;

    #[test]
    fn heapless_spawn_configs_get_distinct_ids_and_do_not_skip_on_zero_addr() {
        let mut game = Game::default();
        let data = melee_data::archive::Archives::default();
        // With no allocator model lent, `mem_alloc` returns 0 for both configs.
        let (addr0, id0) = new_config(
            &mut game,
            &data,
            super::super::corneria::FRONT_LINES,
            1,
            CodeRef(super::super::corneria::SPLASH_FRONT),
            0.0,
        );
        let (addr1, id1) = new_config(
            &mut game,
            &data,
            super::super::corneria::BACK_LINES,
            2,
            CodeRef(super::super::corneria::SPLASH_BACK),
            0.0,
        );
        assert_eq!((addr0, addr1), (0, 0));
        assert_eq!((id0, id1), (0, 1));
        assert_eq!(game.gr.spawn_configs.len(), 2);
        assert_eq!(
            game.gr.spawn_configs[usize::from(id0)].callback.0,
            super::super::corneria::SPLASH_FRONT
        );
        assert_eq!(
            game.gr.spawn_configs[usize::from(id1)].callback.0,
            super::super::corneria::SPLASH_BACK
        );
        // Running with a real JObj on the heapless second config (chance = 0.0) exercises its
        // line placement and crossing check, drawing RNG when a line crosses height, rather than
        // returning early because `addr == 0`.
        let mut jobj = crate::hsd::jobj::JObj::default();
        jobj.scale = crate::vec::Vec3::new(1.0, 1.0, 1.0);
        jobj.mtx = crate::mtx::Mtx34::srt(jobj.scale, Default::default(), Default::default(), None);
        let j = crate::hsd::jobj::JObjId::new(game.objs.jobjs.pool.alloc(jobj));
        let lines = super::super::corneria::lines(super::super::corneria::BACK_LINES);
        let height = (lines[0].y + lines[1].y) * 0.5;
        let seed_before = game.objs.rng.seed;
        let mut r = Running {
            game: &mut game,
            data: &data,
        };
        let spawned = run_config_id(&mut r, 0, Some(id1), Some(j), height);
        assert_eq!(spawned, 0);
        assert_eq!(
            r.game.gr.spawn_configs[usize::from(id1)].spawns[0],
            [lines[0], lines[1]],
            "heapless config must place its spawn lines instead of returning early on addr == 0"
        );
        assert_ne!(
            r.game.objs.rng.seed, seed_before,
            "heapless config must execute crossing RNG draws rather than skipping on addr == 0"
        );
    }
}
