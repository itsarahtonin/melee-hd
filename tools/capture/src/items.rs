//! The items in a captured game: each item GObj's `Item` through its generated mirror (its
//! variables typed for its kind), the items' joint tables, the item code's globals, and the
//! other games' state the items reach (mpcoll's statics, the effects' parameter table),
//! imported into a `Game` and compared with memory.

use melee_sim::game::handles::{BoneTableId, ItemId};
use melee_sim::game::it::kinds::linkhookshot::{
    KINDS as HOOKSHOT_KINDS, Lengths as HookshotLengths,
};
use melee_sim::game::it::kinds::samusgrapple::Lengths as GrappleLengths;
use melee_sim::game::it::spawn::{PickTable, Spawner, Tables};
use melee_sim::game::it::{BoneTable, CHAR_ARTICLES, ItemVars, Member, vars_kind};
use melee_sim::game::mirror::{Cx, Mem, Mirror};
use melee_sim::game::structs::{
    Item, Item_FtTrack, ItemCounts, PokemonSelectionState, db_ItemAndPokemonMenu_t,
};

use crate::MEM1;
use melee_sim::game::it::ItKind;

/// Samus's grapple beam's article's slot among the character items' (`It_Kind_Samus_GBeam`
/// less `It_Kind_Kuriboh`).
const GRAPPLE_ARTICLE: usize = (ItKind::SamusGrappleBeam.id() - ItKind::Goomba.id()) as usize;
use crate::compare::Comparer;
use crate::import::{Importer, sym};

/// Where an item's variables start (`Item::xDD4_itemVar`).
const VARS: u32 = 0xDD4;

fn mem(bytes: &[u8]) -> Mem<'_> {
    Mem { bytes, base: MEM1 }
}

/// How many joints a tree in memory has, in depth-first order (`Item_802682F0`'s walk).
fn count_joints(word: impl Fn(u32) -> u32, root: u32) -> usize {
    let mut n = 0;
    let mut j = root;
    while j != 0 {
        n += 1;
        let (child, next) = (word(j + 0x10), word(j + 8));
        j = if child != 0 {
            child
        } else if next != 0 {
            next
        } else {
            let mut up = j;
            loop {
                let p = word(up + 0xC);
                if p == 0 {
                    break 0;
                }
                if word(p + 8) != 0 {
                    break word(p + 8);
                }
                up = p;
            }
        };
    }
    n
}

impl Importer<'_> {
    /// An item's slot, without its contents yet (an item pointed to before its GObj is met).
    pub fn item_slot(&mut self, a: u32) -> ItemId {
        if let Some(&i) = self.maps.items.get(&a) {
            return i;
        }
        let id = ItemId(self.game.items.alloc(Item::default()));
        self.maps.items.insert(a, id);
        id
    }

    /// An item, through its generated mirror, its variables typed for its kind, and its joint
    /// table's entries for its model. Call once its GObj's joints are imported.
    pub fn item(&mut self, a: u32) -> ItemId {
        let id = self.item_slot(a);
        if !self.items_done.insert(a) {
            return id;
        }
        let cap = self.cap;
        let m = mem(&cap.call.mem1);
        self.stale = true;
        let mut item = Item::import(&m, a, self);
        item.vars = ItemVars::import_as(vars_kind(item.kind.id()), &m, a + VARS, self);
        if let Member::Pokemon(v) | Member::Zako(v) = &mut item.vars.member {
            v.import_handles(item.kind.id(), &m, a + VARS, self);
        }
        self.stale = false;
        let table = cap.u32(a + 0xBBC);
        // A dangling or unknown table (a word never set) has no entries to read.
        if let Some(t) = item.bone_table
            && !self.maps.dangling_bone_tables.contains_key(&t.0)
            && !self.maps.unknown.contains_key(&t.0)
        {
            let root = cap.u32(cap.u32(a + 4) + 0x28);
            let len = count_joints(|x| cap.u32(x), root);
            let mut bones = BoneTable {
                len: len as u8,
                ..Default::default()
            };
            for (i, b) in bones.bones.iter_mut().take(len).enumerate() {
                let j = cap.u32(table + 4 * i as u32);
                *b = (j != 0).then(|| self.jobj(j));
            }
            self.game.it.bone_tables[t.0] = bones;
        }
        self.game.items[id.0] = item;
        id
    }

    /// The freed items and joint tables (`item_alloc_data`'s and
    /// `item_dynamic_bones_alloc_data`'s free lists): slots on our pools' free lists in the same
    /// order, so new ones reuse them as the original reuses the blocks, the items with their
    /// stale bytes (a reused item keeps what creation doesn't write). Called from
    /// [`Importer::world`] once the GObjs have slots.
    pub fn item_free_lists(&mut self) {
        let cap = self.cap;
        let chain = |data: &str| {
            let mut out = Vec::new();
            let mut b = cap.u32(sym(data) + 4);
            while b != 0 {
                out.push(b);
                b = cap.u32(b);
            }
            out
        };
        let mut items = chain("item_alloc_data");
        let tables = chain("item_dynamic_bones_alloc_data");
        // Then the blocks the pool takes from the heap once its free list runs out, with
        // whatever the heap held there (zeros in a replay run's fresh heap, an earlier scene's
        // bytes after the menus or in a debug VS run): fresh slots, taken after the free list
        // as the original takes them, but not on it, so a freed item links to none of them.
        // Where a run of the original says which blocks it took (`with_fresh_items`), those;
        // else where the allocator model as memory holds it would put them.
        let fresh = match &self.fresh_given {
            Some(given) => given
                .iter()
                .copied()
                .filter(|b| !items.contains(b))
                .collect(),
            None => fresh_items(&cap.call.mem1, &items),
        };
        self.maps.fresh_items = fresh.clone();
        let fresh_from = items.len();
        items.extend(&fresh);
        for &b in &tables {
            let id = self.game.it.bone_tables.alloc(BoneTable::default());
            self.maps.bone_tables.insert(b, BoneTableId(id));
        }
        for &b in &items {
            self.item_slot(b);
        }
        let m = mem(&cap.call.mem1);
        self.stale = true;
        self.freed = true;
        for (i, &b) in items.iter().enumerate() {
            self.items_done.insert(b);
            let mut item = Item::import(&m, b, self);
            if i >= fresh_from {
                // `HSD_ObjAllocAddFree` links the new block to the empty free list's head.
                item.next_free = None;
            }
            let id = self.maps.items[&b];
            self.game.items[id.0] = item;
        }
        self.stale = false;
        self.freed = false;
        self.fresh_items = items.split_off(fresh_from);
        self.free_items = items;
        self.free_tables = tables;
    }

    /// Puts the freed items' and joint tables' slots on our pools' free lists, the original's
    /// next free block first, and the item pool's next blocks from the heap behind them as
    /// fresh slots (after the live ones have their slots).
    pub fn release_free_lists(&mut self) {
        for b in std::mem::take(&mut self.fresh_items).iter().rev() {
            let id = self.maps.items[b];
            self.game.items.free_fresh(id.0);
        }
        for b in std::mem::take(&mut self.free_items).iter().rev() {
            let id = self.maps.items[b];
            self.game.items.free(id.0);
        }
        for b in std::mem::take(&mut self.free_tables).iter().rev() {
            let id = self.maps.bone_tables[b];
            self.game.it.bone_tables.free(id.0);
        }
    }

    /// An item's joint table (`DynamicBoneTable`), filled in by [`Importer::item`].
    pub fn bone_table(&mut self, a: u32) -> BoneTableId {
        if let Some(&t) = self.maps.bone_tables.get(&a) {
            return t;
        }
        let id = BoneTableId(self.game.it.bone_tables.alloc(BoneTable::default()));
        self.maps.bone_tables.insert(a, id);
        id
    }

    /// The damage log's entries (`it_804A0E70`, up to `it_804D6D18`): each attacker's fighter
    /// or item, and which of its hitboxes its hit pointer names.
    fn damage_log(&self) -> Vec<melee_sim::game::it::coll::DamageLogEntry> {
        let cap = self.cap;
        let log = sym("it_804A0E70");
        let n = cap.u32(sym("it_804D6D18")).min(15);
        (0..n)
            .map(|i| {
                let e = log + 0x10 * i;
                let (kind, src, hit) = (cap.u32(e) as i32, cap.u32(e + 4), cap.u32(e + 8));
                let (source, base, size) = match kind {
                    1 => {
                        let f = self.maps.fighters[&src];
                        (self.game.fighters[f.0].gobj, 0x914, 0x138)
                    }
                    2 => {
                        let it = self.maps.items[&src];
                        (self.game.items[it.0].entity, 0x5D4, 0x13C)
                    }
                    _ => panic!("a damage log entry of kind {kind}"),
                };
                melee_sim::game::it::coll::DamageLogEntry {
                    kind,
                    source: source.expect("a damage log attacker without its GObj"),
                    hit: ((hit - src - base) / size) as usize,
                }
            })
            .collect()
    }

    /// The item code's globals, and the effects' parameters and mpcoll's statics the items
    /// reach. Call after [`Importer::world`].
    pub fn items(&mut self) {
        let cap = self.cap;
        let m = mem(&cap.call.mem1);
        self.game.it.counts = ItemCounts::import(&m, sym("Item_804A0C64"), self);
        self.game.it.ft_track = Item_FtTrack::import(&m, sym("Item_804A0CCC"), self);
        self.game.it.made = cap.u32(sym("it_804D6D10")) as i32;
        self.game.it.next_attack_id = cap.u32(sym("it_804D6D14"));
        self.game.it.damage_log_len = cap.u32(sym("it_804D6D18"));
        self.game.it.damage_log = self.damage_log();
        self.game.it.clank_boxes = cap.u32(sym("it_804D6D1C")).to_be_bytes();
        let data = |s: &mut Self, name: &str| {
            let a = s.cap.u32(sym(name));
            s.import_data(a)
        };
        self.game.it.common = data(self, "it_804D6D28");
        self.game.it.common_articles = data(self, "it_804D6D24");
        self.game.it.pokemon_articles = data(self, "it_804D6D30");
        self.game.it.colanims = data(self, "it_804D6D04");
        self.game.it.zako = data(self, "it_804D6D40");
        let table = cap.u32(sym("it_804D6D38"));
        self.game.it.char_articles = if table == 0 {
            Vec::new()
        } else {
            (0..CHAR_ARTICLES as u32)
                .map(|k| {
                    let a = cap.u32(table + 4 * k);
                    self.import_data(a)
                })
                .collect()
        };
        // The stage items' kind's attributes, which their spawn points at the executable's.
        let random = self
            .game
            .it
            .char_articles
            .get((ItKind::StageHurtbox.id() - ItKind::Goomba.id()) as usize)
            .copied()
            .flatten();
        self.game.it.yaku_attr =
            random.is_some_and(|a| cap.u32(self.data.addr(a)) == crate::import::YAKU_ATTR);
        // Samus's grapple beam's lengths, which its spawn writes over its attributes.
        self.game.it.grapple_lengths = Default::default();
        let grapple = self
            .game
            .it
            .char_articles
            .get(GRAPPLE_ARTICLE)
            .copied()
            .flatten();
        if let Some(article) = grapple {
            let special = cap.u32(self.data.addr(article) + 4);
            if let Some(attrs) = self.import_data(special) {
                self.game.it.grapple_lengths = GrappleLengths {
                    attrs: Some(attrs),
                    n: cap.u32(special + 0x34) as i32,
                    words: core::array::from_fn(|i| {
                        f32::from_bits(cap.u32(special + 0x38 + 4 * i as u32))
                    }),
                };
            }
        }
        // Link's and Young Link's hookshots' lengths, which each one's spawn writes over its
        // attributes in its character's archive.
        self.game.it.hookshot_lengths = Default::default();
        for (slot, kind) in HOOKSHOT_KINDS.into_iter().enumerate() {
            let article = self
                .game
                .it
                .char_articles
                .get((kind - ItKind::Goomba.id()) as usize)
                .copied()
                .flatten();
            let Some(article) = article else { continue };
            let special = cap.u32(self.data.addr(article) + 4);
            if let Some(attrs) = self.import_data(special) {
                self.game.it.hookshot_lengths[slot] = HookshotLengths {
                    attrs: Some(attrs),
                    n: cap.u32(special + 0x2C) as i32,
                    words: core::array::from_fn(|i| {
                        f32::from_bits(cap.u32(special + 0x30 + 4 * i as u32))
                    }),
                };
            }
        }
        self.game.it.db_bubbles = cap.u32(sym("db_ShowItemCollisionBubbles")) as i32;
        self.game.it.db_menu =
            db_ItemAndPokemonMenu_t::import(&m, sym("db_ItemAndPokemonMenu"), self);
        self.game.it.pokemon = PokemonSelectionState::import(&m, sym("Item_804A0E24"), self);
        self.game.it.warp_star_last_anim =
            cap.call.mem1[(sym("it_804D6D00") - MEM1) as usize] as i8;
        self.game.it.spawned = cap.u32(sym("it_804D6D0C")) as i32;
        self.game.it.foods_spawned = cap.u32(sym("it_804D6D08")) as i32;
        let sp = sym("it_804A0E30");
        self.game.it.spawn = Tables {
            spawner: Spawner {
                timer: cap.u32(sp) as i32,
                table: pick_table(|a| cap.u32(a), sp + 4),
                unused: cap.u32(sp + 0x14) as i32,
                mask: u64::from(cap.u32(sp + 0x18)) << 32 | u64::from(cap.u32(sp + 0x1C)),
            },
            no_containers: pick_table(|a| cap.u32(a), sym("it_804A0E50")),
            monsters: pick_table(|a| cap.u32(a), sym("it_804A0E60")),
        };
    }
}

/// How many blocks past the item pool's free list [`Importer::item_free_lists`] brings in: as
/// many new items as one call makes.
const FRESH_ITEMS: usize = 4;

/// The item pool's blocks a run took from the heap, from main memory before it (`before`) and
/// after (`after`): the items live or freed after it that were neither before, the live ones
/// in their process link's order (the order they were made), then the freed ones, the first
/// freed first. What a check that runs the original first gives the import as the fresh slots
/// (`Importer::with_fresh_items`), where `fresh_items`' model of the heap misses what else the
/// run took from it first (a car's joints before the next car's item, `mutecity_cars`).
pub fn items_from_heap(before: &[u8], after: &[u8]) -> Vec<u32> {
    let word = |m: &[u8], a: u32| {
        let i = a.wrapping_sub(MEM1) as usize;
        m.get(i..i + 4)
            .map_or(0, |b| u32::from_be_bytes(b.try_into().unwrap()))
    };
    let free = |m: &[u8]| {
        let mut out = Vec::new();
        let mut b = word(m, sym("item_alloc_data") + 4);
        while b != 0 && !out.contains(&b) {
            out.push(b);
            b = word(m, b);
        }
        out
    };
    let live = |m: &[u8]| {
        let mut out = Vec::new();
        let heads = word(m, sym("HSD_GObjPLinkHead"));
        let mut g = if heads == 0 {
            0
        } else {
            word(m, heads + 4 * u32::from(ITEM_P_LINK))
        };
        while g != 0 && out.len() < 0x1000 {
            if word(m, g) >> 16 == u32::from(ITEM_CLASS) {
                out.push(word(m, g + 0x2C));
            }
            g = word(m, g + 8);
        }
        out
    };
    let mut was = free(before);
    was.extend(live(before));
    let mut freed = free(after);
    freed.reverse();
    // A block lies in main memory past the executable, whole: a call a check prepared can
    // leave the item list's words anything.
    let size = <Item as Mirror>::SIZE;
    let block = |b: u32| {
        b.is_multiple_of(4) && b >= HEAP_START && (b - MEM1) as usize + size as usize <= after.len()
    };
    let mut out: Vec<u32> = Vec::new();
    for b in live(after).into_iter().chain(freed) {
        if block(b) && !was.contains(&b) && !out.contains(&b) {
            out.push(b);
        }
    }
    out
}

/// Where the heap starts (`OSGetArenaLo` at boot): the executable lies below.
const HEAP_START: u32 = 0x804E_EC00;

/// Items' process link and GObj class (`HSD_GOBJ_CLASS_ITEM`).
const ITEM_P_LINK: u8 = 9;
const ITEM_CLASS: u16 = 6;

/// Where the item pool's next blocks come from once its free list (`free`, as memory holds it)
/// runs out: `HSD_ObjAllocAddFree`'s, one at a time, from the allocator model as memory holds
/// it. None before the pool is set up, or when the model's free list isn't memory's (a state
/// outside a scene's heap).
fn fresh_items(m: &[u8], free: &[u32]) -> Vec<u32> {
    use melee_sim::hsd::heap::Kind;
    let word = |a: u32| {
        let i = (a - MEM1) as usize;
        u32::from_be_bytes(m[i..i + 4].try_into().unwrap())
    };
    let index = word(sym("current_heap")) as i32;
    if !(0..4).contains(&index) || word(sym("HeapArray")) == 0 || word(sym("memory_list")) == 0 {
        return Vec::new();
    }
    let mut heap = crate::heap::read(m);
    let pool = &heap.allocs[Kind::Item as usize];
    if pool.size == 0
        || pool.num_limit_flag
        || pool.heap_limit_flag
        || pool.free.iter().rev().ne(free.iter())
    {
        return Vec::new();
    }
    heap.allocs[Kind::Item as usize].free.clear();
    let mut out = Vec::new();
    for _ in 0..FRESH_ITEMS {
        let room = heap.os.free.iter().any(|&(_, size)| size >= 0x1000);
        if !room && heap.obj_heap.top == 0 || heap.obj_add_free(Kind::Item, 1) == 0 {
            break;
        }
        out.extend(heap.allocs[Kind::Item as usize].free.pop());
    }
    out
}

/// An `ItemPickTable` in memory: its arrays read as far as its size says.
fn pick_table(word: impl Fn(u32) -> u32, a: u32) -> PickTable {
    let byte = |x: u32| (word(x & !3) >> (8 * (3 - (x & 3)))) as u8;
    let half = |x: u32| (word(x & !3) >> (16 * (1 - ((x & 2) >> 1)))) as u16;
    let size = byte(a);
    let total = half(a + 8);
    let (kinds, weights) = (word(a + 4), word(a + 0xC));
    // Inside `it_8026C75C`, a table drawn from without its last kind, the Poké Ball, is one
    // shorter, with that kind's weight's start as its total: its arrays keep the entry.
    let mut len = u32::from(size);
    if kinds != 0 && weights != 0 && byte(kinds + len) == 34 && half(weights + 2 * len) == total {
        len += 1;
    }
    PickTable {
        size,
        kinds: (kinds != 0).then(|| (0..len).map(|i| byte(kinds + i)).collect()),
        total,
        weights: (weights != 0).then(|| (0..len).map(|i| half(weights + 2 * i)).collect()),
    }
}

impl Comparer<'_> {
    /// An item GObj's `Item`, the first time it is met.
    pub(crate) fn item(&mut self, path: &str, o: ItemId, t: u32) {
        if !Self::pair(
            &mut self.maps.items,
            &mut self.seen,
            &self.stale,
            &mut self.diffs,
            "item",
            path,
            Some(o),
            t,
        ) {
            return;
        }
        let game = self.game;
        let ipath = format!("{path} item");
        self.begin_block("item", t, &ipath);
        let item = &game.items[o.0];
        let rt = crate::compare::item_render_target_view(game, o, t, self.mem);
        let view = self.unlaid_view(
            t,
            <melee_sim::game::structs::Item as Mirror>::SIZE,
            rt,
            |l, cx| {
                use melee_sim::game::mirror::LayOut;
                item.lay(l, t, cx);
                let n = item.dynamic_bone_count.max(0) as usize;
                item.dynamic_bones.lay_counted(l, t + 0xD4, cx, n);
                let n = usize::from(item.hurtbox_count);
                item.hurtboxes.lay_counted(l, t + 0xACC, cx, n);
            },
        );
        // A collision's last position its spawn's stack words gave is left out
        // (`it::Globals::stale_last_pos`, docs/engine.md): ours stands in for theirs, and for
        // the ECB's motion its first tick takes from it (`xB54`'s first two words,
        // `it_80274D04`), which only a stomp on a stompable item reads.
        let view = if game.it.stale_last_pos.contains(&o.0) {
            let mut block = view.unwrap_or_else(|| {
                let lo = (t - MEM1) as usize;
                self.mem[lo..lo + <melee_sim::game::structs::Item as Mirror>::SIZE as usize]
                    .to_vec()
            });
            let p = &item.coll.last_pos;
            for (k, v) in [p.x, p.y, p.z].into_iter().enumerate() {
                let off = 0x378 + 0x1C + 4 * k;
                block[off..off + 4].copy_from_slice(&v.to_bits().to_be_bytes());
            }
            for (k, v) in [item.stomp_box.motion_x, item.stomp_box.motion_y]
                .into_iter()
                .enumerate()
            {
                let off = 0xB54 + 4 * k;
                block[off..off + 4].copy_from_slice(&v.to_bits().to_be_bytes());
            }
            Some(block)
        } else {
            view
        };
        match view {
            Some(block) => {
                let m = Mem {
                    bytes: &block,
                    base: t,
                };
                item.compare(&m, t, &ipath, self);
            }
            None => item.compare(&mem(self.mem), t, &ipath, self),
        }
        self.block = None;
    }

    /// An item's joint table's entries for its model, the first time it is met.
    pub(crate) fn bone_table(&mut self, path: &str, o: BoneTableId, t: u32) {
        if !self.seen.insert(("bone table", t)) {
            return;
        }
        let game = self.game;
        let table = &game.it.bone_tables[o.0];
        for (i, j) in table.bones.iter().take(table.len as usize).enumerate() {
            let theirs = self.u32(t + 4 * i as u32);
            self.compare_handle(
                &format!("{path}[{i}]"),
                "JObjId",
                j.map(|j| j.raw()),
                theirs,
            );
        }
    }

    /// The item code's globals, the effects' parameters and mpcoll's statics.
    pub fn items(&mut self) {
        // As the stage's (`Comparer::stage`): the items' statics in the scenes that set them up.
        if !self.match_statics_live() {
            return;
        }
        let m = mem(self.mem);
        let game = self.game;
        let g = &game.it;
        g.counts
            .compare(&m, sym("Item_804A0C64"), "Item_804A0C64", self);
        g.ft_track
            .compare(&m, sym("Item_804A0CCC"), "Item_804A0CCC", self);
        for (name, ours) in [
            ("it_804D6D10", g.made as u32),
            ("it_804D6D14", g.next_attack_id),
            ("it_804D6D18", g.damage_log_len),
            ("it_804D6D1C", u32::from_be_bytes(g.clank_boxes)),
        ] {
            let theirs = self.u32(sym(name));
            self.check("items", name, ours, theirs);
        }
        for (name, ours) in [
            ("it_804D6D28", g.common),
            ("it_804D6D24", g.common_articles),
            ("it_804D6D30", g.pokemon_articles),
            ("it_804D6D04", g.colanims),
            ("it_804D6D40", g.zako),
        ] {
            let theirs = self.u32(sym(name));
            self.compare_data(name, ours, theirs);
        }
        let table = self.u32(sym("it_804D6D38"));
        if table != 0 {
            for (k, ours) in g.char_articles.iter().enumerate() {
                let theirs = self.u32(table + 4 * k as u32);
                self.compare_data(&format!("it_804D6D38[{k}]"), *ours, theirs);
            }
        }
        let random = g
            .char_articles
            .get((ItKind::StageHurtbox.id() - ItKind::Goomba.id()) as usize)
            .copied()
            .flatten();
        // A file its scene let go of (a match's, until the next one's items load again): what
        // its words were isn't in memory any more, and nothing reads them.
        if let Some(at) = random.and_then(|a| self.data.try_addr(a)) {
            let theirs = self.u32(at) == crate::import::YAKU_ATTR;
            self.check("items", "stage items' attributes", g.yaku_attr, theirs);
        }
        if let Some(at) = g.grapple_lengths.attrs.and_then(|a| self.data.try_addr(a)) {
            let l = &g.grapple_lengths;
            let ours: Vec<u32> = core::iter::once(l.n as u32)
                .chain(l.words.iter().map(|w| w.to_bits()))
                .collect();
            let theirs: Vec<u32> = (0..10).map(|i| self.u32(at + 0x34 + 4 * i)).collect();
            self.check("items", "grapple beam lengths", ours, theirs);
        }
        // Link's and Young Link's hookshots' lengths, each where its spawn wrote them.
        for (l, kind) in g.hookshot_lengths.iter().zip(HOOKSHOT_KINDS) {
            let Some(at) = l.attrs.and_then(|a| self.data.try_addr(a)) else {
                continue;
            };
            let ours: Vec<u32> = core::iter::once(l.n as u32)
                .chain(l.words.iter().map(|w| w.to_bits()))
                .collect();
            let theirs: Vec<u32> = (0..8).map(|i| self.u32(at + 0x2C + 4 * i)).collect();
            self.check(
                "items",
                &format!("hookshot lengths (kind {kind})"),
                ours,
                theirs,
            );
        }
        g.db_menu.compare(
            &m,
            sym("db_ItemAndPokemonMenu"),
            "db_ItemAndPokemonMenu",
            self,
        );
        g.pokemon
            .compare(&m, sym("Item_804A0E24"), "Item_804A0E24", self);
        let x6d00 = self.mem[(sym("it_804D6D00") - MEM1) as usize] as i8;
        self.check("it_804D6D00", "value", g.warp_star_last_anim, x6d00);
        // The last Ditto, which nothing reads: compared while it's out (past its end both
        // name its freed GObj, whose slot the next object can take).
        let slots = self.game.world.gobjs.slots();
        if let Some(d) = g.last_metamon
            && (d.0 as usize) < slots.len()
            && !self.game.world.gobjs.is_free(d.0)
            && matches!(
                slots[d.0 as usize].user_data,
                Some(melee_sim::game::state::UserData::Item(_))
            )
        {
            let theirs = self.u32(sym("it_804D6D50"));
            self.compare_handle("it_804D6D50", "GObjId", Some(d.0), theirs);
        }
        let spawned = self.u32(sym("it_804D6D0C")) as i32;
        self.check("it_804D6D0C", "value", g.spawned, spawned);
        let x6d08 = self.u32(sym("it_804D6D08")) as i32;
        self.check("it_804D6D08", "value", g.foods_spawned, x6d08);
        let sp = sym("it_804A0E30");
        let word = |a: u32| {
            let i = (a - MEM1) as usize;
            u32::from_be_bytes(self.mem[i..i + 4].try_into().unwrap())
        };
        let theirs = Tables {
            spawner: Spawner {
                timer: word(sp) as i32,
                table: pick_table(word, sp + 4),
                unused: word(sp + 0x14) as i32,
                mask: u64::from(word(sp + 0x18)) << 32 | u64::from(word(sp + 0x1C)),
            },
            no_containers: pick_table(word, sym("it_804A0E50")),
            monsters: pick_table(word, sym("it_804A0E60")),
        };
        // Each table's arrays as far as its size reaches (as `pick_table` reads theirs): past a
        // scene's end they point into its freed heap, ours keeping the last ones, until the next
        // match's tables replace them, and nothing reads past the size. The Poké Ball's entry
        // past the size is taken where `pick_table` found it on theirs: a table of the ball
        // alone, reset by the results screen's entry (`Item_80266FCC`: size and total 0), looks
        // like one drawn from without it, and theirs no longer holds it there.
        let mut ours = g.spawn.clone();
        let theirs_len = |t: &PickTable| t.kinds.as_ref().map_or(0, Vec::len);
        for (t, th) in [
            (&mut ours.spawner.table, &theirs.spawner.table),
            (&mut ours.no_containers, &theirs.no_containers),
            (&mut ours.monsters, &theirs.monsters),
        ] {
            let size = usize::from(t.size);
            let extra = theirs_len(th) > size
                && matches!((&t.kinds, &t.weights), (Some(k), Some(w))
                    if k.get(size) == Some(&34) && w.get(size) == Some(&t.total));
            let len = size + usize::from(extra);
            for v in t.kinds.iter_mut() {
                v.truncate(len);
            }
            for v in t.weights.iter_mut() {
                v.truncate(len);
            }
        }
        self.check("it_804A0E30", "spawn tables", &ours, &theirs);
    }
}
