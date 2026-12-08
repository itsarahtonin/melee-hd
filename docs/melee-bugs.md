# Melee's own bugs

melee-hd reproduces the original game's bugs exactly: gameplay and presentation must stay identical with ssbm-rs and with Slippi replays, so a defect in Melee's code is ported as the original runs it, never fixed in passing. Where a defect's only effect is a value that provably reaches neither (an address left in a word nothing plays from), the port may use a simpler stand-in, recorded in the entry. This catalog records those defects as porting finds them, so each one is written down once with what it does and what fixing it would take.

It lists only defects in Melee's own code (NTSC 1.02): reads of registers, stack slots or memory the code never set, wrong operands or fields, copy-paste slips, loops that can't end, reads and writes out of bounds or into freed objects, values computed and dropped. Intended mechanics, however surprising, are not here, nor are bugs in ssbm-rs or in melee-hd's own ports, Dolphin's behavior, or what Slippi's and Gecko codes do (except where a Slippi code exists to patch one of these bugs, which the entry notes). Defects in Slippi's own codes, Slippi Dolphin, its recorder and its playback, which melee-hd reproduces for exact `.slp` recordings, are in [Slippi's own defects](slippi-bugs.md).

## How to read an entry

Each entry gives:

- **Where:** the original function (the decompilation's names) and the melee-hd port that reproduces it.
- **Defect:** what the code does wrong.
- **Effect:** what it changes in play, or "none observable" when nothing the game reads depends on it.
- **melee-hd:** how the port reproduces it. "Modeled" means the port computes what the original does; "stale" and "unknown until written" are the rules in [the engine notes](engine.md#uninitialized-values), under which a value the game provably never reads is left out of the comparison and a read of it is reported ([the oracle](oracle.md)); "stops" means the port panics or reports an unported case rather than guess.
- **Fix:** what a corrected version would do.
- **Fix impact:** whether a fix changes gameplay, breaks replay and Slippi compatibility (any change to a value the game reads makes old replays and Slippi peers desync), or changes something players rely on.
- **Source:** where the defect is written down, so it can be traced.

A field no source covers says "not recorded". Line numbers are those at the time of writing.

## Adding an entry

When porting shows that the original game does something wrong, keep the behavior, then add an entry here under its area, with every field above and its source (the doc section, or the port's file and line where a comment explains it). A defect no data or code can reach goes in [Latent defects](#latent-defects) instead; one that may be intended, or may be the decompilation's naming rather than the game's code, goes under [Unsure](#unsure) with the reason. Don't fill a field the sources don't support: write "not recorded".

## Fighters

### The invisible ceiling glitch

- **Where:** `Fighter_procUpdate`, `crates/melee-sim/src/game/ft/fighter.rs` (`proc_update`).
- **Defect:** when an airborne fighter's attack and shield pushback (`x98_atk_shield_kb`) decays below the decay step, the code clears the knockback's y (`x8c_kb_vel.y`) instead of the pushback's.
- **Effect:** the fighter's vertical knockback drops to zero the frame its pushback runs out; the port's comment names this the invisible ceiling glitch.
- **melee-hd:** modeled.
- **Fix:** clear `x98_atk_shield_kb.y`.
- **Fix impact:** changes gameplay and breaks replay and Slippi compatibility; players know the glitch.
- **Source:** `crates/melee-sim/src/game/ft/fighter.rs:404`.

### Knocked-down wall bounce off a right wall

- **Where:** `fn_800C7DC4` (the knocked-down fighter's bounce into `ftCo_DownReflect`), `crates/melee-sim/src/game/ft/co/down.rs` (`down_reflect`).
- **Defect:** the fighter is set against the wall (in x, by its TransN) only off a wall to its left (`RIGHT_WALL_HUG`); off a wall to its right the code instead moves it up by its TransN's y.
- **Effect:** a fighter sliding into a wall on its right is placed differently from one sliding into a wall on its left; seen in play on `Game_20260605T220809` (tick 4630).
- **melee-hd:** modeled.
- **Fix:** set the fighter against a left wall in x as for a right one.
- **Fix impact:** changes gameplay (positions after a wall bounce) and breaks replay and Slippi compatibility.
- **Source:** [the oracle](oracle.md) (line 204); `crates/melee-sim/src/game/ft/co/down.rs:272`.

### Ice block tests the right wall twice

- **Where:** `ftCo_DamageIce_Collide` (a frozen fighter's block hitting a surface), `crates/melee-sim/src/game/ft/co/ice.rs`.
- **Defect:** after a bounce the block is set against the surface by its TransN, and the code tests the right wall twice, so a left wall takes the ceiling's branch and moves the block in y.
- **Effect:** not recorded.
- **melee-hd:** modeled.
- **Fix:** test the left wall in the second test.
- **Fix impact:** changes where a frozen fighter's block ends up after hitting a left wall; breaks replay and Slippi compatibility where that happens.
- **Source:** `crates/melee-sim/src/game/ft/co/ice.rs:414`.

### Wall stop takes its side from a caller's register

- **Where:** `ftCo_8009EE30`, from `ftCo_8009EDA4` (stopping against a wall), `crates/melee-sim/src/game/ft/co/ledge.rs` (`enter_stop_wall`).
- **Defect:** it tests whether it hit a right wall on a register its caller left: the right wall hug bit the caller found facing left, or the left one it found facing right.
- **Effect:** the side follows the facing the caller took, not the collision's flags; what that changes in play is not recorded.
- **melee-hd:** modeled (the caller's value passed as `right_wall`).
- **Fix:** read the wall from the collision flags.
- **Fix impact:** not recorded.
- **Source:** `crates/melee-sim/src/game/ft/co/ledge.rs:162`.

### Knockdown impact sound's third tier is unreachable

- **Where:** `ftCo_80097630` (the knockdown's impact sound by speed), `crates/melee-sim/src/game/ft/co/down.rs` (`impact_sfx`).
- **Defect:** the code compares against the second threshold twice, so of the four sound ids it picks from, the third is never chosen.
- **Effect:** audio only: a knockdown never plays that tier's sound.
- **melee-hd:** modeled.
- **Fix:** compare against the third threshold.
- **Fix impact:** the sound plays differently; it also changes which sounds take voices, and sound handles are game state, so replays could differ in audio state.
- **Source:** `crates/melee-sim/src/game/ft/co/down.rs:93`.

### Hit color animation returns the link register

- **Where:** `ftCo_8008DA4C` (the color animation a damaging hit starts), `crates/melee-sim/src/game/ft/co/hit.rs` (`damage_color_anim`).
- **Defect:** when the hit dealt no damage the C leaves the result unset; the machine code returns the link register it saved (its caller's return address), which is never zero.
- **Effect:** the caller always takes a damageless hit's result as true; what follows from that is not recorded.
- **melee-hd:** modeled (returns true).
- **Fix:** return a defined value.
- **Fix impact:** not recorded.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values) (line 77); `crates/melee-sim/src/game/ft/co/hit.rs:245`.

### Animation frame from an unset float register

- **Where:** `ftAnim_8006E9B4` storing what `ftAnim_8006F3DC` returns, `crates/melee-sim/src/game/ft/anim.rs`.
- **Defect:** `ftAnim_8006F3DC` returns the float register `f1` unchanged when no part of the model animates, which happens when a state names an animation the character's file lacks (Yoshi's shield stun, `ftYs_MS_GuardDamage`, names animation 40, which `PlYsAJ.dat` doesn't have). `f1` then holds what the step's walk over the model's joints left there.
- **Effect:** in play the last animation the walk interprets is the egg shield's texture animation, so Yoshi's shield stun stores that animation's length (100) as its current frame; the step's frame check also compares with that register.
- **melee-hd:** modeled (`Objects::aobj_f1`; an unknown register counts a stale read).
- **Fix:** return the frame explicitly when nothing animates (and give the state an animation the file has).
- **Fix impact:** changes Yoshi's shield stun frame; breaks replay and Slippi compatibility where it matters.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values) (line 86); [the oracle](oracle.md) (line 73); `crates/melee-sim/src/game/ft/anim.rs:139`.

### Animation binds walk past a figatree's node list

- **Where:** `ftAnim_8006F7C8`, `ftAnim_8006F628` and `ftAnim_80070A10`, `crates/melee-sim/src/game/ft/bind.rs` and `crates/melee-sim/src/game/ft/second.rs`.
- **Defect:** they skip one node of the figatree per part before the part they bind from, without stopping at the node list's end (0xFF), so a part past the figatree's skeleton walks on past its data block. When Marth's throw launches Peach while she holds an item, her hand's part animation ends and the thrown animation (made for another skeleton) is put back on part 100, and the skip reads into the archive's relocation table.
- **Effect:** none observable in the replays checked: the bytes read decide only how long the walk runs, and it binds nothing.
- **melee-hd:** modeled (the skips read through the animation buffer, `ft::anim_buf`).
- **Fix:** stop at the node list's end.
- **Fix impact:** none on gameplay where the walk binds nothing.
- **Source:** [engine notes, loaded data the game writes into](engine.md#loaded-data-the-game-writes-into) (line 291).

### Nana's second animation lands in her main buffer

- **Where:** `ftData_80085E50`, `crates/melee-sim/src/game/ft/second.rs`.
- **Defect:** when Nana's second animation is in Popo's main buffer, it copies it into her main buffer, not her second, and points `x598` there; her next action's animation overwrites it, and `x598`, unchanged, then points at the same offset into that archive, or past its data.
- **Effect:** none observed: nothing has read such a figatree yet.
- **melee-hd:** modeled (`ft::second::SecondTree`, `Running::overwrite_main_buffer`).
- **Fix:** copy into her second buffer.
- **Fix impact:** not recorded.
- **Source:** [engine notes, loaded data the game writes into](engine.md#loaded-data-the-game-writes-into) (line 289).

### Cargo countdowns land on the next state's variables

- **Where:** `ftCo_CargoKneebend_Anim` and `ftCo_CargoLanding_Anim`, `crates/melee-sim/src/game/ft/co/cargo.rs`.
- **Defect:** the knee bend counts its lag down in `mv` x8 after the check that starts the cargo jump, so on the jump's first frame the step lands on the jump's own `mv` x8, the multiplier `ftCo_800CB110` just set (1.0 becomes 0.0); the cargo landing does the same to the cargo wait's `mv` x4.
- **Effect:** none observable: nothing reads either word afterwards.
- **melee-hd:** modeled (the ports keep the order).
- **Fix:** count down before the state change.
- **Fix impact:** none on gameplay.
- **Source:** [engine notes, fighters' variables](engine.md#fighters-variables) (line 113).

### Ganondorf's taunt falls through

- **Where:** `ftCo_800DEA28` (a taunt), `crates/melee-sim/src/game/ft/co/checks.rs` (`enter_appeal`).
- **Defect:** Ganondorf's case blows a wind from his top joint and then falls through to the default case, so the side taunt is entered twice.
- **Effect:** not recorded beyond the state being entered twice (seen in tick 5743 of the Ganondorf vs Captain Falcon benchmark).
- **melee-hd:** modeled.
- **Fix:** end Ganondorf's case after entering the taunt once.
- **Fix impact:** not recorded.
- **Source:** [the oracle](oracle.md) (line 46); `crates/melee-sim/src/game/ft/co/checks.rs:258`.

### A freed source's tip damage records no statistics

- **Where:** `ftColl_8007BE3C` (damage held back through hitlag landing), `crates/melee-sim/src/game/ft/attack.rs`.
- **Defect:** a tip's damage can land after its source item is freed (a pill, in tick 669 of `hf-doc-marth-bf-d1bc4efe`); the source GObj's first word is then the free list's link, so its classifier reads as neither a fighter's nor an item's.
- **Effect:** no statistics are recorded for that hit.
- **melee-hd:** modeled.
- **Fix:** keep the source's identity, or drop the hit, when the source is freed.
- **Fix impact:** changes the match's statistics (end-of-match records); not recorded whether anything in play reads them.
- **Source:** [the oracle](oracle.md) (line 208).

### A stage device's hit keeps an earlier hit's damage word

- **Where:** `ftColl_80076764` (a stage device's entry in the hit log, Brinstar's lava) with `ftColl_8007A06C` (the strongest logged hit), `crates/melee-sim/src/game/ft/attack.rs` (`HitLogs::stale_damage`).
- **Defect:** the device's entry writes no damage word (`x20`), so it keeps what the log's slot last held, and `ftColl_8007A06C` copies that word into the fighter's damage result (`dmg.x186c`) when the device's hit is the strongest.
- **Effect:** none observable: nothing reads the word there.
- **melee-hd:** modeled: each slot of the log (a static array) keeps its last damage word.
- **Fix:** write the device's damage into its entry.
- **Fix impact:** none in play.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values) (the stage device's paragraph).

## Match setup

### Facing players toward opponents uses a caller's register

- **Where:** `fn_8016DEEC`, `crates/melee-sim/src/game/gm/vs.rs` (`place_players`).
- **Defect:** it takes a player's first opponent without measuring its distance, keeping the last distance it measured, or before any, what its caller left in `f26`.
- **Effect:** with three or more players that decides which way the first player faces. The VS scene's entry leaves 0 there in every capture.
- **melee-hd:** modeled (0 passed).
- **Fix:** measure the first opponent's distance.
- **Fix impact:** can change the first player's starting facing in matches of three or more; breaks replay compatibility there.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values) (line 68); `crates/melee-sim/src/game/gm/vs.rs:1329`.

### Character kinds past the fighter-kind table

- **Where:** `ftMapping_list`, indexed by the player blocks, `crates/melee-sim/src/game/pl/player.rs` (`FT_MAPPING`).
- **Defect:** the table has 33 entries, and an empty slot's character kind (33 and up) indexes past it into the executable's following bytes: a padding byte and `player.c`'s message strings.
- **Effect:** none observable: the bytes are constant data.
- **melee-hd:** modeled (the port carries those bytes; a kind past them stops).
- **Fix:** bound the index.
- **Fix impact:** none.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values) (line 65).

### Kirby's copies' deal runs past its pool, whose last entry is never set

- **Where:** `fn_80169A84` (`gm_16A2.c`, mode 1 of the joining opponents' Kirby copies, from `gm_8016A22C`), `crates/melee-sim/src/game/gm/opponents.rs` (`Opponents::draw_copies`, `pool_at`).
- **Defect:** the pool (`lbl_8046B488.x1C0`) has 27 entries; the first loop sets only 26 (the playable characters but Kirby, -1 for the locked ones), the shuffle swaps each of those with any of the 27 (`HSD_Randi(0x1B)`), and the cap of 16 counts only the first 26, so the 27th entry keeps what the last deal left (0, Captain Falcon, at power-on) and can be shuffled into the pool past the cap. The deal then steps its index by one after each joiner without wrapping (it wraps only while skipping -1s), so a deal of more joiners than the pool's characters ahead of the index reads the struct's padding (`x1DB` to `x1DF`, zeros: Captain Falcon again) and then past `lbl_8046B488`.
- **Effect:** a Kirby horde with copies can give a joiner Captain Falcon's copy, or a copy from memory past the setup, and the cap of 16 characters isn't kept. No session reaches a Kirby horde yet (Adventure's Kirby team and the events with Kirbys, tasks 21 and 24).
- **melee-hd:** modeled: the pool keeps its 27th entry and the struct's padding, which the deal reads as the original does; past the padding it stops by name.
- **Fix:** set and cap all 27 entries, and wrap the index after each joiner.
- **Fix impact:** changes which copies a Kirby horde's joiners get; gameplay.
- **Source:** `gm_16A2.c:282-341` (`fn_80169A84`); ssbm-rs's port (`melee__gm__gm_16A2.rs`).

### A setup with no joiners walks its costumes' list from past its end

- **Where:** `fn_801695BC` (`gm_16A2.c`, the joining opponents' costumes shuffled per character, from `gm_8016A22C`), `crates/melee-sim/src/game/gm/opponents.rs` (`Opponents::shuffle_costumes`).
- **Defect:** the neighbours' swap loop starts at entry 1 and runs to the list's end marker (-2). With no joiners the marker is entry 0, so the loop starts past it and walks on through the setup's other lists and fields and the statics after `lbl_8046B488`, to the first byte of -2 in memory, drawing `HSD_Randi(2)` (and maybe swapping the two bytes) wherever two neighbouring bytes 0x82 further on equal the setup's character. Adventure's Mushroom Kingdom (state 1, the Yoshis' horde, `gm_803DE650`'s `x4` count of 0) sets up the horde this way, three times (Yoshi, Yoshi, Yoshi).
- **Effect:** none observable in the sessions so far: in `m6-oracle/adventure2` the walk runs 209,445 bytes, to 0x8049E6CD, over the setup's zeros and the single-player modes' statics, and no two neighbouring bytes 0x82 on are Yoshi's character (0x11), so it draws nothing and writes nothing. Another run's statics there (a character select's, a run's) could hold such a pair, and then the walk would draw from the random seed.
- **melee-hd:** the walk is skipped when the list is empty: the setup's own bytes never hold such a pair, and the statics past it aren't modeled; a draw the walk made would show as a random seed difference in the tick the stage starts.
- **Fix:** start the loop only when the list has an entry.
- **Fix impact:** none where no such pair lies in memory; otherwise it removes random draws, gameplay.
- **Source:** `gm_16A2.c` (`fn_801695BC`); ssbm-rs's port (`melee__gm__gm_16A2.rs`); the memory of `m6-oracle/adventure2`'s trace at tick 1198.

## Characters

### Bowser: Whirling Fortress's landing test can't pass

- **Where:** `ftKp_SpecialAirHi_Coll`'s inline landing, `crates/melee-sim/src/game/ft/koopa/special_hi.rs`.
- **Defect:** it stores its attributes' `x70` back into itself, and starts the ground spin `x78` frames back only when the frames spun lie strictly between `x70` and `x70`, which no value does.
- **Effect:** the air landing always starts the ground spin from the same frame.
- **melee-hd:** modeled (the test kept as written; the no-op store left out).
- **Fix:** compare against the intended bounds (not recorded which).
- **Fix impact:** changes Bowser's up special landing; breaks replay and Slippi compatibility.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values) (line 89); `crates/melee-sim/src/game/ft/koopa/special_hi.rs:195`.

### Master Hand: creation marks bones past his parts block

- **Where:** `ftParts_80074E58` (`ftparts.c`), from `Fighter_Create` for Master Hand (and Crazy Hand); `crates/melee-sim/src/game/ft/parts.rs` (`init_parts`, `stray_bone_bit`).
- **Defect:** the function sets flag bits on the bones of `TransN`, `XRotN`, `YRotN`, `HipN`, `TransN2` and part 0x35 by `ftParts_GetBoneIndex`, unchecked. The hands' parts table has no joint for some of them (`part_to_joint` holds 0xFF), so it sets bit 3 (and bit 4 for `TransN`) of byte 8 of "bone" 255, 0xFF8 bytes into a parts block of 0x8C0.
- **Effect:** a stray bit 0x738 bytes past the block's end: in the next block of the fighters' parts pool (another fighter's bone 115, which no character has, so nothing reads it) or in free memory. None observable in the debug VS matches traced (`m6-oracle/mh-fd` compares clean through creation).
- **melee-hd:** modeled: the bit goes to the fighter's parts block that holds that address, or into the heap's image where none does.
- **Fix:** skip a part the table lacks (0xFF).
- **Fix impact:** none on gameplay.
- **Source:** `ftparts.c` (`ftParts_80074E58`); `crates/melee-sim/src/game/ft/parts.rs` (`stray_bone_bit`).

### Sandbag: an animation that follows TransN reads part 0x35 past its parts

- **Where:** `ftAnim_8006EBA4` (`ftanim.c`), for an animation with `x594` bit 0 (one that moves TransN, a dash's); `crates/melee-sim/src/game/ft/anim.rs` (`part_35_joint`).
- **Defect:** it hands `ftAnim_8006E054` the joint of part 0x35 by `ftParts_GetBoneIndex`, unchecked. Sandbag's parts table has no joint for it (0xFF), so the original reads `parts[255].joint`, 0xFF0 bytes into a parts block of 0x370 (55 bones): a heap word the fighter never set.
- **Effect:** none: `ftAnim_8006E054` compares that joint with the tree's only when `x594` bit 5 is set, so the word is never used otherwise. Reached when Sandbag dashes, which only a computer player of the VS kind does (task 1's `m6-oracle/bosses`, Sandbag on the debug menu's Versus page, tick 11448); the Home-Run Contest's Sandbag (computer kind 15) stands still.
- **melee-hd:** modeled: without bit 5 the joint counts as none; with it melee-sim stops by name.
- **Fix:** skip a part the table lacks (0xFF).
- **Fix impact:** none on gameplay.
- **Source:** `ftanim.c` (`ftAnim_8006EBA4`, `ftAnim_8006E054`); `crates/melee-sim/src/game/ft/anim.rs`.

### Crazy Hand: the poke makes Master Hand's lasers

- **Where:** `fn_80158534` (`ftcrazyhandpoke.c`, the poke's accessory), through `it_802F0340`, `Item_80268B18` and `Item_8026862C` to `Item_80267AA8`; `crates/melee-sim/src/game/ft/masterhand/finger.rs` (`hand_beams_lasers`, the hands' shared finger beams; Crazy Hand's `Beams::partners_lasers` carries it).
- **Defect:** the poke's four lasers are made as `It_Kind_MasterHand_Laser` (125, `li r7, 0x7D` in the machine code), not his own laser (127), whose article his creation registers (`ftCh_Init_OnLoad`) and nothing makes. Only Master Hand's creation registers kind 125's article.
- **Effect:** with Master Hand in the match (the single-player modes always field them together) the lasers are Master Hand's, with his laser's attributes. Without him (a debug VS match with Crazy Hand alone) kind 125's article is null and the first laser's creation reads it at address 0x10, which faults: ssbm-rs stops with an unmapped read in `Item_80267AA8` (`m6-crazy-hand/ch-alone-1` at field 5145, and `ch-alone-3`).
- **melee-hd:** modeled with Master Hand there; without him it stops by name, as the console's game stops there ([design call 7](milestone-6.md#design-calls)): `Melee crashes: Crazy Hand's poke makes Master Hand's laser (item kind 125), whose article no Master Hand registered…`.
- **Fix:** make kind 127.
- **Fix impact:** changes the lasers' attributes in the single-player modes where his laser's differ from Master Hand's, so it changes gameplay there; debug VS matches stop crashing.
- **Source:** the decompilation's `fn_80158534` and its listing (`ftcrazyhandpoke.s`); `crates/melee-sim/src/game/ft/masterhand/finger.rs` (`hand_beams_lasers`).

### Master Hand and Crazy Hand: the attack timer divides by a computer level of 0

- **Where:** `ftBossLib_8015BD24` (`ftbosslib.c`), from the hands' timer resets (Master Hand's with `x18`, `x20` and `x1C` of his attributes, Crazy Hand's likewise); `crates/melee-sim/src/game/ft/bosslib.rs` (`boss_attack_timer`).
- **Defect:** the frames until the next attack are `(base / level + rand(hi - lo) + lo) / speed`, the level being the hand's computer level, which a single-player run gives him from its difficulty: 0 on Very Easy. `divw` by zero leaves its result undefined on the PowerPC; the Gekko (as Dolphin and ssbm-rs model it) gives 0 for a nonnegative dividend.
- **Effect:** on Very Easy the base term is 0, so the hands wait only `rand(hi - lo) + lo` frames between attacks, where Easy's level 1 adds the whole base: they attack more often on the easiest difficulty. Reached by Sarah's Classic clear on Very Easy (`recordings/classic-clear`, Master Hand's first timer at tick 17363).
- **melee-hd:** modeled (`ppc::divw`).
- **Fix:** divide by the level clamped to at least 1.
- **Fix impact:** changes the hands' attack rate on Very Easy (gameplay); sessions of it desync.
- **Source:** `ftbosslib.c` (`ftBossLib_8015BD24`); ssbm-rs's `div_i32`; `crates/melee-sim/src/game/ft/bosslib.rs`.

### Mr. Game & Watch: down tilt's interrupt doesn't crouch

- **Where:** `ftGw_AttackLw3_IASA`, `crates/melee-sim/src/game/ft/gamewatch/attack_lw3.rs`.
- **Defect:** it tests the stick held down with `ftCo_Squat_CheckInput`, which only tests and doesn't crouch.
- **Effect:** the stick held down ends the interrupt's checks with him still in the tilt.
- **melee-hd:** modeled.
- **Fix:** enter the crouch when the test passes.
- **Fix impact:** changes Mr. Game & Watch's down tilt interrupts; breaks replay compatibility.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values) (line 90).

### Mr. Game & Watch: aerial landings' items

- **Where:** `ftGw_AttackAirN_ItemTurtleOnLand` and `ItemSparkyOnLand`, `crates/melee-sim/src/game/ft/gamewatch/attack_air.rs`.
- **Defect:** the landing animations of his back and up aerials' items play only in the neutral aerial's landing, since both test `ftGw_MS_LandingAirN`.
- **Effect:** in their own landings the turtle and Sparky keep their aerial's animation.
- **melee-hd:** modeled.
- **Fix:** test each aerial's own landing state.
- **Fix impact:** visual, on items whose animation is state; not recorded whether gameplay reads it.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values) (line 90).

### Mr. Game & Watch: up aerial takes the back aerial's landing lag

- **Where:** `ftGw_LandingAirHi_Init`, `crates/melee-sim/src/game/ft/gamewatch/attack_air.rs`.
- **Defect:** the up aerial's landing takes the back aerial's landing lag.
- **Effect:** his up aerial lands with the back aerial's lag.
- **melee-hd:** modeled.
- **Fix:** use the up aerial's own landing lag.
- **Fix impact:** changes gameplay (frame data players rely on) and breaks replay and Slippi compatibility.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values) (line 90).

### Mr. Game & Watch: the trampoline is destroyed twice

- **Where:** `itGamewatchrescue_UnkMotion1_Anim` and `Item_80269528`, `crates/melee-sim/src/game/it/kinds/gamewatchrescue.rs`.
- **Defect:** the trampoline's animation callback destroys it once its fighter leaves Fire, clears its fighter and owner again in the item it just destroyed, and returns true, which has the animation process destroy it again. The GObj's free waits for its process to return, so the item is still there the second time.
- **Effect:** its destroy's hooks, effects, sounds and camera box run twice.
- **melee-hd:** modeled (both destroys run).
- **Fix:** return false after destroying it.
- **Fix impact:** changes effects, sounds and their handles; breaks replay compatibility.
- **Source:** [engine notes, objects and identity](engine.md#objects-and-identity) (line 17); [the oracle](oracle.md) (line 81).

### Kirby: Mr. Game & Watch's copy walks past its lookup

- **Where:** `ftKb_SpecialN_800F14B4` (the copy's costume put on), then `ftParts_80074D7C` and `ftParts_80074CA0` on Kirby's own parts visibility; `crates/melee-sim/src/game/ft/kirby/hat.rs` (`kb_gamewatch_hat_on`) and `crates/melee-sim/src/game/ft/parts.rs` (`vis_lookup_len`).
- **Defect:** the costume puts its variant lookup (`hat_dynamics[3]`, one entry, one per model group of the costume) in Kirby's own slot 4 (`x5AC.xC[4]`), which his model groups walk by his own count, two. Hiding or showing that slot reads a second entry past the lookup's end: the next word in the copy's file, which is a pointer.
- **Effect:** none observable: in memory the pointer is an address at or above 0x80000000, so as the entry's count (an `int`) it is negative and the walk runs no sets. Another file layout would have the game hide or show DObjs by whatever bytes follow.
- **melee-hd:** modeled: an entry's count that is a pointer in the archive reads as negative.
- **Fix:** give the lookup an entry per model group of Kirby's, or walk it by the costume's count.
- **Fix impact:** none (nothing changes in play).
- **Source:** `crates/melee-sim/src/game/ft/parts.rs:386`; the Kirby CPU match against Mr. Game & Watch (`oracle-kirby-gnw-bf`, tick 1644).

### Kirby: Bowser's copy lands from the aerial breath's start into its loop

- **Where:** `ftKb_KpSpecialAirNStart_Coll`, `crates/melee-sim/src/game/ft/koopa/special_n.rs` (`kp_special_air_n_coll`, under Kirby's `KIRBY`'s `air_start_lands_in_loop`).
- **Defect:** landing during the aerial fire breath's start changes to the grounded breath's loop (`ftKb_MS_KpSpecialN`, Giga Bowser's copy's `GkSpecialN`) with the start's frame, where the other two aerial states land in their own counterparts and Bowser's own aerial start (`ftKp_SpecialAirNStart_Coll`) lands in his grounded start.
- **Effect:** a Kirby with Bowser's copy who lands during the aerial start goes straight into the grounded breath's loop at the start's frame, skipping the rest of the start.
- **melee-hd:** modeled. No checked match lands from the aerial start.
- **Fix:** land in the grounded start (`ftKb_MS_KpSpecialNStart`, `GkSpecialNStart`).
- **Fix impact:** changes Kirby's Bowser copy's landing; breaks replay and Slippi compatibility.
- **Source:** `crates/melee-sim/src/game/ft/koopa/special_n.rs:469`.

### Kirby: Giga Bowser's copy refills its breath while breathing

- **Where:** `ftKb_SpecialNKp_800FA7D4` (the breath's refill, each frame from `ftKb_Init_UnkMotionStates3` for Bowser's and Giga Bowser's copies), `crates/melee-sim/src/game/ft/koopa/special_n.rs` (`kp_refuel`, which leaves out the breath's states without Kirby's `KIRBY`'s `giga_states`).
- **Defect:** the refill skips only Bowser's copy's breath states (443 to 448); Giga Bowser's copy breathes in states 538 to 543, which it doesn't skip.
- **Effect:** with Giga Bowser's copy (in the single-player modes, where Kirby can swallow Giga Bowser), the flame's speed and size refill every frame of the breath while the breath spends them, so it weakens more slowly than Bowser's copy's.
- **melee-hd:** modeled.
- **Fix:** skip Giga Bowser's copy's breath states too.
- **Fix impact:** changes Kirby's Giga Bowser copy in the single-player modes; VS replays never have it.
- **Source:** `crates/melee-sim/src/game/ft/koopa/special_n.rs:216`.

### Kirby: a victim breaking out of Yoshi's copy's egg keeps the shrink's scale

- **Where:** `ftCo_KirbyYoshiEgg_Anim`, `crates/melee-sim/src/game/ft/co/yoshi_egg.rs` (`egg_anim` with `Layer::Kirby`).
- **Defect:** when the victim breaks out, Yoshi's own egg (`ftCo_YoshiEgg_Anim`) sets the model's scale back (`Fighter_UpdateModelScale`) before the fall; Kirby's copy's egg leaves that call out. The fall's state change ends the egg's shrink callback, which would have set the scale back when the shrink was over.
- **Effect:** a victim that breaks out before the shrink's frames are over (20 with Kirby's attributes, which takes many mash inputs, since a hit's damage hook sets the scale back itself) keeps the model, and the bones its hurtboxes and hitboxes follow, at the shrink's scale until something sets it again. Not reached in any checked match.
- **melee-hd:** modeled.
- **Fix:** set the scale back on breaking out, as Yoshi's egg does.
- **Fix impact:** changes the victim's size after an early breakout; breaks replay and Slippi compatibility where it happens.
- **Source:** `crates/melee-sim/src/game/ft/co/yoshi_egg.rs:401`.

### Kirby: Giga Bowser's copy reads a copy file nothing loads

- **Where:** `ftKb_SpecialN_800F16D0` (the copy's items registered, `case Ft_Kind_GKoops`), from `ftKb_SpecialN_800F1BAC`; `crates/melee-sim/src/game/ft/kirby/copy.rs` (`kb_register_copy_items`).
- **Defect:** Giga Bowser has no copy file (`ftKb_Init_803CA9D0[31]` is empty), so the copy loading at the match's start (`ftKb_SpecialN_800EED50`) leaves his copy's data null (`ft_80459B88`'s slot 31, at 0x7C); taking his copy then registers its flame from that data's first article, reading the word at address 0xC through the null pointer (`lwz r3, 0x7c(r5)`, `lwz r3, 0xc(r3)`). His hat is Bowser's (`ftKb_SpecialN_800EFD64`), whose data is loaded only when Bowser is in the match.
- **Effect:** a Kirby given Giga Bowser's copy reads address 0xC, which faults on the console. No swallow gives it: Giga Bowser's creation (`ftGk_Init_OnLoad`) sets `x222A_b0`, which every grab box skips (`ftColl_80078A2C`), so Kirby's inhale passes over him; task 7's `kb-gk` session has Kirby's inhale box on Giga Bowser's grabbable hurtboxes and nothing caught ([the oracle](oracle.md#sessions)). The read is left to a Kirby that starts a match with the copy, which only a single-player setup gives (`gm_16A2`'s `Player_SetUnk4D` from the setup's fighter list, and the cutscene `vi0501`'s Kirbys); whether any setup lists Giga Bowser there is for the single-player modes' tasks to find. VS can't put Giga Bowser in a match.
- **melee-hd:** stops by name (`Melee crashes: Kirby's copy of Giga Bowser has no copy data…`), as a console's game stops there (design call 7).
- **Fix:** give Giga Bowser's copy Bowser's copy data, or load a copy file for him.
- **Fix impact:** changes only the single-player modes, where he appears.
- **Source:** `crates/melee-sim/src/game/ft/kirby/copy.rs:131`; the assembly listing of `ftKb_SpecialN_800F16D0` (`build/GALE01/asm/melee/ft/kinds/ftKirby/ftkirby.s`).

### Kirby: Jigglypuff's copy keeps the roll's look when hit

- **Where:** `ftKb_PrSetCallbacks` and `fn_80100E0C` (Rollout's hooks as Kirby rolls it), `crates/melee-sim/src/game/ft/kirby/special_purin.rs` (`KIRBY`'s `on_death` and `on_damage`, which the shared Rollout's `ro_roll_cbs` and `rollout_hit` in `crates/melee-sim/src/game/ft/purin/special_n.rs` hook).
- **Defect:** Jigglypuff's own Rollout hooks its roll's undo to her damage and death (`ftPr_SpecialS_8013D658`: the model's scale back, `TopN` turned back to her facing, the turn the stick asked for taken). Kirby's copy hooks his generic cleanups instead (`ftKb_Init_800EE7B8`, `ftKb_Init_800EE74C`), whose copy cleanup does nothing for Jigglypuff's copy, so nothing undoes the roll's look when he's hit or KO'd mid-roll.
- **Effect:** hit in the four frames of a squash (the roll's start and each bounce), Kirby keeps the squashed model, and the bones his hurtboxes follow, until a later Rollout or something else sets his scale; `TopN` stays turned side-on and a turn the stick asked for is lost.
- **melee-hd:** modeled.
- **Fix:** hook the roll's undo, as Jigglypuff's own does.
- **Fix impact:** changes Kirby's size after such a hit; breaks replay and Slippi compatibility where it happens.
- **Source:** `crates/melee-sim/src/game/ft/kirby/special_purin.rs:101`.

### Kirby: Jigglypuff's copy's landing dust takes the roll for the slope

- **Where:** `ftKb_PrSpecialAirN_Coll` (Rollout landing from its bounces as Kirby rolls it), `crates/melee-sim/src/game/ft/purin/special_n.rs` (`rollout_air_release_coll`, under `KIRBY`'s `dust_from_roll`).
- **Defect:** it works out the floor's angle and drops it, then hands the dust effect the roll's way (`mv.pr.specialn.x34`) and roll angle (`x14`) where Jigglypuff's own hands it her facing and the floor's angle.
- **Effect:** the dust as he lands from a bounce is turned by his roll angle rather than laid along the floor; an effect only.
- **melee-hd:** modeled.
- **Fix:** pass his facing and the floor's angle.
- **Fix impact:** none on gameplay.
- **Source:** `crates/melee-sim/src/game/ft/purin/special_n.rs:1332`.

### Kirby: Link's and Young Link's copies draw the bow from a table of zeros

- **Where:** `ftKb_LkSpecialNStart_Anim`, `ftKb_LkSpecialNLoop_Anim` and their aerial ones (the draw's frame), reading `ftKb_Init_803B7548`; `crates/melee-sim/src/game/ft/link/special_n.rs` (`link_draw`, under Kirby's `KIRBY`'s `draw_from_zeros`).
- **Defect:** Link's own draw takes the bow's angle and the string's place from his thumbs and his root joint each frame. Kirby's copy takes its three points from a static table whose entries are all zeros, where his bones' positions belong.
- **Effect:** while Kirby draws the bow, the bow's angle (`mv` x8) is `atan2(0, 0)`, the string's place (`mv` xC, x10) is zero, and the nocked arrow's position (`it_802A8398`'s `pos`) is set to the stage's origin every frame of the draw; what that does to the arrow held on his bone hasn't been looked at. The loosed arrow is aimed from his bones, so its flight is unaffected.
- **melee-hd:** modeled.
- **Fix:** take the points from his bones 39 and 44 and his root, as Link's does from his.
- **Fix impact:** changes the drawn bow's angle and the nocked arrow's position in Kirby's Link and Young Link copies.
- **Source:** `crates/melee-sim/src/game/ft/link/special_n.rs:294`.

### Kirby: Samus's copy destroys his effects whether or not the charge's are out

- **Where:** `ftKb_SpecialNSs_800FCD04`, `ftKb_SpecialNSs_800FCD60` and the copy's other ends of the charge (Kirby's inline of `ftSamus_destroyAllEF`), `crates/melee-sim/src/game/ft/samus/special_n.rs` (`samus_charge_effects_off`, under Kirby's `KIRBY`'s `effects_off_always`).
- **Defect:** Samus's own cleanup calls `efLib_DestroyAll` only when her charge's effects flag (`u` x8) says some are out. Kirby's copy calls it unconditionally (then clears his flag, `u` xAC), so every end of the charge, the shot fired or let go, also destroys whatever other effects are attached to him.
- **Effect:** an effect of his own still running as the charge ends (one a hit or a move attached to him) disappears early; effects only, as far as the corpus shows.
- **melee-hd:** modeled.
- **Fix:** check the flag as Samus's does.
- **Fix impact:** none on gameplay found; changes effects shown.
- **Source:** `crates/melee-sim/src/game/ft/samus/special_n.rs:105`.

### Kirby: Mewtwo's copy destroys his effects whether or not the charge's are out

- **Where:** `ftKb_SpecialNMt_80107040`, `ftKb_SpecialNMt_8010709C` and the copy's other ends of the charge (Kirby's inline of `ftMewtwo_SpecialN_ClearGObj`), `crates/melee-sim/src/game/ft/mewtwo/special_n.rs` (`mt_n_effects_off`, under Kirby's `KIRBY`'s `effects_off_always`).
- **Defect:** Mewtwo's own cleanup calls `efLib_DestroyAll` only when his charge's effects field (`u` xC, `x2238_shadowBallGObj`) is set, which nothing ever does (the entry below), so his never destroys anything there. Kirby's copy calls it unconditionally (then clears his field, `u` xA0), so the ball let go of, fired, put away or lost also destroys whatever other effects are attached to him. The same defect as Samus's copy's, above.
- **Effect:** an effect of his own still running as the ball goes (one a hit or a move attached to him) disappears early; effects only, as far as the corpus shows.
- **melee-hd:** modeled.
- **Fix:** check the field as Mewtwo's does.
- **Fix impact:** none on gameplay found; changes effects shown.
- **Source:** `crates/melee-sim/src/game/ft/mewtwo/special_n.rs:143`.

### Mewtwo: a Shadow Ball field nothing stores

- **Where:** Shadow Ball's code reading `ftMewtwo_FighterVars::x2238_shadowBallGObj`.
- **Defect:** the field is named as a GObj but no code ever stores one: Shadow Ball only tests it before destroying his effects, and clears it.
- **Effect:** none observable: the test never passes.
- **melee-hd:** modeled (a zero word).
- **Fix:** not recorded.
- **Fix impact:** not recorded.
- **Source:** [engine notes, fighters' variables](engine.md#fighters-variables) (line 115).

### Mewtwo: the fired ball's dropped comparison

- **Where:** `fn_802C5E18`, `crates/melee-sim/src/game/it/kinds/chargedshot.rs` (`sparkle`, shared with the Charge Shot's `it_802B5EDC`; the Shadow Ball's `full_sparkles` are none).
- **Defect:** the full ball's test compares two variables (`x18`, `x1C`) and does nothing with the result.
- **Effect:** none observable.
- **melee-hd:** modeled (the comparison computed, the Charge Shot's sparkles' test, with no sparkles to spawn).
- **Fix:** not recorded.
- **Fix impact:** none.
- **Source:** `crates/melee-sim/src/game/it/kinds/chargedshot.rs:617`.

### Mewtwo: the forward throw's self-assignment

- **Where:** `it_802C519C` (the full Shadow Ball his forward throw fires), `crates/melee-sim/src/game/it/kinds/mewtwoshadowball.rs`.
- **Defect:** it writes its attributes' `x18` back over itself in his loaded data (`attr->x18 = attr->x18`).
- **Effect:** none observable.
- **melee-hd:** left out (the archive is untouched).
- **Fix:** remove the write.
- **Fix impact:** none.
- **Source:** [engine notes, loaded data the game writes into](engine.md#loaded-data-the-game-writes-into) (line 297).

### Mewtwo: a fully charged Shadow Ball's sound never plays

- **Where:** `ftMt_SpecialN_ReleaseShadowBall` and Kirby's copy's `ftKb_SpecialNMt_801071FC`, both `crates/melee-sim/src/game/ft/mewtwo/special_n.rs` (`mt_n_release`, under Mewtwo's `MEWTWO` and Kirby's `KIRBY` alike).
- **Defect:** both empty the charge before testing it against a full charge to pick the shot's sound, so the test compares 0 with the full charge.
- **Effect:** a fully charged ball plays the ordinary shot's sound (`0x30DB3`), never its own (`0x30DB6`).
- **melee-hd:** modeled.
- **Fix:** test the charge before emptying it.
- **Fix impact:** changes a sound only.
- **Source:** `crates/melee-sim/src/game/ft/mewtwo/special_n.rs:288`.

### Samus: the grapple swing's victim bit from the stack

- **Where:** `it_802B7160` (the grapple beam's button-sequence swing), from `fn_802B805C` (the shared tether's shot, `it::kinds::tether::shot`) through `it_802B9328` (the beam's `GRAPPLE.lead`), `crates/melee-sim/src/game/it/kinds/samusgrapple.rs`.
- **Defect:** the swing copies its hitbox's grabbed-victim-only bit (`x134_4`) from byte 0x15 of `it_802B9328`'s `itSamusGrapple_HitboxData`, past the 0x14 bytes of hitbox words its caller fills. What lies there is `PSMTXConcat`'s save of `f14` from the tip's matrix setup just before, which is 0.0 in the game's code, so the bit is clear.
- **Effect:** the bit decides whom the swing can hit; in play it is clear (watched in ssbm-rs on `hf-roy-samus-fd-56052455`, frame 6217).
- **melee-hd:** modeled for that case (`samusgrapple::SwingSlot::SavedF14`), and for the other two callers (`fn_802B8384`, `fn_802B8524`), whose frames leave `HSD_JObjMakeMatrix`'s save of `r31` there, her `ThrowN` joint's address (`SwingSlot::SavedR31`, the bit its bit 19), from the allocator model ([the oracle](oracle.md), "Samus's grapple swing"). Without the model (the Slippi ruleset's live matches and the player's playback of their recordings, design call 8 of [the Slippi ruleset](slippi-ruleset.md)) the address isn't known and no fixed address stands in for its bit, so those two swings stop by name (`SwingSlot::Unmodeled`, since 2026-11-18; until then they read 0); a swing with the tip's matrix not rebuilt stops too.
- **Fix:** have the caller set the bit.
- **Fix impact:** none if the bit is set clear, as play leaves it.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values) (line 75); [the oracle](oracle.md) (line 222).

### Samus: the grapple beam's ignore id from the stack

- **Where:** `it_802B7C18` (the grapple beam's spawn, the tether's shared `spawn` with the beam's `Tether::stale_ignore_id` set), `crates/melee-sim/src/game/it/kinds/tether.rs`; read by `it_8026FCF8` (an item's hitbox joining its group), `it_8026FAC4` and `it_8026FC00` (a fighter remembered as a group's victim), `crates/melee-sim/src/game/it/coll.rs` and `game/ft/attack.rs`.
- **Defect:** it fills a `SpawnItem` on its stack but never its `x40` (0x6C into its 0x98 frame), which becomes the item's ignore id (`xAC4_ignoreItemID`). The word is what a deeper call left at that depth during the fighter's animation process (`Fighter_procAnim`'s animation walk and the calls after it, before the state's animation callback spawns the beam): `TObjUpdateFunc`'s address, a DObj's or another heap address in every case seen.
- **Effect:** items sharing a nonzero id share their hitboxes' victims. The other items' ids are 0 or small attack ids (`it_804D6D14`), so a beam's address shares with no other item, and its own boxes share their groups. Two beams out at once could hold the same word (two Samuses grappling in one animation pass) and share victims; a zero word would stop the beam's boxes sharing at all.
- **melee-hd:** the id stays unknown (`it::IgnoreId(None)`, left out of the comparison) and the hit groups take it as nonzero, the beam's own, and no other item's (`IgnoreId::is_set`, `IgnoreId::same`); two unknown ids met, or one against a known id in main memory's addresses, stop by name. That the word is never zero no tripwire can see: ssbm-rs's scan (2026-11-15, the original code, no `--port`, logging the word at `Item_80268B18`'s call) found no zero in 190 spawns in 30 sessions (88 in 23 before any divergence from a replay's recording), and found the word follows the grab that spawned the beam (the saved return address): from `fn_800D9558` always `TObjUpdateFunc`'s address (`0x8035E860`), from `ftCo_AirCatch_Anim` always a live `HSD_DObj` in the heap (its class word `0x80405450`), from `fn_800D9930` a heap pointer; the item's `xAC4` equalled the word every time, no two beams were out at once, and no other item held an address-like id. A code address or a live object's address can't be zero, so the assumption stands on each path's kind of word, not only the count; a zero would still send this back for review ([the engine notes](engine.md#uninitialized-values)).
- **Fix:** set `x40`.
- **Fix impact:** none seen: no recording has two beams out at once.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values); [the oracle](oracle.md#the-grapple-beams-ignore-id) (`m6-replay-2/stage3`, tick 9102); `crates/melee-sim/src/game/it/mod.rs` (`IgnoreId`).

### Samus: the grapple beam reads its owner as an item

- **Where:** `it_802A2428` (the hookshot unit's scale, which the grapple beam uses), `crates/melee-sim/src/game/it/kinds/tether.rs` (`stop_anim`, shared by the hookshot and the beam).
- **Defect:** it reads its owner, a fighter, as an item: the item's `scl` sits where a fighter keeps its height (`x34_scale.y`).
- **Effect:** none observable: the beam takes her height times its attributes' scale.
- **melee-hd:** modeled.
- **Fix:** read the fighter's height through the fighter.
- **Fix impact:** none.
- **Source:** [engine notes, fighters' variables](engine.md#fighters-variables) (line 117).

### Mario: the cape reads a fighter field on an item

- **Where:** `it_2725_Logic41_PickedUp` (Mario's cape, picked up), `crates/melee-sim/src/game/it/kinds/mariocape.rs`.
- **Defect:** it picks its state with `ftLib_GetGroundAir` on its own GObj; the word at the fighter's `ground_or_air` offset (`+0xE0`) is, in an item, its first dynamic bone set's count, which the cape never writes, so it holds what its block held.
- **Effect:** the state depends on the block's last item; probed zero (a fresh block) on a ranked Mario replay.
- **melee-hd:** modeled (`Item::xD4_dynamicBones`, kept from the slot's last item).
- **Fix:** test the item's own ground or air state.
- **Fix impact:** could change the picked-up cape's state where the block held a nonzero count; not recorded.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values) (line 70).

### Link: the boomerang's spin takes a stack word for w

- **Where:** `it_802A0534` (the boomerang throw), `crates/melee-sim/src/game/it/kinds/linkboomerang.rs`.
- **Defect:** it reads the hand's matrix's turn into the x, y and z of a stack `Quaternion` whose w it never sets, and writes that as the spinning part's rotation, as `lb_8001044C` does.
- **Effect:** none observable on both Link replays (nothing reads that w).
- **melee-hd:** stale (`jobj::set_rotation_stale_w`).
- **Fix:** set w, or write Euler angles.
- **Fix impact:** none.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values) (line 82).

### Ness: the yo-yo's drag runs the link behind's collision

- **Where:** `it_802BF4A0` (the yo-yo dragged along the ground during a smash's charge), `crates/melee-sim/src/game/it/kinds/nessyoyo.rs` (`drag`, the step it gives `strand::walk_out`).
- **Defect:** for each link out past the yo-yo, the step moves the link, then runs the airborne collision pass (`it_802BF030`) on the link before it (`cur`), which has already had its pass, not on the link it just moved (`next`).
- **Effect:** the link before gets a second pass from where its last left it, and the moved link meets the stage only through its own pass from 1.5 above the hand's point's height (`it_802A42F4`); what that changes in the string's shape on uneven ground hasn't been looked at.
- **melee-hd:** modeled.
- **Fix:** pass `next`.
- **Fix impact:** may move the yo-yo's string links while charging, and with them the yo-yo's place and hitbox; breaks replay and Slippi compatibility where it does.
- **Source:** `crates/melee-sim/src/game/it/kinds/nessyoyo.rs:392`; the decompilation's `it_802BF4A0` (`it_802BF030(cur, 0, size)` in the loop).

### Sheik: the needles' bounce draws twice

- **Where:** `itSeakneedlethrown_UnkMotion0_Coll` and `it_2725_Logic109_HitShield` (and the hit hooks sharing it), `crates/melee-sim/src/game/it/kinds/seakneedlethrown.rs` (`random_abs`).
- **Defect:** `ABS(table[HSD_Randi(8)])` is a macro that evaluates its argument twice: one random draw for the sign test, another for the value.
- **Effect:** each bounce draws an extra random number, moving every later draw of the match's one random seed. The table's entries are all negative, so the value's sign comes out right.
- **melee-hd:** modeled.
- **Fix:** draw once.
- **Fix impact:** changes the random sequence after any needle bounce, so gameplay after it; breaks replay and Slippi compatibility.
- **Source:** `crates/melee-sim/src/game/it/kinds/seakneedlethrown.rs:157`.

### Sheik: the chain reads its clank switch before writing it

- **Where:** Sheik's chain swing, `itSeakChain_ItemVars::x18`, `crates/melee-sim/src/game/it/kinds/seakchain.rs` (`link_coll_clank`).
- **Defect:** the chain reads its clank switch at the start of each swing, which a new chain does before writing it, so the first swing finds the block's last item's bytes there.
- **Effect:** the switch decides only whether a link newly meeting the stage, and not already sounding, clanks: the first swing's clank depends on the previous item.
- **melee-hd:** read there and nowhere else, counted as a read.
- **Fix:** initialize the switch at the chain's spawn.
- **Fix impact:** sound only, but sound handles are state; not recorded further.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values) (line 80).

### Sheik: Vanish explodes early when the wind-up changes between the ground and the air

- **Where:** `ftSk_SpecialHi_80113324` and `ftSk_SpecialHi_80113390` (the wind-up leaving and landing on the ground), `crates/melee-sim/src/game/ft/zelda/special_hi.rs` (`teleport_start_to_air`, `teleport_start_to_ground`, which set `Teleport::start_cb`; Sheik's is her explosion, `fn_80112ED8`, under `SHEIK`).
- **Defect:** Sheik's code is a copy of Zelda's Farore's Wind, whose wind-up changes set the wind-up's effect again as the accessory; Sheik's set her explosion there instead, which her wind-up's own start doesn't set (her travel's start does, `SHEIK.vanish_at_travel`).
- **Effect:** when the wind-up lands or leaves the ground, the explosion goes off at once (the flash item `it::kinds::seakvanish`, its effect and sound) if no effect of the state's is out (`x2219_b0`), then again when the travel starts: two flashes. Reached in `roy-sheik-fd` (the aerial wind-up landing on its frame 23, then the travel's explosion on frame 36), `bowser-sheik-ys-63ee0a54` and `Game_20260129T133446` (the grounded wind-up leaving the ground on its frames 6 and 3), found by a probe in the scratch mutation build.
- **melee-hd:** modeled.
- **Fix:** set no accessory on the wind-up's changes (or the wind-up's own, if it had one).
- **Fix impact:** changes gameplay (one flash fewer where it happens, so its hits); breaks replay and Slippi compatibility.
- **Source:** `crates/melee-sim/src/game/ft/zelda/special_hi.rs` (`teleport_start_to_air`); refactor task 11's teleports ([refactor](refactor.md#task-11-the-teleports)).

### Zelda: Din's Fire's explosion keeps its x speed

- **Where:** `itZeldadinfireexplode_UnkMotion0_Phys`, and PK Flash's blast's `itNessPKFlashExplode_UnkMotion0_Phys` (the same code); both blasts run `steeredshot::blast_stopped`, `crates/melee-sim/src/game/it/kinds/steeredshot.rs`.
- **Defect:** it stops the vertical and depth speeds, clearing z twice and leaving x.
- **Effect:** not recorded.
- **melee-hd:** modeled.
- **Fix:** clear x.
- **Fix impact:** not recorded.
- **Source:** `crates/melee-sim/src/game/it/kinds/steeredshot.rs` (`blast_stopped`); refactor task 25 ([refactor](refactor.md#task-25-the-held-items-and-the-steered-shots)).

### Yoshi: the egg keeps a powershield's flags, and its timer counts down a grab's address

- **Where:** `ftYs_Init_8012BECC` (raising the egg) and `ftCo_80093BC0` (the powershield's timers, from `ftYs_GuardOn_1_Anim` and `ftYs_GuardDamage_Anim`), `crates/melee-sim/src/game/ft/yoshi/guard.rs` and `crates/melee-sim/src/game/ft/co/guard.rs` (`powershield_tick`).
- **Defect:** a powershield sets `x221C_b1` and `b2` (the reflector's window, the powershield's) with their timers in `mv` x14 and x18, and only the timers' own function clears them, run only by the powershield's state and the shield's stun. The others' shield raise (`ftCo_800924C0`) clears both flags and timers, but Yoshi's egg has its own raise, which clears neither. So when Yoshi leaves his powershield before its window ends (a spot dodge, a roll, a grab out of it), the flags stay set through every state after, however long, and his next shield stun counts down whatever later states left in those words: a grab's hold joint (`fn_800D9CE8` and `fn_800DA1D8` store it in `mv` x18), in whole, or in part where a later state wrote a byte into it (the damage states' `x1A`).
- **Effect:** while `b2` stays set, the next hit on his egg, however late, counts as a powershield (`ftColl_80076808`'s shield hit: no shield damage, the release window, the powershield's flash, sound and statistic; the stun keeps his model), as long as no shield stun has run the timer out; and that stun's timer reads an address as a float: any main-memory address (0x80000000 to 0x817FFFFF) starts with 0x80 or 0x81, which makes the word -0 or a negative float under 2^-123 in size, so one less is -1.0 and both flags clear on the stun's first frame, whatever the address. `b1` surviving makes that frame also take down a reflector that is no longer there and set the shield's absorb shape again. Reached by `m6-ssbmrs-replay/match1`'s third match (a powershield and an immediate spot dodge, much later a grab and a forward throw hit by Fox, then a hit on the egg: tick 17785) and `m6-guard-stale/yoshi-grab` (a powershield, a spot dodge out of it, a grab, Mario breaking out, then his jab on the raised egg: tick 1839).
- **melee-hd:** modeled: the flags persist as in the original, and the timer's read takes the word as the range an address's bytes allow, which here gives -1.0 whatever the address (`ft::vars::Vars::f32_through`); a read whose result depended on the address would stop.
- **Fix:** clear the flags and timers in Yoshi's raise as `ftCo_800924C0` does (or clear them on leaving the shield's states).
- **Fix impact:** changes gameplay: Yoshi's late shield hits stop counting as powershields; breaks replay and Slippi compatibility where it happens.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values); `crates/melee-sim/src/game/ft/co/guard.rs` (`powershield_tick`).

## Ice Climbers and the computer player

### A computer player's DI with no knockback reads two registers it never set

- **Where:** `ftCo_800AC5A0` (the computer player's DI in hitstun, behavior 18, marked `@bug` in the decompilation), from `ftCo_800B2790`, `crates/melee-sim/src/game/ft/cpu_move.rs` (`cpu_di`) and `crates/melee-sim/src/game/ft/cpu_ai.rs` (`Leftover`).
- **Defect:** with no knockback it pushes the stick by r5 for x and r30 for y, neither of which it or its caller sets for that path: r5 holds what the computer player's frame (`ftCo_800B3900`) left (for Nana on her way back to Popo, Popo's state or her held item's address; for a VS CPU often a stack address or a flag the behavior pick's floor check left, `mpCheckFloor`, or, on the four stages whose floors it may exclude, what that check's stage call left, `ftCo_800A1B38`: on Big Blue 1 or 0 by the floor's joint (`grBigBlue_801EF844`), on Corneria the third flag of `grCorneria_801E2D90`'s chain of joint tests, 1 when the floor's collision joint is 0, 1, 2 or 5 and else 0, and on Venom the address of the collision joints' array that `mpJointFromLine` leaves in r5), r30 its caller's `Fighter*`, so the stick's y is the low byte of the fighter's address.
- **Effect:** Ice Climbers matches go different ways when the heap is laid out differently: a match started from a console's menus and the same match under Slippi's playback give Nana different addresses, so a replay of an Ice Climbers match leaves its recording at the first such DI (Peach back-throwing Nana at frame 10,137 in the benchmark's first recording, replaced on 2026-11-19 by one made in playback's layout).
- **melee-hd:** modeled: the allocator model gives each fighter the original's address, and each function on the way returns the r5 it leaves (`cpu_ai::Leftover`), the floor search included (`Geometry::check_floor_r5`) and Mushroom Kingdom's, Corneria's and Venom's excluded floors (`Running::excluded_floor_r5`, `crates/melee-sim/src/game/ft/cpu.rs`; Mushroom Kingdom's and Venom's from the allocator model's address of the joints' array, `Geometry::joints_addr`); a leftover not followed stops, as Big Blue's excluded floors do. Slippi's NanaDeterminism code clears r30 (and r5 in 3.19's), which the Slippi ruleset follows.
- **Fix:** push the stick neutral, or along a defined direction, with no knockback.
- **Fix impact:** changes Nana's DI in those cases; breaks vanilla replay compatibility for Ice Climbers matches (Slippi's code already fixes it online, differently in 3.16 and 3.19).
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values) (lines 93 and 95); [performance](performance.md) (line 186); [the oracle](oracle.md) (line 140).

### The computer player heads for a stack vector when no island end is in reach

- **Where:** `ftCo_800A4768` (the island end beside a fighter) with its caller `ftCo_800A75DC` (heading for a fighter), from the VS decision, from computer kind 23's (the single-player opponents', `ftCo_800B2AFC`'s case, whose target search is its own call at the same depth), from the single-player kinds 8, 10, 14, 17, 19 to 22 and 28 (`crates/melee-sim/src/game/ft/cpu_kinds.rs`, `cpu_toward_from`, `cpu_nearest_ally`) and from `ftCo_800AE7AC` (heading back from off camera, after `ftCo_800A6FC4` finds no island toward the blast zones' middle), `crates/melee-sim/src/game/ft/cpu_vs.rs` (`cpu_island_end_beside`, `cpu_toward`, `cpu_back_on_screen`, `cpu_island_toward`) and `cpu_decide.rs` (`cpu_find_target_lr`).
- **Defect:** `ftCo_800A4768` writes its out vector only when some island end beside the fighter is in reach, and returns 0 either way; with none (an airborne target with no floor below, between every island's ends, as under Final Destination), `ftCo_800A75DC` sets the destination from its stack vector unwritten. Off camera on the ground, that vector's slot lies in the frame `ftCo_800A6FC4` has just left, where its prologue saved f20 (`stfd f20, 0xA8(r1)`), and nothing writes it between.
- **Effect:** the computer player heads for what the stack held: under the VS decision, the back chain and saved return address the target search's frame left there, two tiny negative floats, about the stage's middle at floor height. `cpu-ics-fd` reads it 25 times (first in tick 3260) and `cpu-sweep-samus-fd` from tick 5721. Computer kind 10 (`ftCo_800AFC40`, Events 15 and 48) heads for its nearest ally, and that search (`ftCo_800A50D4`) runs below the vector: its calls to `ftCo_IsAlly` and `ftCo_800A0F00` save its r30 and r31 there (a GObj's or a fighter's address, and the fighter's `CpuFighter` pointer, all tiny negative floats) and `sqrtf` stores each distance over the second word, so the destination is about the stage's middle at floor height on the x and the last distance measured on the y. Off camera the destination takes f20's two words, which hold the boot's 0.0 (nothing from `main` down to the computer player's frame writes f20), so the computer player heads for (0, 0); no oracle match reaches that case (on `cpu-stage-poke-floats` every airborne target had an island end in reach), leaf-check's `cpu_vs` `OffCameraGround { target_under }` does.
- **melee-hd:** modeled (the target search returns the return address it leaves, and the VS decision hands the vector to the call; off camera the vector is f20's words, `hsd::gobj::PROC_F20`; computer kind 10's from the allocator model's addresses and the distances); a caller that doesn't give it stops.
- **Fix:** leave the destination as it was, or head for the target, when no end is in reach.
- **Fix impact:** changes where a computer player heads while its target is under the stage; a replay's recorded inputs keep its fighters' motion, but the CPU's state, and a free-running CPU, differ.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values) (the island end's paragraph and the off-camera one); `crates/melee-sim/src/game/ft/cpu_vs.rs` (`cpu_back_on_screen`).

### The Ice Climbers' freeze glitch

- **Where:** `ftNn_Init_80123954` (whether Nana joins Popo's Squall Hammer), `crates/melee-sim/src/game/ft/popo/nana_special_s.rs` (`nana_join_special_s`).
- **Defect:** when Popo starts his side special with Nana in hitstun, the code clears her `x1A5C`, the link to the fighter she is frozen with, so the partner it pointed to is no longer thawed through her.
- **Effect:** Slippi ships a fix for it as the freeze glitch fix (`External/FreezeGlitchFix`, a nop over that store); its effect in play isn't described in melee-hd's sources, and no replay at hand tells the fix and the original apart.
- **melee-hd:** modeled; the Slippi ruleset's fix is `Rules::freeze_glitch_fix`.
- **Fix:** keep `x1A5C`, as Slippi's code does.
- **Fix impact:** changes gameplay where the glitch would happen; the Slippi ruleset already has the fix.
- **Source:** [the oracle](oracle.md) (line 135); `crates/melee-sim/src/game/ft/popo/nana_special_s.rs:67`.

### Nana reads a held item's kind as an action state

- **Where:** `ftCo_800ADE48` (Nana's decision) calling `ftCo_800A5980`, `crates/melee-sim/src/game/ft/cpu_decide.rs` (`cpu_throws_held_item`).
- **Defect:** `ftCo_800A5980` tests a fighter's action state, and the decision hands it the `Item*`, so it reads the item's kind, the word at the same offset (`+0x10`).
- **Effect:** items of kinds 43 to 46, 211 to 213 and 217 pass as dangerous, so Nana throws them; Peach's turnips (kind 0x63) pass neither test, so she keeps one.
- **melee-hd:** modeled (the kind tested against those numbers).
- **Fix:** test the item's kind against the items meant.
- **Fix impact:** changes Nana's item throws; breaks replay compatibility for Ice Climbers matches with items about.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values) (line 76); [the oracle](oracle.md) (line 220).

### The computer player's tumble prediction takes the wrong root

- **Where:** `ftCo_800ABBA8` (tumbling, behavior 15), `crates/melee-sim/src/game/ft/cpu_move.rs` (`cpu_tumble`).
- **Defect:** predicting where its fall lands, the code takes the square root of the frames where the square belongs.
- **Effect:** the computer player's guess of whether its fall lands above its destination is wrong, which decides whether it drifts toward it; Nana's tumble runs it.
- **melee-hd:** modeled.
- **Fix:** use the square of the frames.
- **Fix impact:** changes computer players' drift out of tumble (Nana included); breaks replay compatibility for Ice Climbers matches.
- **Source:** `crates/melee-sim/src/game/ft/cpu_move.rs:984`.

### The computer player's DI switch takes a caller's register

- **Where:** `ftCo_800ADE48` (choosing a behavior), `crates/melee-sim/src/game/ft/cpu_decide.rs` (`cpu_choose_behavior`).
- **Defect:** the code never sets the DI switch's flag in the case it means to take it, using what r31 held in its caller.
- **Effect:** not recorded.
- **melee-hd:** modeled (`di_switch` is that register's truth).
- **Fix:** set the flag.
- **Fix impact:** not recorded.
- **Source:** `crates/melee-sim/src/game/ft/cpu_decide.rs:326`.

### The computer player's attack rolls on a stale flag from a Starman or hammer

- **Where:** `ftCo_800B658C` (attacking, behavior 2) reading `CpuFighter::xF8_b6`, which under the VS decision (`ftCo_800B24B8`) only `ftCo_800A20A0` writes, on frames whose target is an enemy with a Starman or a hammer (`ftCo_800A5CE0`); `crates/melee-sim/src/game/ft/cpu_attack.rs` (`cpu_attack_behavior`).
- **Defect:** the VS decision neither refreshes nor clears the flag on other frames (the other computer kinds' decisions refresh it every frame, `ftCo_CpuUpdateTargetDistance`), so it keeps the answer of the last frame an enemy had a Starman or a hammer until a roll clears it. The approach (`ftCo_800AB224`) and standing (`ftCo_800ACD5C`) read it only while that enemy is the target (`xF9_b1`), but the attack reads it without that test, stale.
- **Effect:** a computer player attacking on the ground may, at its level's chance (5% a level), roll away from an ordinary target long after the Starman or hammer has gone (`ftCo_800BA2E8`): in `cpu-approach-yoshi-bf` at tick 4,967 (no enemy with either) and `cpu-approach-captain-dl` at tick 4,803 (its target has the hammer's music, but with `x2338` set, which `ftCo_800A5CE0` doesn't take).
- **melee-hd:** modeled: the flag persists as in the original.
- **Fix:** refresh the flag on every decision, or test `xF9_b1` in the attack as the other two readers do.
- **Fix impact:** changes computer players' rolls in items-on matches; a replay's recorded inputs keep its fighters' motion, but the CPU's state, and a free-running CPU, differ.
- **Source:** `crates/melee-sim/src/game/ft/cpu_attack.rs:1169`; [the oracle](oracle.md#the-cpu-ai).

### A shrunk Yoshi's jump writes its script's end twice

- **Where:** `ftCo_800A0508` (a shrunk computer Yoshi jumping toward a destination near it), `crates/melee-sim/src/game/ft/cpu_move.rs` (`cpu_small_yoshi_jump`).
- **Defect:** `ftCo_CpuFinishWithNeutralY` already ends the script with `CpuCmd_Done`, and the function writes another `Done` after it.
- **Effect:** none observable: the script stops at the first `Done`, and the second is a byte in the script buffer past it that nothing plays.
- **melee-hd:** modeled: both are written, so the buffer compares with the original's.
- **Fix:** drop the second `Done`.
- **Fix impact:** none in play; the CPU's script buffer would differ from the original's by that byte.
- **Source:** `crates/melee-sim/src/game/ft/cpu_move.rs:349`.

### Nana's input ring starts with the heap's C-sticks

- **Where:** `ftCo_800A101C` (a computer player's setup), read by `ftCo_800B0AF4`, `crates/melee-sim/src/game/ft/cpu_ai.rs`.
- **Defect:** the setup fills the 30 entries of the ring Nana follows Popo's inputs through (`CpuFighter::xFC`) but their C-stick and two bytes after it (`cstick`, `xA`, `xB`), and points her reading end five entries behind his writing one, so her first five reads take C-sticks the block held.
- **Effect:** not recorded: her first five frames of following, at the match's start (in her entrance), take the heap's C-stick.
- **melee-hd:** modeled: in a session from power-on the ring's block holds the heap's image's bytes (`game::leftovers`, the `Fighter` read from it), and zero in a replay, as Slippi's zeroed block.
- **Fix:** clear the C-stick with the rest.
- **Fix impact:** none in replays, whose blocks are zeroed.
- **Source:** [engine notes, a session's heap leftovers](engine.md#uninitialized-values).

## Items

### A rare Pokémon is recorded before it's made

- **Where:** `it_8027A4D4` (the Poké Ball's draw) and `it_8027AB64` (the release), `crates/melee-sim/src/game/it/pokemon/mod.rs` (`rare`, `release`).
- **Defect:** the draw marks the match's rare Pokémon as out (`Item_804A0E24.rare_spawned`) and records Mew or Celebi in the save (`gm_80172BC4`, `gm_80172C04`: the clock's time, pending, noted), and the release records it again, all before `Item_80268B18` makes the item, which gives nothing back when its hold kind is at its limit (`Item_8026784C`) or no GObj or block is left. The release then returns false with nothing made.
- **Effect:** none observed: in the Celebi sessions every drawn Celebi came out. Were the spawn to fail, the match's one rare release would be spent and the save would note Mew or Celebi as seen (its special message pending; for Celebi, its trophy given at the next main menu, `gm_80173EEC`) with none on screen.
- **melee-hd:** modeled: the records are written where the original writes them (`Running::record_rare_pokemon`), before the spawn.
- **Fix:** record the rare Pokémon and mark it out only once `Item_80268B18` returns an item.
- **Fix impact:** none in play; a save could no longer note a rare Pokémon never seen.
- **Source:** `crates/melee-sim/src/game/it/pokemon/mod.rs` (`rare`, `release`); the decomp's `it_279C.c`.

### Training's Pokémon list names Ditto, whom its draw can't pick

- **Where:** `it_8027A780` (a draw from a list of Pokémon) with `common_pokemon`, the list `it_8027AB64` takes in Training (`gm_8018841C`), `crates/melee-sim/src/game/it/pokemon/mod.rs` (`draw_from_list`, `COMMON_POKEMON`).
- **Defect:** the list names Ditto (`It_PKind_Metamon`), but the draw weighs each entry by the Poké Ball's table, where Ditto's weight is 0 (`ItCo.usd`), and takes the first entry whose running total passes the draw strictly (`rand_int < accum`), so an entry of weight 0 never comes out. Ditto's entry is dead; an event's list, drawn the same way (`it_8027A9B8`), can't pick it either, so only the debug menu's Pokémon brings Ditto out of a ball.
- **Effect:** Training's Poké Balls never let Ditto out, though its list offers it.
- **melee-hd:** modeled: the draw runs over the list as the original does.
- **Fix:** give Ditto a weight in the table, or drop it from the list.
- **Fix impact:** a weight changes every VS match's Pokémon draws (gameplay, replays and Slippi peers desync); dropping the entry changes Training's draws only.
- **Source:** `crates/melee-sim/src/game/it/pokemon/mod.rs` (`draw_from_list`); the decomp's `it_279C.c`; the items audit's `DITTO` reason.

### A beaten enemy's trophy list takes twenty trophies into ten slots

- **Where:** `it_8027CC88` (a single-player mode's trophy from a beaten enemy, `itzako.c`) with `tyDisplay_8031C354`, `crates/melee-sim/src/game/it/zako.rs` (`trophy_roll`).
- **Defect:** the roll lists the trophies like the stage's (`stage_info.x6E4`) into a ten-entry stack buffer (`sp1C`, at `r1+0x1C`) in two calls, each of up to ten: the second writes from the first's count on, so up to twenty entries land in ten slots, the last ten over the frame's words above it (`r1+0x44` to `0x6C`: the position buffer `it_8026BB88` fills next, and unused words), below the saved registers.
- **Effect:** none observable: the draw (`HSD_Randi` of both counts) reads only entries the calls wrote, before `it_8026BB88` overwrites the position words, and nothing else reads the overwritten words.
- **melee-hd:** modeled: the roll keeps a twenty-entry list, the second call writing from the first's count (`trophy_roll`, held unaliased until a session or check reaches a hit; Training never rolls, docs/milestone-6.md's task 13).
- **Fix:** size the buffer for twenty, or bound the second call by what's left.
- **Fix impact:** none on gameplay (the trophy drawn is the same).
- **Source:** ssbm-rs's `it_8027CC88` (`crates/game/src/tu/melee__it__itzako.rs`, transliterated from the machine code: `addi r4, r1, 0x1c`, the second call's `add r4, r4, r0`, `addi r4, r1, 0x44`); the decomp's `itzako.c` (`s32 sp1C[10]`) and `tydisplay.c` (`count >= max`).

### A hit trophy falls at speeds its block's last item left

- **Where:** `itCoin_Logic116_DmgReceived` and `itCoin_UnkMotion3_Phys` (the single-player coin, `itcoin.c`), `crates/melee-sim/src/game/it/kinds/trophycoin.rs` (`damaged`, `phys3`).
- **Defect:** only Snag the Trophies' coins (kinds 2 and 3) get their fall speeds (`xDD4_itemVar.coin.x8`, `xC`) at the spawn (`it_802F2094`); a trophy's coin (kind 0) falls at its attributes' speeds instead and never writes them. Hit, every coin adds its kind's speed to `x8` (a trophy's `attr->x8`) and flies off in state 3, whose physics falls at `x8` and `xC`: for a trophy, the item block's words from its last item (`HSD_ObjAlloc` doesn't clear them, nor does item creation).
- **Effect:** a trophy dropped in Adventure (a stage's trophy point or a beaten enemy's roll) and hit before it's picked up falls at whatever its block's last item kept at those offsets, plus `attr->x8`: its flight depends on which item used the block before.
- **melee-hd:** the port reads the item's variables as the block left them (`it::Var` over the union's bytes, `ItemVars::left`: the block's value, and a stale read, which the oracle reports); held unaliased until a session reaches it, which then shows what to model.
- **Fix:** set a trophy's `x8` and `xC` from its attributes' fall speeds at the spawn, as the other kinds' are.
- **Fix impact:** changes a hit trophy's flight in Adventure and Classic's bonus stage; replays of those modes would differ only where a dropped trophy is hit.
- **Source:** the decomp's `itcoin.c` (`it_802F2094`'s `x4` branch, `itCoin_Logic116_DmgReceived`'s `switch`, `itCoin_UnkMotion3_Phys`); ssbm-rs's `melee__it__kinds__itcoin.rs`.

### A fighter's unload reads the next item from an item it destroyed

- **Where:** `it_8026B7F8` (every item lets a fighter going away go, from `Fighter_Unload_8006DABC`), `crates/melee-sim/src/game/it/forget.rs` (`fighter_unloaded`).
- **Defect:** the walk over the items' process link destroys an item a fighter has (`xDC8_word.flags.x13`) whose owner, before its `evt_unk` ran, was the fighter going away (`Item_8026A8EC`, which frees its GObj), then steps to `cur->next`, a word of the freed GObj. `HSD_GObjFree` unlinks the GObj without clearing its `next` and `HSD_ObjFree` writes only its first word, so the word still names the item after it.
- **Effect:** none observable: the GObj's free is the destroy's last call, so nothing takes its block before the walk reads it. (The fighter unload's sessions reach no such destroy: no computer player left holding an item.)
- **melee-hd:** modeled: the walk reads the freed GObj's `next` from its pool's slot, which keeps it as the original's block does.
- **Fix:** read `cur->next` before the callback and the destroy.
- **Fix impact:** none.
- **Source:** `crates/melee-sim/src/game/it/forget.rs` (`fighter_unloaded`); the decomp's `it_26B1.c`.

### Item creation clears one coordinate three times

- **Where:** `Item_80267AA8` (a new item's variables), `crates/melee-sim/src/game/it/item.rs` (`init_vars`).
- **Defect:** it clears `xC58.x` three times and never y or z, which keep the block's last item's values.
- **Effect:** not recorded.
- **melee-hd:** modeled.
- **Fix:** clear x, y and z.
- **Fix impact:** not recorded.
- **Source:** `crates/melee-sim/src/game/it/item.rs:360`.

### A Blizzard puff's flag set in its freed block

- **Where:** `it_802750F8`, `crates/melee-sim/src/game/it/lib2725.rs`.
- **Defect:** when a Blizzard puff is freed by its first frame's collision, the code sets its flag in the freed block.
- **Effect:** a write into freed memory; seen in tick 7122 of `hf-fox-ics-ps-03b0d4e2-rf`; what it changes is not recorded.
- **melee-hd:** modeled (the freed item's slot looked up by its GObj).
- **Fix:** skip the write once the item is freed.
- **Fix impact:** not recorded.
- **Source:** [the oracle](oracle.md) (line 213).

### The weighted draw reads past its weights

- **Where:** `bisectValue`, from `it_8026C65C` (a weighted draw from a table), `crates/melee-sim/src/game/it/spawn.rs` (`bisect`).
- **Defect:** past the last weight it reads the block's uninitialized slack.
- **Effect:** none observable: there both answers are the same.
- **melee-hd:** modeled (the read left out).
- **Fix:** bound the read.
- **Fix impact:** none.
- **Source:** `crates/melee-sim/src/game/it/spawn.rs:99`.

### The Super Scope's affordable level returns its GObj: infinite ammunition

- **Where:** `it_80291DAC` (the level a charge fires with the ammunition left) and `it_80291F14` (spending a shot), `crates/melee-sim/src/game/it/kinds/sscope.rs` (`affordable`, `spend`), with the fighter's scope states in `crates/melee-sim/src/game/ft/co/item_scope.rs`.
- **Defect:** when the charge's level costs more than the ammunition left, `it_80291DAC` walks down the levels to 1 for one it can afford; when none is (or the charge's level is already 0), it ends without a return and the machine code returns its first argument, the scope's GObj address. Its callers take that as a level. A charged shot keeps it in the fighter's state (`fn_800D8140` and `fn_800D81D0`, `mv.co.common.x0`) and fires it (`fn_800D84D4`), which no level case matches, so it only clicks. A hit while charging (`fn_800D7938`) spends it: `it_80291F14`'s inline copy of `it_80291D38` has no case for it and leaves the cost in the level's register, so it subtracts the address itself, and a few shots minus an address in main memory (0x80000000 and up, a negative word) is a positive count over two billion. (`it_80291D38` called on its own returns its first argument, the GObj address, for such a level; nothing in the game calls it so.)
- **Effect:** the well-known Super Scope glitch that gives it effectively infinite ammunition: with less ammunition left than a level 1 shot costs (one shot), charge past level 0 and be hit while charging, and the scope has over two billion shots for the rest of its life. Charged without a hit, the shot only clicks, and the fighter's state word holds the scope's address, which Slippi records as the post-frame "hitstun" word.
- **melee-hd:** modeled: `affordable` returns the scope's GObj address and `spend` subtracts a level outside the cases as it is. The address is the allocator model's (`hsd::heap`), which every replay runs with and which `Settings::vs_with` turns on for a match whose item switch can spawn a Super Scope, laid out as a console's VS match from the menus; without the model a Vanilla match stops by name there. No Slippi code fixes it, so the Slippi ruleset keeps the glitch too; without the model (the player's Slippi matches) a fixed address in the heap's range stands in (`sscope::ADDRESS_STAND_IN`): every heap address is a negative word that takes the same branches, so only the ammunition word and the fighter's state word differ, by the address, and melee-bench's `slippi_super_scope_stand_in_matches_the_model` holds everything else equal to the model's run on `sscope-fd` and `sscope-click-fd` ([the oracle](oracle.md), "The Slippi ruleset's corpus run"). A `.slp` records the state word (post-frame "hitstun"), which already differs between two machines' layouts and which Slippi's playback never reads.
- **Fix:** return no level (-1) when none is affordable.
- **Fix impact:** removes the glitch, which players know and use: a hit while charging with one shot left no longer refills the scope, and a charge then fires no click. Replays where it happens would desync.
- **Source:** `crates/melee-sim/src/game/it/kinds/sscope.rs` (`affordable`, `spend`); ssbm-rs transliterates `it_80291D38`, `it_80291DAC` and `it_80291F14` from their machine code for this.

### A Cloaking Device taken while one flashes counts refraction twice

- **Where:** `ftCo_800C88D4` (a fighter turning invisible), `crates/melee-sim/src/game/ft/powerup.rs` (`start_cloak`).
- **Defect:** it starts the cloak's look, which makes the fighter one more user of refraction (`lbRefract_80022BB8`), unless the fighter is already cloaked and not yet flashing toward the end (`x2226_b7`). A second Cloaking Device taken during the flash runs the look again, so the fighter counts as two users, but the cloak's end (`ftCo_800C8A64`, also run when the fighter is KO'd) takes only one away (`lbRefSetUnuse`).
- **Effect:** refraction's user count stays above zero for the rest of the match, so the camera keeps copying the screen and computing refraction's texture matrix every frame; nothing the game reads depends on it.
- **melee-hd:** modeled.
- **Fix:** count the fighter as a user only when it wasn't cloaked (`!x2226_b4`).
- **Fix impact:** none on gameplay; the screen copy stops after such a cloak ends.
- **Source:** `crates/melee-sim/src/game/ft/powerup.rs` (`start_cloak`); `ft_0C88.c`.

### An item's grab takes the first fighter it touches, not the nearest

- **Where:** `it_802701BC` (an item's grab boxes against fighters, the barrel cannon's catch), `crates/melee-sim/src/game/it/coll.rs` (`grab_fighters`).
- **Defect:** it keeps the nearest fighter seen so far (`xD10`, the horizontal distance, starting at the float maximum), but returns as soon as one grabbable hurtbox touches, so the comparison only ever sees the first catch.
- **Effect:** when a barrel cannon's grab box touches two fighters on the same frame, it takes the one earlier in the fighters' list rather than the nearer.
- **melee-hd:** modeled.
- **Fix:** keep looking through every fighter and take the nearest.
- **Fix impact:** changes which fighter is caught in that case; replays where it happens would desync.
- **Source:** `crates/melee-sim/src/game/it/coll.rs:29`.

### A container's record marks the stack for an item that didn't come out

- **Where:** `pl_8003E4A4` (a player's runs of containers giving each kind, from `ftLib_800874CC`), `crates/melee-sim/src/game/pl/bonus.rs` (`count_items_got`).
- **Defect:** `match_item_kind` gives -1 for a kind outside the item log, which passes the signed bound check (`< Pl_ItemLog_Terminate`), so the function marks the stack word before its array of marks. The Party Ball's rain (`it_80289BE8`) hands it -1 for a random item that didn't come out.
- **Effect:** none observable: the marked word is the function's own stack, which nothing reads.
- **melee-hd:** modeled (kinds outside the log are passed over); the Party Ball's record isn't ported and stops.
- **Fix:** test the kind for -1 as well.
- **Fix impact:** none.
- **Source:** `crates/melee-sim/src/game/pl/bonus.rs:218`.

### Unown's new model leaves its bone table naming the old one's joints

- **Where:** `it_80273318` (an item's model swapped, which Unown and its swarm use to take a letter's model), `crates/melee-sim/src/game/it/lib2725.rs` (`set_model`).
- **Defect:** it releases the item's old model (`HSD_GObjObject_80390B0C`) and makes the new one, but leaves the item's bone table (`xBBC_dynamicBoneTable`) as it was, so its entries point at the freed joints.
- **Effect:** none observable in the six Poké Ball matches: nothing reads Unown's bone table after the swap there.
- **melee-hd:** modeled: the table keeps the freed joints' handles, as the original keeps their addresses.
- **Fix:** rebuild the bone table for the new model (`Item_802682F0`).
- **Fix impact:** none unless code reads the table after a swap.
- **Source:** `crates/melee-sim/src/game/it/lib2725.rs:428`.

### Cyndaquil's flame turns an angle nothing reads

- **Where:** `it_802D61C8` and `it_802D6310` (Cyndaquil's flame touching the stage, called by the flame's collision `it_802D6798` in `itmaril.c`), `crates/melee-sim/src/game/it/kinds/hinoarashi.rs` (`touch_normal`, `turn_off_surface`).
- **Defect:** touching a floor, wall or ceiling, the flame turns its heading (`+0x78`) off the surface, but after the flame is made nothing turns that heading back into its velocity, so the turn never changes how it moves.
- **Effect:** none observable: the flames slide on as they were launched.
- **melee-hd:** modeled.
- **Fix:** recompute the velocity from the turned heading, if a bounce was intended.
- **Fix impact:** changes the flames' paths, so replays and Slippi peers would desync.
- **Source:** not recorded beyond the port (`crates/melee-sim/src/game/it/kinds/hinoarashi.rs:296`).

### A far Arwing's laser takes its spawn position from the stack the sound left

- **Where:** `it_802E7654` (a far Arwing's aimed laser on Corneria and Venom, from `grCorneria_801DED50` and `grVenom_80205F30`), `crates/melee-sim/src/game/it/kinds/arwinglaser.rs` (`spawn_aimed`) and `crates/melee-sim/src/audio/driver.rs` (`sfx_sample`).
- **Defect:** the spawn's `SpawnItem` never gets its own position (`pos`), so `Item_80268B18` copies three stack words into the item's collision as its last position and into its ECB's motion (`xB54`). Both callers play the shot's sound just before (`lbAudioAx_800237A8`). In Slippi's playback, the code it places in the sound's start (`HSD_AudioSFXStartParam`, at 0x8038D0B0) leaves in those words the registers it saved: the track (0), the channel (7) and the sound's sample index (0xEDE for Corneria's 0x55734, 0xF47 for Venom's 0x6B6C9), as float bits. Without that code (a session, the console) the start writes none of them, and they hold what the tick's earlier calls left at that depth: a register an animation search spilled (`HSD_ForeachAnim` under `grAnime_801C83D0`, 1 or 0x80405FEC), 0, and a back chain (0x804EE9F0, `mpIsland_8005B334` under `Ground_UpdateMapColl`), in all 42 shots of Event 32's session.
- **Effect:** none observable: the laser's own collision probes from its tip, and only a stomp on a stompable item reads `xB54`; the words are tiny denormals either way.
- **melee-hd:** in Slippi's playback, modeled: the caller passes the sound it played (`corneria::Arwings::far_sound`, each stage's) and the spawn computes its sample from the sound bank's table. Elsewhere the last position is stale (`it::Globals::stale_last_pos`): the comparer and the heap's image leave it out, since the words depend on which earlier calls ran and nothing reads them but the ECB's motion.
- **Fix:** set `pos` to the gun's place, as `prev_pos` is.
- **Fix impact:** none in play (the item's last position and ECB motion only, which nothing reads); the state differs from vanilla in those words.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values); [the oracle](oracle.md#stages) (Corneria and Venom); found with ssbm-rs's `WATCH_ADDR` on `taunt-fox-venom` (tick 696), and on Event 32's session (`m6-event-3/ev32`, field 1994, milestone 6's task 21's fourth round).

### The Octorok's stone spins by a stack word's sign

- **Where:** `it_802E8ADC` (the Octorok's stone's spawn), `crates/melee-sim/src/game/it/kinds/octarockstone.rs` (`spawn`).
- **Defect:** it never sets its `SpawnItem`'s velocity, a stack vector; the spawn copies it into the stone and reads its x's sign for the spin's way (`it_80274658`) before `it_802E89D0` sets all three.
- **Effect:** the spin's way follows what the stack held: in both Octorok oracle matches a heap address the joint lookup before it left, a negative float, for every stone (a zero there makes the spin -0.0 where the original's is 0.0).
- **melee-hd:** a stand-in negative x; all 28 stones of the two matches compare clean.
- **Fix:** set the velocity before the spawn.
- **Fix impact:** not recorded beyond the spin's sign.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values) (the Octorok's stone's paragraph).

### Topi's and the Polar Bear's knockbacks never leave the ground

- **Where:** `it_802E2C80` (Topi's knockback, `itoldottosea.c`) and `it_802E3ED0` (the Polar Bear's, `itwhitebea.c`), `crates/melee-sim/src/game/it/zako.rs` (`knock_back` with `Knock::Free` and `Knock::Fifth`).
- **Defect:** each puts the enemy in the air (`it_802762BC`) before asking the knockback whether it points off the floor (`it_8027B798`), which answers that only for an item on the ground, so the answer is always no and both take the floor's branch: on the ground (`it_802762B0`), and for the Polar Bear a fifth of its sideways speed. The Goomba's, ReDead's and Octorok's knockbacks ask first and take off when the hit points up.
- **Effect:** a hit Topi or Polar Bear short of its health always lands its knockback on the ground, its vertical speed whatever the knockback's angle gave it; the Polar Bear's airborne branch (up at least 0.2, else a fifth of its vertical speed) never runs.
- **melee-hd:** modeled: the shared knockback enters the air first for those two settings (`Knock::Free`, `Knock::Fifth`), so the floor's branch runs as in the original.
- **Fix:** enter the air after `it_8027B798`, in its branch, as the other enemies do.
- **Fix impact:** a hit Topi or Polar Bear would fly up when hit upward.
- **Source:** ssbm-rs's ports (`crates/game/src/tu/melee__it__kinds__itoldottosea.rs`'s `it_802E2C80`, `itwhitebea.rs`'s `it_802E3ED0`), found while folding the enemies' knockbacks into one (docs/refactor.md, task 11's enemies).

### A stage's hurtbox item's spawn flags keep seven bits from the stack

- **Where:** `it_802E6AEC` (a stage's hurtbox item, from `grMaterial_801C8CFC` and `grMaterial_801C8D44`; Peach's Castle's among them), `crates/melee-sim/src/game/it/kinds/yaku.rs` (`spawn`).
- **Defect:** its `SpawnItem` is a stack struct (`r1 + 0x3C` of its 0xB0-byte frame), and it sets the fall flag `x44_flag.b0` by reading the flag byte back (`lbz` at `0x802E6BB8`, `it_802E6AEC + 0xCC`, `r1 + 0x80`), inserting the bit (`rlwimi`, 0x80) and storing it, so the byte's other seven bits keep what that slot held from earlier calls. ssbm-rs's lockstep reports the read once in 900 fields of `stage-peachs-castle` with only `melee/gr/grcastle` ported (`LOCKSTEP_UNINIT`); the slot's value is not recorded.
- **Effect:** none observable: the only reader of the byte is `Item_80268B18`'s placement (`itmaplib.c:233`, `it_80275E98`), which tests `b0` alone, and nothing copies the `SpawnItem` whole.
- **melee-hd:** stand-in: the spawn starts from a cleared `SpawnItem` (`SpawnItem::default()`), so those bits are 0, and the placement's port reads only 0x80 (`crates/melee-sim/src/game/it/maplib.rs`).
- **Fix:** clear the flag byte before setting `b0`.
- **Fix impact:** none.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values); the decompilation's `it_802E6AEC` (`spawn.x44_flag.x0.b0 = arg5 ? 1 : 0`) and its machine code; `itmaplib.c:233`.

### Dr. Mario's pills' spawns keep seven flag bits from the stack

- **Where:** `itDrMarioPill_Spawn`, `itDrMarioPill_Appeal_Spawn` and `itDrMarioPill_802C09C4` (the thrown pill, the taunt's and a results pose's), through the `Item_InitSpawnCommonFields` inline, `crates/melee-sim/src/game/it/kinds/drmariopill.rs` (`spawn_fields`).
- **Defect:** each fills a stack `SpawnItem` and sets its fall flag `x44_flag.b0` by reading the flag byte back, inserting the bit and storing it (`lbz`, `rlwimi r0, rN, 7, 24, 24`, `stb` on `r1 + 0x60`, `0x64` and `0x6C` of their frames, at `0x802C0594`, `0x802C08CC` and `0x802C0A4C`), so the byte's other seven bits keep what that slot held from earlier calls, as the stage's hurtbox item's spawn does (above).
- **Effect:** none observable: the only reader of the byte is `Item_80268B18`'s placement (`itmaplib.c:233`), which tests `b0` alone, and nothing copies the `SpawnItem` whole.
- **melee-hd:** stand-in: the spawns start from a cleared `SpawnItem`, so those bits are 0; the results session `results-sessions/pills` (two pills from `itDrMarioPill_802C09C4`) compares clean.
- **Fix:** clear the flag byte before setting `b0`.
- **Fix impact:** none.
- **Source:** the machine code of the three spawns (the decompilation's build, `itdrmariopill.s`); the decompilation's `Item_InitSpawnCommonFields` (`spawn->x44_flag.b0 = initial_collision`).

### A coin scatter with no coin to make returns its caller's register

- **Where:** `it_802E609C` (making a scatter's coins), `crates/melee-sim/src/game/it/kinds/coin.rs` (`drop_all`).
- **Defect:** with no coin to make it returns a register it never set, and when a coin can't be made it tries again forever.
- **Effect:** none observable: its only caller that uses the result (`it_802E5F8C`) holds the count it passed in that register, so it gets its own count back; no match at hand fails a coin's spawn.
- **melee-hd:** modeled (it returns the count); a coin that can't be made stops instead of looping.
- **Fix:** return the count, and give up when the spawn fails.
- **Fix impact:** none in play.
- **Source:** [the oracle](oracle.md) (the coin matches); `crates/melee-sim/src/game/it/kinds/coin.rs` (`drop_all`).

## Stages and collision

### Final Destination's background compares green twice

- **Where:** `grLast_8021B2E8` (the background's cycle), `crates/melee-sim/src/game/gr/final_destination.rs` (`advance`).
- **Defect:** picking the next background color, it redraws until the color is neither gray nor the current one, but the test against the current color compares green twice and never blue.
- **Effect:** a color that differs from the current one only in blue counts as the same and is drawn again, which takes more random numbers. Slippi 3.19's code saves and restores the seed around this call, and 3.16's never runs the timer, so only vanilla play feels it.
- **melee-hd:** modeled.
- **Fix:** compare blue.
- **Fix impact:** changes the random sequence in vanilla play on Final Destination, so gameplay after it; breaks vanilla replay compatibility (not Slippi's, whose codes keep this off the seed).
- **Source:** `crates/melee-sim/src/game/gr/final_destination.rs:277`; [the oracle](oracle.md) (line 139).

### Final Destination's fog alpha from the stack

- **Where:** `grLast_8021C500` (the fog blend) handing `Ground_801C205C` a color, `crates/melee-sim/src/game/gr/final_destination.rs` and `crates/melee-sim/src/game/gr/ground.rs`.
- **Defect:** the stack color it hands the fog has an alpha it never set: the low byte of whatever the frame's earlier calls left in the slot.
- **Effect:** none observable: nothing reads a fog's alpha.
- **melee-hd:** stale (`Fog::stale_alpha`).
- **Fix:** set the alpha.
- **Fix impact:** none.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values) (line 57).

### Pokémon Stadium's return zeroes a file's header

- **Where:** Pokémon Stadium's return to the default stage, handing `grAnime_801C65B0` a buffer, `crates/melee-sim/src/game/gr/pokemon_stadium.rs`.
- **Defect:** it hands `grAnime_801C65B0` the transformation file's buffer instead of its archive, which zeroes the first words of that file's header.
- **Effect:** not recorded (melee-hd's importer finds such a file through the header copy in the stage's `HSD_Archive`).
- **melee-hd:** not recorded beyond the importer's handling.
- **Fix:** pass the archive.
- **Fix impact:** not recorded.
- **Source:** [engine notes, loaded data the game writes into](engine.md#loaded-data-the-game-writes-into) (line 286).

### Final Destination's swaying piece follows its generator after the generator dies

- **Where:** `grLast_8021ADD0` (the swaying piece's process), `crates/melee-sim/src/game/gr/final_destination.rs` (`proc_sway`).
- **Defect:** the piece keeps its generator (`xE0`) after the generator's life ends, and each tick reads the generator's app-SRT through the freed block.
- **Effect:** none observable in the matches checked: the generator's removal cleared its app-SRT pointer, so the process stops there; had the block gone to a new generator first, the piece would move that generator's particles.
- **melee-hd:** modeled: the freed generator's slot is read as the original reads the block (slots are reused as the original reuses addresses), and a captured state imports the pointer as a freed slot.
- **Fix:** clear `xE0` when the generator's life ends.
- **Fix impact:** none in play.
- **Source:** [engine notes, effects](engine.md#effects); `crates/melee-sim/src/game/gr/final_destination.rs` (`proc_sway`).

### A random pick between two entries draws below one

- **Where:** `Ground_801C5840`, `crates/melee-sim/src/game/gr/ground.rs` (`x6e4_drawn`).
- **Defect:** it picks one of `stage_info.x6E4`'s two entries with `HSD_Randi(1)`, which is always 0, so it always returns the first, and the draw still advances the random seed.
- **Effect:** the second entry is never picked, and each call takes a random number for nothing. Its callers are Icicle Mountain's and the adventure routes' trophy slots (`grZakoGenerator_801CAEB0(Ground_801C5840(), Ground_801C5940())`), so it changes which trophy can come out there and shifts the random sequence after it.
- **melee-hd:** modeled.
- **Fix:** `HSD_Randi(2)`, or drop the draw if only the first entry is meant.
- **Fix impact:** changes the random sequence (and the trophies) wherever it runs, so gameplay after it; breaks replay compatibility on those stages.
- **Source:** `crates/melee-sim/src/game/gr/ground.rs` (`x6e4_drawn`); the decompilation's `ground.c` (`Ground_801C5840`).

### Mushroom Kingdom: a block's item drops its upward speed

- **Where:** `grInishie1_801FBA34` and `grInishie1_801FBCEC` (an item out of a brick block), `crates/melee-sim/src/game/gr/mushroom_kingdom.rs` (`pop_item`, `break_block`).
- **Defect:** each copies the stage's item speed (`grI1_803B8268`, straight up at 5) into the velocity it hands `it_8026F7C8`, but passes 0 for its last argument, which tells `it_8026F7C8` to replace the velocity with a random sideways pop (`HSD_Randf`) and the item's own upward speed (`xCC_item_attr->x18`). The copied speed is computed and dropped; Peach's Castle's blocks pass 1 and keep theirs.
- **Effect:** a ? block's item pops out sideways at random, at its kind's own upward speed, instead of straight up at 5, and the pop takes a random number.
- **melee-hd:** modeled (`drop_random` with no velocity). Until 2026-10-27 melee-hd gave the item the stage's speed and drew nothing: `2026-10-07_23-52-34`'s match on Mushroom Kingdom differed at tick 2767: its block's next wait (`xC6`) took the pop's random number, and the seed fell behind (ssbm-rs's probe of the tick's draws, `$SSBM_RS_LOCAL/research/card-chain/vs-23-52-34-2767.draws.txt`).
- **Fix:** pass 1, if straight up was meant, or drop the copy.
- **Fix impact:** passing 1 changes the items' paths and the random sequence after every block's item, so gameplay; breaks replay compatibility on Mushroom Kingdom.
- **Source:** the decompilation's `grinishie1.c` (`grInishie1_801FBA34`, `grInishie1_801FBCEC`) and `itdrop.c` (`it_8026F7C8`); ssbm-rs's port passes 0 too.

### Rainbow Cruise's planks, blocks and vanishing parts keep fields as the heap held them

- **Where:** `grRCruise_801FF5B4` (the ship's setup: the planks' `Map_Chikuwa` block from `HSD_MemAlloc`), `grRCruise_80200B48` (the planks), `grRCruise_80201410` (the vanishing parts' block) and `grRCruise_80200074` (the falling blocks, in the stage object's `Ground`), `crates/melee-sim/src/game/gr/rainbow_cruise.rs` (`init_ship`, `init_vanish`, `init_blocks`).
- **Defect:** none of them clears its block: a plank's second byte (`pad_01`, whose `b0` is its blink flag) and its fall speed (`x10`), a vanishing part's `x2`, and a falling block's second byte (`x1`, whose `b0` is its blink flag) stay as the heap held them; and `grRCruise_801FF168` sets only the second course copy's `anim_gobj` (`u.scroll`, the copy it follows), so the first copy's, in a `Ground` its creation doesn't clear, stays as the heap held it too.
- **Effect:** none observable: each read of them comes after a write. A plank's `x10` is set to 0 as it starts to fall (state 2 into 3) before the fall reads it, its `b0` cleared as it comes back (state 4 into 5) before the blink toggles it, and its other bits never read; a falling block's `b0` is cleared in state 3, the only way into state 4, which toggles it, and its other bits never read; nothing reads a vanishing part's `x2`, nor the first course copy's `anim_gobj`: its process returns while the copy is frozen (`xC4`'s 0x80), which it is from its setup. In `2026-10-10_12-54-40`'s match on Rainbow Cruise (tick 17809) the planks held the menus' words (`0x80c6b688`, `0x1e0000`), the parts' halfwords and the third block's byte 0xBD, the high byte of a free cell's link the stage select's last free left there.
- **melee-hd:** modeled: a session from power-on takes them from the heap's image (`game::gr::rainbow_cruise`'s `leftover_bytes`, the blocks' through the `Ground` read from it), a replay has them 0, as a fresh heap and Slippi's zeroed `Ground`; the first course copy's `anim_gobj` comes from the image as the `Ground`'s other fields do, and where the image knows no bytes there it's none: `player-sessions/stage-rules` stops at Rainbow Cruise's first tick (6938) on its 0x88888888 (2026-10-29, open).
- **Fix:** clear the blocks (or the fields) in the setups.
- **Fix impact:** none in play.
- **Source:** [engine notes, a session's heap leftovers](engine.md#uninitialized-values); the decompilation's `grrcruise.c`.

### Brinstar Depths: a debugging button steps Kraid's haze's animation

- **Where:** `grKraid_801FE2D0` (the process of Kraid's "copy", map 1: a translucent smoky haze drawn behind him that follows him), `crates/melee-sim/src/game/gr/brinstar_depths.rs` (`proc_copy`).
- **Defect:** a debugging leftover: each time A is pressed on the second controller (the pad library's master status, `HSD_PadMasterStatus[1]`, whoever plays that port), it steps a counter (`grKr_804D6A0C`) through the haze's seven animations, starts that one on the haze and reports it to the debugger (`*** Req Effect Anime`).
- **Effect:** in play, every new press of A on port 2 swaps the haze to the next animation, which visibly changes the haze behind Kraid, or removes it, while he's up; mashing A cycles through all seven during one of his animations. The haze is hidden while Kraid is down, and each of his state changes restarts it on the animation that state sets, though the counter keeps its place. Rendered on 2026-10-17 (ssbm-rs's GX render of the Brinstar Depths recording with the pads it was made with, against its playback, which never presses): the haze differs from 02:25.39 on. The haze's animations draw random numbers, so the presses shift the random sequence, which changes untracked cosmetic effects (hit sparks, the damage digits' shake) for long stretches; gameplay is unchanged. Under Slippi's playback the inputs reach the fighters, not the master statuses, so a replay never reproduces it: the oracle's Brinstar Depths recording parts from ssbm-rs's playback in the random seed on seven frames ([the oracle](oracle.md)).
- **melee-hd:** modeled: it reads the master status as the original does. Under Slippi's rules a step puts the haze off the course a replay's playback takes, and the ticks whose logic draws around the haze's process are noted in the recording's metadata (`live::Haze`, [Slippi's own defects](slippi-bugs.md#playbacks-inputs-never-reach-the-controllers-brinstar-depths-haze)).
- **Fix:** drop the button.
- **Fix impact:** changes the copy's animation and the random sequence wherever port 2 presses A on Brinstar Depths in vanilla play; Slippi replays and online play (whose inputs don't go through the master statuses for this) would match a fixed game better, not worse.
- **Source:** `crates/melee-sim/src/game/gr/brinstar_depths.rs` (`proc_copy`); the decompilation's `grkraid.c`.

### Brinstar Depths: the turn's speed bound stored back into itself

- **Where:** `grKraid_801FE6D8` (a landing swipe turning the rock), `crates/melee-sim/src/game/gr/brinstar_depths.rs` (`swipe_hit`).
- **Defect:** it writes the parameters' lowest turning speed (`map_rot_spd_min`) back into itself, a store into the stage's loaded data that changes nothing.
- **Effect:** none observable.
- **melee-hd:** left out (the value doesn't change).
- **Fix:** drop the store.
- **Fix impact:** none.
- **Source:** the decompilation's `grkraid.c`.


### The airborne collision loop can hang

- **Where:** `mpColl_80046904` (one airborne substep), `crates/melee-sim/src/mp/coll/air.rs` and `crates/melee-sim/src/mp/coll/mod.rs`.
- **Defect:** it repeats its walls, ceiling and floor checks until the squeezes they apply stop changing, which on some geometry never happens.
- **Effect:** the console hangs.
- **melee-hd:** detects an iteration that repeats an earlier one's starting state and halts there (`mpcoll.c: mpColl_80046904 loops forever`); a loop that drifts instead runs as long as the original, with a watchdog in checks only.
- **Fix:** bound the iterations.
- **Fix impact:** where the original would hang, any outcome is new; elsewhere none.
- **Source:** [engine notes, hangs](engine.md#hangs) (line 304); `crates/melee-sim/src/mp/coll/mod.rs:296`.

### The left wall's corner case tests the ceiling again

- **Where:** the airborne wall corrections' corner case (a wall meeting a ceiling at its top with another wall beyond it), left side, `crates/melee-sim/src/mp/coll/walls.rs` (`corner`).
- **Defect:** after finding the line past the ceiling, the left side tests the ceiling line again for being a left wall, not the line past it.
- **Effect:** a plain ceiling never gets this far, so the correction runs for right walls only; what that changes in play is not recorded.
- **melee-hd:** modeled.
- **Fix:** test the line past the ceiling, as the right side does.
- **Fix impact:** changes airborne collision against such corners; breaks replay compatibility where it happens.
- **Source:** `crates/melee-sim/src/mp/coll/walls.rs:528`.

### Floors running right to left take line -1

- **Where:** `mpColl_8004A45C_Floor`, `mpColl_8004A678_Floor` and `mpColl_8004C328_Ceiling`, `crates/melee-sim/src/mp/coll/ground.rs` and `crates/melee-sim/src/mp/coll/ceiling.rs`.
- **Defect:** they take the floor (or ceiling) at the edge an object stops at; a few floors in the data run right to left (on Great Bay, Pokémon Stadium and Big Blue), and such a floor can fail to reach its own end, when the code takes line -1 with the flags and normal its stack held.
- **Effect:** not recorded.
- **melee-hd:** leaves those two fields as they were and counts a stale read (`mp::coll::CollStatics::stale_reads`).
- **Fix:** handle floors in either direction.
- **Fix impact:** not recorded.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values) (line 60).

### The floor walk's wall length starts from a caller's register

- **Where:** `mpLib_80056C54` (walking a distance along the floor), `crates/melee-sim/src/mp/probe.rs` (`walk_floor`).
- **Defect:** it keeps the running wall length in `f27`, which it never sets before the first line, so a walk whose first line is a wall adds to whatever its caller left.
- **Effect:** for the ReDead (`it_802EA804`, deciding whether the floor ahead is level enough to dodge a hit), none in play: under the item's reaction process f27 holds the boot's 0.0 (`hsd::gobj::PROC_F27`), so a walk starting on a wall (the line it last stood on tilted into one, a dynamic line on Brinstar Depths, Great Bay or Poké Floats) stops on that wall as a reset length would. Other callers not recorded.
- **melee-hd:** modeled: the value is an explicit parameter (`stale_f27`); the ReDead's damage callback passes `PROC_F27` (`it::kinds::redead::ground_ahead`), and Donkey Kong's port must supply its own.
- **Fix:** reset the length before the first line.
- **Fix impact:** not recorded.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values) (line 55); `crates/melee-sim/src/mp/probe.rs:97`.

### Green Greens links a broken block's last corner through the wrong neighbour

- **Where:** `grGreens_802150C4` (linking the collision of the blocks around a place that broke), `crates/melee-sim/src/game/gr/green_greens.rs` (`link_corners`).
- **Defect:** of the four diagonal corners, the last (up and right) tests whether the block to the left of the broken place rests where the other three test the block on the corner's own side, then links the corner with the block to the right; at the grid's first place (row 0, column 0) that test reads the 32 bytes before the blocks' array, the heap cell's header.
- **Effect:** the corner's collision is linked to its right-hand neighbour when the left one rests, and left unlinked when only the right one does; what that changes in play is not recorded. The header's first word is a link (an address or null), whose top four bits are never a resting block's 3.
- **melee-hd:** modeled; the read before the array answers "not resting".
- **Fix:** test the block to the right, as the other corners do.
- **Fix impact:** changes Green Greens' block collision where it happens; breaks replay compatibility there.
- **Source:** `crates/melee-sim/src/game/gr/green_greens.rs` (`link_corners`, `status_at`).

### Flat Zone's oil panic frees its slick only when it has none

- **Where:** `grFlatzone_802176BC`, `crates/melee-sim/src/game/gr/flat_zone.rs` (`proc_oil`).
- **Defect:** when the controller starts the oil panic again while the last slick still lasts (state 3), the man's process hides him and means to free the slick's dynamic attribute area, but tests `xCC == NULL` instead of `!= NULL`: it calls `grDynamicAttr_801CA1C0` only with a null area, which returns at once, and otherwise keeps the pointer, which the new pour overwrites.
- **Effect:** the old slick stays slippery until its own timer runs out instead of going when the man comes back. No oracle match restarts the oil panic during its slick.
- **melee-hd:** modeled.
- **Fix:** test `xCC != NULL`.
- **Fix impact:** changes gameplay (the old slick's floor terrain) and breaks replay and Slippi compatibility.
- **Source:** the decompilation's `grflatzone.c` (`grFlatzone_802176BC`); `crates/melee-sim/src/game/gr/flat_zone.rs`, the comment in `proc_oil`.
### Mute City's race order reaches the word before it

- **Where:** `grMuteCity_801F1328` (the race), `crates/melee-sim/src/game/gr/mute_city.rs` (`steer_cars`).
- **Defect:** the insertion sort of the cars' order runs its inner loop down to `j == 0` and compares `arr[j]` with `arr[j - 1]`, so it reads and swaps `grMc_8049F440[-1]`, the last word of Brinstar's bubbles (`grZe_8049F170[19].x20`, a GObj pointer on Brinstar, zero from boot otherwise).
- **Effect:** once a car other than car 0 leads the order and has gone further than the car that word names (car 0 for the zero word), the two swap: the word takes the leader's index and the order holds car 0 twice, so the leader drops out of the race's closeness and pack flags until the word comes back. On a console that played Brinstar earlier in the session the word is a pointer and the sort reads a car far past the table.
- **melee-hd:** modeled: the word is `mute_city::Globals::order_before`, zero at a match's start as after boot; the comparer checks it against the trace on Mute City.
- **Fix:** stop the inner loop at `j >= 1`.
- **Fix impact:** changes the cars' flags, speeds and lanes, so their positions and their hits on fighters; breaks Mute City replays.
- **Source:** the port's `steer_cars` and `Globals::order_before`; ssbm-rs's port (`Handle::add(arr, j - 1)` at `j == 0`).

### Mute City's car generator returns a stale register

- **Where:** `grMuteCity_801F2AB0` (a car's smoke), stored by `grMuteCity_801F1A34`, `crates/melee-sim/src/game/gr/mute_city.rs` (`car_generator`, `Car::generator`).
- **Defect:** the function never returns its generator: r3 holds what its last call left, `Ground_801C0498`'s load of `stage_info.x6B0`, the stage parameters' address (0 when the generator can't be made).
- **Effect:** none observable: the car's `gen` word is only compared with null and cleared, and the parameters always exist, so it is non-null exactly when a generator was made.
- **melee-hd:** modeled: `Car::generator` says whether the word holds the parameters' address, which the comparer checks.
- **Fix:** return the generator.
- **Fix impact:** none.
- **Source:** the port's `car_generator`; the decompilation's remark on `grMuteCity_801F2AB0` ("Retail never sets the return value").

### Big Blue's Falcon Flyer looks for the road from a stack vector it never set

- **Where:** `grBigBlue_801E8D64` (the Falcon Flyer's setup), `crates/melee-sim/src/game/gr/big_blue.rs` (`init_flyer`, `flyer_stale_pos`).
- **Defect:** it searches for the road's height below `pos` (`grBigBlue_801EC58C`) before anything writes `pos`, a vector in its frame (`r1 + 0x3C`), so the search runs from the words the stage's setup left there.
- **Effect:** the Falcon Flyer's starting height, and with it the players' start points, follow those words: where they put the search within 500 above or below the road, the Flyer starts at the road's height there plus its parameter's height; elsewhere at the parameter's height alone. On the console (ssbm-rs's interpreter, probed with `WATCH_ADDR`) the setup's hiding of the flying platforms (`HSD_JObjSetFlagsAll` on map 32's tree, just before map 35 is made) leaves two of its joints' addresses in x and y (the registers its calls four levels down save) and `Ground_GetStageGObj` leaves 0 in z: `0x80EF6860`, `0x80EF6900`, 0 under Slippi's playback of `stage-big-blue`. As floats the addresses are tiny negatives, so the search runs at the origin, where the road lies 0.00005 high, and finds it. ssbm-rs's port mode leaves other words there (its ports save no registers), tiny negatives too, so the Flyer starts at the same height in every run.
- **melee-hd:** modeled: `flyer_stale_pos` gives the two joints' addresses from the allocator model, and without it the playback's, which the search can't tell from any other arena word.
- **Fix:** search from the Flyer's own place.
- **Fix impact:** none where the search lands at the origin, as it always does; a fix that searched elsewhere would change the start's heights, which breaks Big Blue replays.
- **Source:** the port's `flyer_stale_pos`; [engine notes, uninitialized values](engine.md#uninitialized-values); the decompilation's `grBigBlue_801E8D64` (`grBigBlue_801EC58C(&pos, NULL, 500.0f)` with `pos` unset) and `HSD_JObjSetFlagsAll`'s machine code.

### Big Blue's relay platform check reads the flying platforms' object

- **Where:** `grBigBlue_801EAB50` (whether the relay platform is near a point), `crates/melee-sim/src/game/gr/big_blue.rs` (`near_relay`).
- **Defect:** it takes map 32's object (the flying platforms) where the relay platform is map 36, and tests the first byte of its variables for the relay platform's flying state (2): that byte is the top byte of the flying platforms' count of placed platforms, which the Falcon Flyer resets.
- **Effect:** the check never finds the relay platform, so the flying platforms and the Falcon Flyer come in, and the Falcon Flyer keeps its speed, without regard to it (the platforms' height still avoids it through `grBigBlue_801EACE8`, which reads map 36).
- **melee-hd:** modeled: `near_relay` reads the flying platforms' count, as the original does.
- **Fix:** take map 36's object.
- **Fix impact:** changes where platforms and the Falcon Flyer come in and when they stop; breaks Big Blue replays.
- **Source:** the port's `near_relay`; the decompilation's `grBigBlue_801EAB50` (`Ground_GetMapGObj(32)`).

### Big Blue's cars start their engines in their collision slot's sound slot

- **Where:** `grBigBlue_801EE398` cases 5 and 6 (a car brought in from a side), `crates/melee-sim/src/game/gr/big_blue.rs` (`bring_car`).
- **Defect:** the engine sound starts in the stage object's sound slot numbered by the car's collision slot (0 to 29), while the volume and every later volume change go to the slot numbered by the car (0 to 3). The stage object has eight sound slots, so a car in a slot past 7 starts no sound.
- **Effect:** a car brought in may drive silently, or its engine plays in another car's slot while the volume changes go to its own; the first cars, placed by `grBigBlue_801EC6C0`, use their car's slot.
- **melee-hd:** modeled: `bring_car` starts the sound in the collision slot.
- **Fix:** start the sound in the car's slot.
- **Fix impact:** changes the cars' engine sounds only.
- **Source:** the port's `bring_car`; the decompilation's `grBigBlue_801EE398`.

### Big Blue's road marks its previous piece 0xFFFF in a seven-bit field

- **Where:** `grBigBlue_801EB004` (the road's layout), `crates/melee-sim/src/game/gr/big_blue.rs` (`lay_road`).
- **Defect:** it stores 0xFFFF, meaning no piece, into the road's previous piece, a seven-bit field, which keeps 127.
- **Effect:** none observable: nothing reads the previous piece.
- **melee-hd:** modeled: the field holds 127, which the comparer checks.
- **Fix:** a field wide enough, or a value that fits.
- **Fix impact:** none.
- **Source:** the port's `lay_road`; the decompilation's `grBigBlue_801EB004` (`prev_lane = 0xFFFF`).

### Big Blue's platforms, Falcon Flyer and relay platform turn a point behind them and drop it

- **Where:** `grBigBlue_801E6C60` (the flying platforms), `grBigBlue_801E93D8` (the Falcon Flyer), `grBigBlue_801EA05C` (the relay platform), `crates/melee-sim/src/game/gr/big_blue.rs` (`fly_platform`, `proc_flyer`, `proc_relay`).
- **Defect:** each turns a point ahead and a point behind by the road's slope (`lbVector_ApplyEulerRotation`) and adds its place to both, then uses only the point ahead.
- **Effect:** none observable: the point behind is computed and dropped.
- **melee-hd:** modeled (computed and dropped).
- **Fix:** leave it out.
- **Fix impact:** none.
- **Source:** the port's `fly_platform`, `proc_flyer` and `proc_relay`.

### Big Blue's flying platforms keep their items' GObjs, which nothing reads or clears

- **Where:** `grBigBlue_801E8A1C` (a flying platform's item), `grBigBlue_801E6C60` (its placing), `crates/melee-sim/src/game/gr/big_blue.rs` (`platform_item`, `place_platform`).
- **Defect:** the platform stores the item `it_8026BE84` made in its `x50` (an `Item_GObj*` as an integer), which no code reads; it's cleared only when the platform is placed again, so once the item is picked up, used up or gone it holds a freed GObj's address, which a later object may take.
- **Effect:** none observable: nothing reads `x50`.
- **melee-hd:** modeled: `x50` holds the item's handle, which the comparer pairs with the original's address.
- **Fix:** leave the field out, or clear it when the item goes.
- **Fix impact:** none.
- **Source:** the port's `platform_item`; the decompilation's `grBigBlue_801E8A1C` (`data[idx].x50 = (s32) it_8026BE84(&spawn)`) and `grBigBlue_801E6C60` (`data[i].x50 = 0`), the only other writes, and no read.

### A collision's setup leaves two flag bytes' bits as the heap held them

- **Where:** `mpColl_80041EE4` (a collision's setup), `crates/melee-sim/src/mp/coll/mod.rs` (`X34Flags`, `X35Flags`).
- **Defect:** it clears `x34`'s other bits but leaves `b5` (a substep met something that ends the move) and `x35`'s low seven bits as the block held them.
- **Effect:** none observable: only `mpColl_80043754`'s substep loop reads `b5`, after clearing it, and no code reads `x35`'s low bits (it uses only the top one). On Corneria's oracle match a link of Sheik's chain new from the heap held `b5` set and 0x7F in `x35` (tick 11950).
- **melee-hd:** stale: `b5` is kept but not compared, and `x35` is modeled as its top bit alone, both spliced in by `tools/structgen`.
- **Fix:** clear both bytes.
- **Fix impact:** none in play.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values).

### The Star Fox team's window writes into its freed text

- **Where:** `smashTaunt_801E24AC` (the talk window's render callback, Corneria and Venom), `crates/melee-sim/src/game/gr/corneria.rs` (`window_render`).
- **Defect:** once a line closes its font (`HSD_SisLib_803A5F50`), which frees the line's text, the window keeps its pointer and writes the text's `hidden` byte into the freed block every display pass until the window goes.
- **Effect:** none observable: the next text made in that block (the next line's) writes the byte before anything reads it.
- **melee-hd:** the write to a freed text is skipped.
- **Fix:** clear the window's text pointer when the font closes.
- **Fix impact:** none in play.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values).

### Venom's Great Fox can't hide its joints

- **Where:** `grVenom_8020454C` (the Great Fox's process), `crates/melee-sim/src/game/gr/venom.rs` (`proc_ship`).
- **Defect:** each of its seven joints is to show while its depth lies between -60,000 and 1,000, but the test hides it only when its depth is neither below 1,000 nor above -60,000, which no number is: the two bounds are joined the wrong way.
- **Effect:** the joints always show (a NaN depth alone would hide one).
- **melee-hd:** modeled, NaN included.
- **Fix:** hide a joint past either bound.
- **Fix impact:** would change what Venom draws in the distance; no gameplay.
- **Source:** `crates/melee-sim/src/game/gr/venom.rs` (`proc_ship`).

### Princess Peach's Castle: a Bullet Bill keeps pointing at its freed blaster

- **Where:** `grCastle_801CE578` (a Bullet Bill's process), `crates/melee-sim/src/game/gr/peachs_castle.rs` (`proc_bill`).
- **Defect:** when the Bullet Bill's flight ends it destroys its blaster (`Ground_801C4A08(gp->u.castle11.xCC)`) but leaves `xCC` holding the freed GObj's address, and every later tick reads it, comparing it with null to decide whether a blaster is still due.
- **Effect:** none observable: the dangling pointer is only compared with null, never followed, and being non-null it keeps the blaster from coming back, as a cleared field with a done flag would; the Bullet Bill goes once it has lingered.
- **melee-hd:** modeled: the Bullet Bill keeps the freed blaster's handle, and the comparer pairs it by the freed slot.
- **Fix:** clear `xCC` after destroying the blaster (the flight's done flag already keeps it from being made again).
- **Fix impact:** none in play.
- **Source:** `crates/melee-sim/src/game/gr/peachs_castle.rs` (`proc_bill`, "The blaster goes, but the Bullet Bill keeps pointing at it").

### Brinstar's bubbles' timer starts from the heap

- **Where:** `grZebes_801D881C` (the stage's process) and its setup (`grZebes_801D8644`, which writes `grZebes_GroundVars5`'s other fields), `crates/melee-sim/src/game/gr/brinstar.rs`.
- **Defect:** the setup never writes the timer (`*(s16*) &xF8`), which the process counts down from the first tick, calling `grZebes_801DAA08` and drawing `HSD_Randf` for the next period once it passes zero; the first period is whatever the stage object's block held.
- **Effect:** on a console the first bubbles' time, and every random draw after it, depend on the heap's history: the main menu's attract match on Brinstar starts the timer from 2093 (the menus' bytes), where a fresh heap's 0 (and Slippi's zeroed block) draws on the match's second tick.
- **melee-hd:** modeled: a session from power-on starts it from the heap's image (`game::leftovers`, the `Ground` read from it: 2093 in the main menu's attract match, as the console's), a replay from 0, as Slippi's playback does.
- **Fix:** set the timer in the setup.
- **Fix impact:** changes Brinstar's random draws in every match; replays (whose blocks are zeroed) keep theirs only if the fix sets 0.
- **Source:** [engine notes, a session's heap leftovers](engine.md#uninitialized-values).

### Fountain of Dreams' star keeps its alpha flag as the heap held it

- **Where:** `Ground_801C1A20` (a stage object from a joint), called only by `grIzumi_801CCB18` (the star, `GrdIzumiStar_TopN_joint`), `crates/melee-sim/src/game/gr/setup.rs` (`stage_gobj_from_joint`).
- **Defect:** unlike `Ground_GetStageGObj`'s objects, it leaves `x10_flags`' `b6` and `b7` as the block held them (`b4` the overlay's reset writes).
- **Effect:** on a console, when the leftover `b6` is set, the star's materials blend with the alpha constant in `xC0`, also the heap's (`fn_801C8EF8`'s TEV setup); `b7` only Princess Peach's Castle reads.
- **melee-hd:** modeled: a session from power-on takes the bits from the heap's image (the `Ground` read from it), a replay has them clear, as Slippi's zeroed block.
- **Fix:** clear `b6` and `b7` as the other creation does.
- **Fix impact:** changes the star's look only where the heap left the bit set.
- **Source:** [engine notes, a session's heap leftovers](engine.md#uninitialized-values).

### A collision joint's stamp starts as the heap held it

- **Where:** `Ground_UpdateMapColl` (`Ground_804D6954`, the update counter), `crates/melee-sim/src/game/gr/ground.rs`.
- **Defect:** the stage's collision load leaves each joint's stamp (`CollJoint::xC`) unwritten, and the update skips a joint whose stamp already equals the counter it just raised.
- **Effect:** a leftover equal to the counter skips that joint's collision update once; not recorded in play.
- **melee-hd:** modeled: a session from power-on takes the stamps from the heap's image (`mp`'s load, `game::leftovers::bytes`), a replay at 0, as a fresh heap. Under the Slippi ruleset, past a live match's handback the main heap holds the console's match's bytes, which melee-hd doesn't model (the live match's heap is playback's): the image forgets them and a stamp there reads as zero, so a stage set up after a live match can part from the console's in a joint whose leftover stamp equals the counter (about one in 65,536 per joint). Accepted as documented, no tripwire (Sarah, 2026-11-18: "just document and skip i think. very rare and probably imperceptible anyway"). The counter itself carries on from match to match as the console's does, live matches included (`live::Counters`); Slippi's playback starts it fresh ([Slippi's defects](slippi-bugs.md#playback-starts-the-counters-no-scene-resets-fresh)).
- **Fix:** clear the stamps at the load.
- **Fix impact:** none unless a leftover matched.
- **Source:** [engine notes, a session's heap leftovers](engine.md#uninitialized-values).

### The race's added lights read their falloff past a lone float

- **Where:** `grPushOn_80218ED4` and `grPushOn_80218FC0` (`grpushon.c`), loading `grPushOn_803E7B74` and `grPushOn_803E7B90` through `HSD_LObjLoadDesc` (`LObjLoad`'s point case); in melee-hd `gr::race_to_the_finish::add_light` (`FOLLOWER`, `SECOND`) and `hsd::lobj::load_static_point`.
- **Defect:** each descriptor is a point light (flags 6 and 0xA) whose parameters point at one float, 16 (`grPushOn_804D4934`, `grPushOn_804D4948`, a value a shininess would take), but `LObjLoad` reads a point light's parameters as an `HSD_LightPointDesc` there: the float as the reference brightness, then the next two words of the small data as the reference distance and the distance function. Those words are the assertion strings that follow: the hidden follower gets the distance 0x6C6F626A (`"lobj"`, about 1.2e27) and the function 0x2E680000 (`".h"`), the specular light the distance 0 and the function 0x6A6F626A (`"jobj"`).
- **Effect:** none observable: `GXInitLightDistAttn` turns distance attenuation off for a reference brightness of 1 or more, so both lights have none whatever the other two words hold, and the follower is never shown ([Unsure](#unsure)). The specular light keeps its allocation's shininess.
- **melee-hd:** modeled: the two lights load the words the original reads (`AddedLight`), and the session comparer checks each light's parameters.
- **Fix:** give each descriptor an `HSD_LightPointDesc` (or set its `attnflags` with raw coefficients), and the shininess where it was meant.
- **Fix impact:** none on gameplay; the race's lighting could change with a real falloff.
- **Source:** `grpushon.c:180` and `:516` (the descriptors), `lobj.c:961` (`LObjLoad`'s point case), the executable's small data at 0x804D4930 to 0x804D4950; `crates/melee-sim/src/game/gr/race_to_the_finish.rs` (`AddedLight`).

### The Underground Maze's added lights read their falloff past a lone float

- **Where:** `grShrineRoute_8020AB58` and `grShrineRoute_8020AC44` (`grshrineroute.c`), loading `lobj0` and `lobj1` through `HSD_LObjLoadDesc` (`LObjLoad`'s point case); in melee-hd the race's shared `gr::race_to_the_finish::add_light` (the maze's `underground_maze::FOLLOWER` and `SECOND`, its `LIGHTS`) and `hsd::lobj::load_static_point`.
- **Defect:** the race's ([above](#the-races-added-lights-read-their-falloff-past-a-lone-float)), in the maze's own copy: each descriptor is a point light (flags 6 and 0xA) whose parameters point at one float, 16 (`lobj0_shininess` at 0x804D4824, `lobj1_shininess` at 0x804D4838), which `LObjLoad` reads as an `HSD_LightPointDesc`: the float as the reference brightness, then the next two words of the small data as the reference distance and the distance function. The hidden follower gets the distance 0x6C6F626A (`"lobj"`, from the assertion string `"lobj.h"`) and the function 0x2E680000 (`".h"`), the specular light the distance 0 (the padding before `"gobj"`) and the function 0x676F626A (`"gobj"`).
- **Effect:** none observable, as the race's: `GXInitLightDistAttn` turns distance attenuation off for a reference brightness of 1 or more, so both lights have none whatever the other two words hold, and the follower is never shown. The specular light keeps its allocation's shininess.
- **melee-hd:** modeled: the two lights load the words the original reads (`AddedLight`), and the session comparer checks each light's parameters (`m6-oracle/meikyu` and the maze's sessions, [the oracle](oracle.md#sessions)).
- **Fix:** give each descriptor an `HSD_LightPointDesc` (or set its `attnflags` with raw coefficients), and the shininess where it was meant.
- **Fix impact:** none on gameplay; the maze's lighting could change with a real falloff.
- **Source:** `grshrineroute.c:1344` to `:1408` (the descriptors and their loads), `lobj.c:961` (`LObjLoad`'s point case), the executable's small data at 0x804D4824 to 0x804D4844; `crates/melee-sim/src/game/gr/underground_maze.rs` (`FOLLOWER`, `SECOND`; their type is the race's `race_to_the_finish::AddedLight`).

### Icicle Mountain: the adventure's climb's end tests a result its braking skips

- **Where:** `stageGObj10_GObjProc` (`gricemt.c`, the adventure's Icicle Mountain's climb, map 10), `crates/melee-sim/src/game/gr/icicle_mountain.rs` (`proc_climb10`).
- **Defect:** the climb's end is tested as `var_r30 != 0 && x1A == xA6`, where `var_r30` is the speed step's answer (`grIceMt_801FA364`, whether no speed change is under way); the process takes the step only while climbing, so once the fields' list has run out (`x14_b2`, braking) the test reads a variable its C never set: the machine code compares r30 as the process loop left it (ssbm-rs transliterates the function for it).
- **Effect:** none observed. The braking takes no speed step, so the speeds' cursor (`x1A`) stops where it was; r30 decides only when that cursor is at `xA6` with the end not yet reached, which needs the fields to run out within the last speed's change (the 60 ticks after the speeds' list's eleventh entry, about 2,900 ticks into the climb, with all 13 fields after the first two passed). Otherwise the test fails whatever r30 holds, and a climb that runs out of fields before its last speed never ends.
- **melee-hd:** modeled where the result doesn't depend on r30; stops (a stale read, named) where it would.
- **Fix:** start `var_r30` at 0, or test the end only while climbing.
- **Fix impact:** none on gameplay unless the fields run out in that window; then the arena's start would be decided.
- **Source:** `gricemt.c:796` (`stageGObj10_GObjProc`); ssbm-rs's `melee__gr__gricemt.rs` (`asm_stageGObj10_GObjProc`, the `unset_read` at `0x801F7CEC`, `cmpwi r30, 0x0`).

### Peach's Castle: wind turn step and gust flag carry over between matches

- **Where:** `grCastle_801CD37C` (`grcastle.c`), statics `grCs_804D45E0` (`step`, 1° wind turn per tick, initial `0.017_453_292`) and `grCs_804D45E4` (`gusts`, gust flag, initial `1`); `crates/melee-sim/src/game/gr/peachs_castle.rs` (`on_init`).
- **Defect:** stage initialization never resets the two static wind variables, so a later match on Peach's Castle begins with whatever turn step and gust flag the previous Peach's Castle match left behind.
- **Effect:** subsequent matches on Peach's Castle start at an arbitrary wind turn direction and gust state instead of their fresh-boot values.
- **melee-hd:** modeled: Vanilla and Slippi pre-3.20 preserve the carried-over statics; Slippi 3.20's `Reset Castle Wind` code (`0x801CD37C`) restores the 1° turn step (`0.017_453_292`) and gust flag (`1`) to their initial values in `on_init`.
- **Fix:** restore both wind statics to their initial values when Peach's Castle initializes.
- **Fix impact:** makes Peach's Castle wind deterministic across matches; breaks compatibility with non-3.20 multi-match sessions and replays.
- **Source:** Slippi 3.20 `Reset Castle Wind` (`0x801CD37C`); `crates/melee-sim/src/game/gr/peachs_castle.rs` (`Globals::default`, `on_init`).

### Kongo Jungle: log bridge plank speeds carry over between matches

- **Where:** `grKongo_801D69B0` (`grkongo.c`), 15-entry plank table `grKg_803E188C` (each plank's speed word at `+0x10`); `crates/melee-sim/src/game/gr/kongo_jungle.rs` (`init_bridge`).
- **Defect:** bridge initialization leaves the static log-bridge plank speed fields untouched, so a subsequent match on Kongo Jungle inherits the previous match's plank velocities instead of starting at rest.
- **Effect:** the rotating log bridge on Kongo Jungle starts with leftover angular velocity from the prior match.
- **melee-hd:** modeled: Vanilla and Slippi pre-3.20 preserve the carried-over speeds; Slippi 3.20's `Reset Kongo Log Bridge` code (`0x801D69B0`) zeroes all 15 planks' speeds (`p.speed = 0.0`) in `init_bridge`.
- **Fix:** zero all 15 planks' speeds in `grKongo_801D69B0`.
- **Fix impact:** makes Kongo Jungle's bridge deterministic across matches; breaks compatibility with non-3.20 multi-match sessions and replays.
- **Source:** Slippi 3.20 `Reset Kongo Log Bridge` (`0x801D69B0`); `crates/melee-sim/src/game/gr/kongo_jungle.rs` (`PLANKS`, `init_bridge`).

## Camera

### Brinstar's bubbles play their sound through the stage's object as if it were its `Ground`

- **Where:** `grZebes_801DB088` (a bubble's tick), which `grZebes_801DB3CC` calls with the stage's GObj where `Ground_801C5440` wants the stage object's `Ground`, `crates/melee-sim/src/game/gr/brinstar.rs` (`pop_sound`).
- **Defect:** a bubble falling apart plays its sound in "slot 0" of what it takes for the stage object's sounds, which is the GObj's word at 0x20: the high half of its GX link mask (`gxlink_prios`). The old word is stopped as a sound handle unless it's -1, and the new sound's handle is written there.
- **Effect:** a non-camera object's link mask is read by nothing, so the slot works as one, with one exception: the word starts at 0, not -1, so the first bubble to fall apart stops whatever sound holds handle 0. What that cuts off in play isn't recorded.
- **melee-hd:** modeled: the handle lives in the stage GObj's mask's high half.
- **Fix:** pass the stage object's `Ground`.
- **Fix impact:** changes which sound the first falling bubble stops; nothing else.
- **Source:** `crates/melee-sim/src/game/gr/brinstar.rs` (`pop_sound`, `tick_bubble`); the decompilation's `grzebes.c`.

### The cutscene camera's orbit reads unwritten stack slots

- **Where:** `Camera_8002E234` (the cutscene camera's orbiting eye), from `Camera_8002E490` (its frame) and `Camera_8002EF14` (its jump); `crates/melee-sim/src/game/camera.rs` (`script_eye_step`, `orbit_leftover`).
- **Defect:** it eases only the parts of the orbit its script set (`x35C`'s bits 0x80 distance, 0x40 pitch, 0x20 yaw) and reads the others from its stack words `sp+0x8`, `sp+0x10` and `sp+0xC`, which nothing in it writes. Master Hand's entrance sets orbits that way (a distance and yaw without a pitch, then a yaw alone before a jump); Crazy Hand's does too.
- **Effect:** the words hold what earlier calls at the same stack depth left in the tick. ssbm-rs's probe of the entrance (`research/m6-master-hand`, `m6-oracle/mh-fd`): on the frame's path the pitch reads a back chain, `804EEA78` (`HSD_JObjReqAnimByFlags`'s) or `804EEA70` (`ftBossLib_GetFighterGObj`'s, once the interest follows Master Hand's waist through `ftMh_MS_343_80151428`), tiny negative denormals as angles; on the jump's path the pitch reads 2 (the collision's register save, `mpColl_80046904`) or `804EE988`, and an unset distance reads `0x43300000` (176.0, `mpColl_8004ACE4`'s integer conversion), so the eye jumps to 176 units away for a frame. With Master Hand alone in the match's first tick (a human Master Hand in a Multi-Man match, [the name entry glitch](#the-character-selects-back-and-name-entry-on-one-tick-play-master-hand); `research/m6-multiman-mh-camera`, `m6-multiman/mh-15min`), no other fighter's collision runs after his animation, and the first jump's pitch reads `0x43300000` from `HSD_FObjInterpretAnim` (176 radians): the entrance's camera starts on the far side of the stage. On that session's frame path the console's run reads 0 (`MTXPerspective`'s) and then `80CA3720` in ticks 1028 to 1148 where ssbm-rs's `--port all` trace reads `803DAF74` (its ported `JObjAnimAll`'s); every one of those is zero or a denormal, and the eye's place is the same for each. The eye's place reaches the fighters' offscreen flags and screen positions and the lights' view vectors.
- **melee-hd:** modeled for the writers the probes found, by caller, by whether the interest's callback ran, and for the jump's first pitch by whether another fighter stands in the match (`orbit_leftover`, `JumpBefore`); any other unset part stops by name. The frame path's pitch keeps the debug VS session's values (`804EEA78`, `804EEA70`), which give the same eye as the Multi-Man session's.
- **Fix:** keep the parts the script didn't set from the camera's current orbit.
- **Fix impact:** the cutscene camera and what reads its place (the offscreen flags); no replay reaches a cutscene camera.
- **Source:** ssbm-rs's `local/research/m6-master-hand/README.md` and `local/research/m6-multiman-mh-camera/README.md`; `crates/melee-sim/src/game/camera.rs` (`orbit_leftover`).

### The background color's alpha is unset

- **Where:** `Camera_GetBackgroundColor`, `crates/melee-sim/src/game/camera.rs` (`background_color`).
- **Defect:** it returns red, green and blue and leaves alpha unset.
- **Effect:** the Star Fox cutscene keeps the whole color as its erase color (`erase_colors_vi0601`), alpha included: a stack byte, 48 in `m6-oracle/cutscene`. It never reaches the screen: the erase (`HSD_EraseRect`, color and depth on, alpha update off, a logic-op copy) writes no alpha.
- **melee-hd:** returns the three channels; the cutscene's alpha is 0, and the comparer leaves it out with that proof ([engine notes](engine.md#uninitialized-values)).
- **Fix:** set the alpha.
- **Fix impact:** none.
- **Source:** `crates/melee-sim/src/game/camera.rs:1453`; `tools/leaf-check/tests/leaf/camera.rs:1322`.

### The trophy fall's second cut's camera ends on clipping planes it never set

- **Where:** `fn_801A7A8C` (`gm_1A7A.c`) over `GmRegEnd`'s `cut2CanimScene` camera animation, through `HSD_CObjAnim` and `FObjUpdateAnim`; `crates/melee-sim/src/hsd/cobj.rs` (`update`, `CObj::stale_planes`).
- **Defect:** the animation's near and far channels end right after their first key, so at the camera's last frame `FObjUpdateAnim` hands `CObjUpdateFunc` whatever its stack holds (a RAM address) for both planes.
- **Effect:** none observable: the same process frees the camera at that frame, before anything draws through it.
- **melee-hd:** stale: the planes take an address's value and are marked (`stale_planes`); a stale read is counted only if the camera draws with them, and the heap's image leaves their words unknown.
- **Fix:** end the channels with a second key.
- **Fix impact:** none.
- **Source:** `crates/melee-sim/src/hsd/cobj.rs`; `m6-oracle/ending-test`'s tick 1599.

### A pause moves the camera, which the logic reads

- **Where:** the pause camera (`Camera_SetUpPauseCamera`, `Camera_8002CDDC`) and the match's camera after it (`Ground_EnableMatchCamera`, `Camera_8002B3D4`), read from the logic by `grCorneria_801E08CC`, `grMuteCity_801F1A34`, `it_8027BA54`, `itHassam_802CE400`, `it_802CE8D0`, `grStadium_801D32D0`, `fn_8003B044` (through `Camera_80030E10`), `Camera_RequestQuake` and the view edges' readers (`Camera_800307D0`); `crates/melee-sim/src/game/camera.rs` and the readers [the engine notes](engine.md#the-cameras-readers-after-a-pause) list.
- **Defect:** the pause turns and zooms the game camera, and its end hands the standard camera back the transform the pause left, to ease back from, never the match's camera as it stood; where the pause camera frames as the standard camera (its player off the camera bounds or not framed), each paused tick also counts the quakes down and adds to the camera bounds' width average. The logic reads that state.
- **Effect:** a pause changes later play: the city part Corneria's Great Fox tests before its random draw and the stage's colors, Mute City's wrecks' smoke, the velocities of enemies and Scizor flung toward the screen, the Unown's swarms' direction, the Stadium close-up's origin, the movement bonuses 0x69 and 0x6C, and whether the looping quake's model is freed and made again, all as had the match not paused, but for the camera. The camera never returns exactly (the interest's depth and the field of view stay a few ulps off to the match's end), so any later read can differ.
- **melee-hd:** modeled. Under Slippi's rules, whose playback never pauses, each such read after a pause is counted into the recording's `playbackNote`, or made both ways for the width average and the quakes (design call 9 of [the Slippi ruleset](slippi-ruleset.md), `live::DisplayPhase`; [Slippi's defects](slippi-bugs.md#a-paused-matchs-recording)).
- **Fix:** keep the match's camera through the pause (its transform, quakes and average) and restore it at the pause's end.
- **Fix impact:** changes play after a pause on those stages and with those items; Slippi's recordings of paused matches would then play back as played.
- **Source:** [engine notes, the camera's readers after a pause](engine.md#the-cameras-readers-after-a-pause); `melee-player`'s `a_paused_live_match_notes_its_view_reads` (the camera after a pause, Onett).

## HUD and audio

### The staff roll's sound cues run out of order

- **Where:** `fn_801AB200` (`gmstaffroll.c`) over its sound cues (`gm_803DBFD8_extra.sfx_cues`); `crates/melee-sim/src/game/gm/endings/staff_roll.rs` (`CUES`, `Running::staff_roll_main`).
- **Defect:** the table is meant to be in tick order, but its 24th cue (tick 2000, sound 500004) comes after the 23rd (tick 2350), and the roll plays only the next cue, once a tick, once its tick has come. So the 2000 cue waits for the 2350 one and plays the tick after it; at Start's six times speed each cue whose tick a tick passed plays one tick after the last.
- **Effect:** observable: one of the roll's sounds plays at its tick 2351 instead of 2000 (and late under Start's speed).
- **melee-hd:** modeled: the table and the one-a-tick test as the original's.
- **Fix:** sort the table, or play every cue that has come each tick.
- **Fix impact:** presentation (when one sound plays); gameplay none.
- **Source:** `crates/melee-sim/src/game/gm/endings/staff_roll.rs`; `m6-endings-3/staffroll-play`, `m6-oracle/staffroll`.

### An announcement tests its first line twice

- **Where:** `ifStatus_802F6EA4` (showing an announcement, kind 8), `crates/melee-sim/src/game/hud/announce.rs` (`announce`).
- **Defect:** before playing the second announcer line it tests the first line's id again, not the second's.
- **Effect:** the second line plays whenever the first does, and never when the first is absent; audio only.
- **melee-hd:** modeled.
- **Fix:** test the second line's id.
- **Fix impact:** audio, and the voices sounds take, which are state; not recorded further.
- **Source:** `crates/melee-sim/src/game/hud/announce.rs:62`.

### The damage displays' reset depends on a caller's register

- **Where:** `ifStatus_802F66A4` (taking the damage models from `IfAll.dat`), `crates/melee-sim/src/game/hud/status.rs` (`load_damage_models`).
- **Defect:** it clears the displays only when its caller's `r30` isn't zero.
- **Effect:** none observable: its one caller, `ifAll_802F390C`, holds the scene's light description there.
- **melee-hd:** clears them.
- **Fix:** clear unconditionally.
- **Fix impact:** none.
- **Source:** `crates/melee-sim/src/game/hud/status.rs:620`.

### A second KO mark reads the display before the first

- **Where:** `fn_802F770C` (the KO marks' render callback), `crates/melee-sim/src/game/hud/announce.rs` (`ko_mark_render`).
- **Defect:** it finds the mark's slot by searching the slots' first marks only (the inline `GetSlot`), so for a slot's second mark the search fails and returns -1, and the callback tests `ifStatus_HudInfo.players[-1].flags.hide_all_digits`, 0x64 bytes before the displays: the padding after `ifAll_804A0FD8` in `.bss`, which nothing writes.
- **Effect:** the second mark is always drawn, even when its slot's display hides its digits; presentation only.
- **melee-hd:** modeled: a mark on no slot's first is drawn.
- **Fix:** search the second marks too (or keep the slot on the mark).
- **Fix impact:** presentation only; no gameplay, replay or Slippi compatibility change.
- **Source:** `crates/melee-sim/src/game/hud/announce.rs:443`; the Pokémon Stadium items-shoot match ([the oracle](oracle.md#shooting-and-thrown-items)).

### The music stream's clock reads past its boxes once a song has ended

- **Where:** `HSD_SynthPStreamMasterClockCallback`, `crates/melee-sim/src/audio/stream.rs` (`stream_frame`, `hako_or_past`).
- **Defect:** each audio frame the clock works out which of the stream's three boxes (`pstHakoHeader`) the playing voice is in from its current address. Once a song that doesn't loop has played its last box, its voice stops in the silence after it (`HSD_Synth_804D7784`), whose address lies before the stream's buffer, so the box comes out about 0x7FA0 and the clock reads that "box's" header 0xFF400 bytes past the three, in the heap, and sets the stopped voice's end address from it (`AXSetVoiceEndAddr`).
- **Effect:** none audible: the voice is stopped, and the next sound that takes it sets its whole address block. The special messages' songs (0x43 to 0x45) end this way; so does any song that doesn't loop.
- **melee-hd:** modeled: the header is read from the heap's image ([the engine notes](engine.md#uninitialized-values)); a session stops where the image doesn't know those bytes, and outside a session (no image) so does the run.
- **Fix:** stop the clock's work when the voice has stopped, or bound the box.
- **Fix impact:** none audible; the stopped voice's end address changes.
- **Source:** `synth.c`'s `HSD_SynthPStreamMasterClockCallback`; the Data session `prize`'s tick 560, and the results' fanfares (`rules-match`'s results screen, tick 8208).

### The characters-left tally copies 130 bytes from lists of 28

- **Where:** `fn_802FAC34` (`ifstock.c`, the tally of the characters a challenger's record or All-Star's rest area lists), `crates/melee-sim/src/game/hud/stock.rs` (`stock_tally_proc_2`).
- **Defect:** the first frame copies 130 bytes from each of `lbl_8046B668`'s two 28-byte arrays (`gm_8016A97C`'s and `gm_8016A98C()->arr1`) into `ifStock_804A1ACC.x83` and `x1`, so the copies read past the list's 0x38 bytes into the VS scene's `controller` at `0x8046B6A0` (its state's first 0x66 bytes: the pause and end flags, the timers, the first fighters' slots); the icons are made only up to the lists' -2, and the per-frame placement (`fn_802FA8C0`) stops at the first missing icon, so the bytes copied past the end are never read.
- **Effect:** none observable; the tally's arrays hold the scene's rules' bytes past the list.
- **melee-hd:** modeled: the copies read the memory from `lbl_8046B668` on as the console holds it, the list and then the VS scene's state's first 0x66 bytes laid out big-endian from the state's fields, its padding zero as the `.bss` starts (`Game::left_list_memory`), so the tally's arrays hold the console's bytes and the comparer compares them whole; All-Star's rest area reaches it (`m6-1p-setups/as-win`, tick 8969 on).
- **Fix:** copy up to the arrays' size.
- **Fix impact:** none in play.
- **Source:** `ifstock.c` `fn_802FAC34`.

## Engine and HSD

### The expression argument buffer outlives its heap

- **Where:** `expEvaluate` (`sysdolphin/baselib/robj.c`), `crates/melee-sim/src/hsd/robj.rs` (`evaluate`).
- **Defect:** the first expression evaluated allocates the static `arg_buf` (100 floats) from the current heap, and nothing ever clears the pointer. Each scene makes its heap anew, so after a scene change the buffer points into the new scene's heap, at whatever that has put there, and every expression's arguments are written over it.
- **Effect:** not recorded: under Slippi's playback nothing evaluates an expression before the match, so the buffer comes from the match's own heap (in the items-on replays, a Fire Flower's model runs the first expression).
- **melee-hd:** modeled within the match (`RObjs::arg_buf`, the allocation replayed); a match after scenes that evaluated an expression would find the buffer already allocated in the original, which melee-hd doesn't model (it allocates one).
- **Fix:** clear `arg_buf` when the heap is made anew, or take it from a heap that lasts.
- **Fix impact:** none where the buffer comes from the match's heap; elsewhere it changes the heap's layout, and addresses reach gameplay in a few places ([engine notes](engine.md#uninitialized-values)).
- **Source:** [engine notes, the allocators](engine.md#the-allocators).

### An FObj channel hands over a stack word

- **Where:** `FObjUpdateAnim`, `crates/melee-sim/src/hsd/fobj.rs` (`Value::Stale`).
- **Defect:** a channel whose data ends right after its first key reaches a state with no case for its interpolation, and the code hands its update function whatever its stack holds where the value would go.
- **Effect:** none observable so far: probed over every VS stage and a Final Destination replay, the word was always a RAM address (a tiny negative float), and every channel was a joint's branch visibility, which an address hides.
- **melee-hd:** update functions resolve what any address gives where that doesn't depend on which address, and count the rest as stale reads.
- **Fix:** hold the first key's value.
- **Fix impact:** none where an address hides the branch, as in every case seen.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values) (line 51); `crates/melee-sim/src/hsd/fobj.rs:28`.

### Dynamic bones write a stack word into a joint's w

- **Where:** `lb_8001044C` (a dynamic bone chain's swing), `crates/melee-sim/src/lb/dynamics.rs`.
- **Defect:** it writes a joint's rotation from a stack `Quaternion` whose x, y and z come from `HSD_QuatLib_8037EB28` and whose w it never sets, so the joint's `rotate.w` becomes a stack word (usually 0, sometimes an address, 0x43300000 or a float).
- **Effect:** none observable: the joint isn't a quaternion joint, so nothing reads that w.
- **melee-hd:** stale (`JObj::stale_w`); a quaternion read of it, or a dynamics link taking such a joint's rotation (`lb_8000FD48`), counts a stale read.
- **Fix:** set w, or write Euler angles.
- **Fix impact:** none.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values) (line 61).

### Dynamic bones read an unset crossing point

- **Where:** `lb_8001044C` probing with `lb_800103D8` on a flat floor (`x2228_b1`), `crates/melee-sim/src/lb/dynamics.rs`.
- **Defect:** `lb_800103D8` reports a crossing without writing its point when the probe is level and above the floor, and the chain then reads the unset point.
- **Effect:** not recorded; only a link lying exactly level above the floor's height gets there.
- **melee-hd:** stops.
- **Fix:** write the point, or report no crossing.
- **Fix impact:** not recorded.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values) (line 62).

### An IK turn reads a rotation as a quaternion

- **Where:** `fn_8002113C`, `crates/melee-sim/src/game/ft/ik.rs` (`turn_about`).
- **Defect:** for an Euler joint it reads the new rotation as a quaternion into a vector, so its w comes from the matrix after it on the stack.
- **Effect:** not recorded.
- **melee-hd:** modeled (w taken from that matrix element).
- **Fix:** write the Euler angles alone.
- **Fix impact:** not recorded.
- **Source:** `crates/melee-sim/src/game/ft/ik.rs:290`.

### Figatree frames end a chain through an unset pointer

- **Where:** `fn_8001E60C` (FObjs for a figatree's non-translation tracks), `crates/melee-sim/src/lb/figatree.rs`.
- **Defect:** with no FObj made, it ends the chain through a pointer it never set.
- **Effect:** not recorded.
- **melee-hd:** counts a stale read.
- **Fix:** end the chain with null.
- **Fix impact:** not recorded.
- **Source:** `crates/melee-sim/src/lb/figatree.rs:59`.

### The TEV compiler compares the wrong swap

- **Where:** `SimplifySrc` (part of `HSD_MObjCompileTev`), `crates/melee-sim/src/hsd/texp/dag.rs`.
- **Defect:** simplifying a rasterized source, it compares the stage's rasterized swap with the source's texture swap, and takes the texture swap.
- **Effect:** not recorded (a material's compiled TEV is simulation state).
- **melee-hd:** modeled.
- **Fix:** compare the rasterized swaps.
- **Fix impact:** not recorded.
- **Source:** `crates/melee-sim/src/hsd/texp/dag.rs:363`.

### TEV constants go out with components from the stack

- **Where:** `HSD_TExpSetReg` (texp.c), under every material's setup (`HSD_TExpSetupTev`) and the fighters', items' and stage objects' overlay stages (`ftMaterial_800BF534`, `ftMaterial_800BF6BC`, `it_80277F90`, `it_80278108`, `fn_801C8EF8`), so under every render callback that draws a model, Poké Floats' `fn_802130D0` and Peach's Castle's `fn_801D0924` among them; `crates/melee-render/src/hsd/texp.rs` (`set_reg`, `set_reg_values`).
- **Defect:** its eight registers are an uninitialized stack array (`reg[8]` at `r1 + 0x18`); it writes only the components its constants name, then sends each register it touched whole (`0x803853A8` to `GXSetTevKColor`, `0x803853F8` to `GXSetTevColor`), and an RGB `HSD_TE_U8` constant keeps the slot's alpha (`0x80384FE0`). The rest is what earlier calls left: on Poké Floats, C0's color is `&hsdTObj` (`0x80405570`), `GXLoadTexObj`'s save of its caller's `r30`.
- **Effect:** none observable: every stage reads only the components its constants set. The one path that would read one, a stage object's color overlay in K0 together with its alpha (`x10_flags.b6`), needs command 21 of a stage color script, which no ported stage's match nor Peach's Castle's oracle match reaches.
- **melee-hd:** stale: it sends 0 there (`texp::Regs::set`), marks those components unset in GX (`Gx::unset`), and notes a draw that reads one (`frame::UNSET_READ`), which fails the render checks; command 21 stops (`gr::material::run_overlay`).
- **Fix:** start the registers at zero, or send only the components set.
- **Fix impact:** none, as long as no stage reads an unset component; the overlay-and-alpha path would draw differently.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values) (line 105); `crates/melee-render/src/hsd/texp.rs:102`.

### A palette load's address goes out with bits from the stack

- **Where:** `GXInitTlutObj` (GXTexture.c) on a stack `GXTlutObj`: `HSD_TObjSetup`'s for a color-indexed texture's palette (tobj.c, the object at `r1 + 0x58` of its 0x90-byte frame) and `psDispParticles`'s (`gx_tlut_obj`), so under every render callback that draws a color-indexed texture, Peach's Castle's `fn_801D0924` and Poké Floats' `fn_802130D0` among them; `GXLoadTlut` sends it. `crates/melee-render/src/gx/texture.rs` (`init_tlut_obj`, `load_tlut`), with `crates/melee-render/src/hsd/draw.rs` and `hsd/psdisp.rs` as the callers.
- **Defect:** it clears the object's first word but sets only the low 21 bits (the address, `lwz` at `0x8033F044`, `clrrwi r4, r4, 21`) and the top byte (0x64, the BP register) of `loadTlut0`, so bits 21 to 23 keep what the caller's stack held there, and `GXLoadTlut` writes the word to BP register 0x64 whole. `GXLoadTlut` then copies the object, those bits and the two padding bytes after `numEntries` with it (`lwz` at `0x8033F0E8`), into the palette region (`r->tlutObj = *t`). What the slot holds is what earlier calls at that depth left: a `WATCH_ADDR` probe of ssbm-rs's interpreter on `stage-peachs-castle` finds `0x804EE614` written by `HSD_TObjSetupVolatileTev`'s `stmw r25` (a material's setup drawn just before, which leaves the heap pointer `0x80DC01A0`, so bits 21 to 23 are 6), and the store at `GXInitTlutObj + 0x3C` keeps them for the next palette set up in the same slot. Over 400 fields of that match (`GX_TRACE_BP=64`) 29,063 palette loads went out with all eight values there, 0 on 20,570 of them; over 1,500 fields of `stage-poke-floats`, 16,276 loads, 0 on 7,818.
- **Effect:** none observable: nothing reads those bits. A palette load (BP register 0x65) takes its source from the address field below them: the SDK's own field is 21 bits (`GXGetTlutObjData`), ssbm-rs's and melee-gx's loads mask to it, Dolphin's keeps only the GameCube's physical address, and on the console the game's palettes load from the right place while all eight values go out. No other GX register takes BP 0x64, and the region's copy is read again only for its `tlut` word (`GXLoadTexObj`).
- **melee-hd:** stand-in: the callers pass a cleared object (`TlutObj::default()`), so 0 goes out there. melee-gx's `palette_loads_ignore_the_bits_above_the_address` test holds the load to the address field (widening the mask to 24 bits fails it); the render checks leave BP 0x64 out of the draws they compare and compare palettes by content, and melee-gx's register hashes treat it as a trigger. With the bits forced to 6 Peach's Castle's and Poké Floats' frame checks pass unchanged, and with the address one line off all four fail.
- **Fix:** clear `loadTlut0` before setting its fields, as the first word is.
- **Fix impact:** none.
- **Source:** [engine notes, uninitialized values](engine.md#uninitialized-values); `crates/melee-render/src/gx/texture.rs:420`; `crates/melee-gx/src/lib.rs` (the test); the decompilation's `GXInitTlutObj` and `GXLoadTlut` and their machine code.

### A material's textures share a palette by its size alone

- **Where:** `DifferentTluts` (tobj.c), called by `HSD_TObjSetup` as it names each color-indexed texture's palette in a material's chain; `crates/melee-render/src/hsd/draw.rs` (the names as the draw sets them up) and `crates/melee-sim/src/hsd/export.rs` (`tlut_names`, the names the heap's image keeps).
- **Defect:** it should tell two palettes apart by their tables or their sizes, but compares the first palette's table with itself (`t0->lut != t0->lut`, false), so two palettes of the same entry count count as one: the second texture takes the first's name, and its own palette is never loaded.
- **Effect:** in a material with two color-indexed textures whose palettes differ but have as many entries, the second draws with the first's colors; not recorded in play. The names it writes (`HSD_Tlut::tlut_name`) stay in each palette's block, so the heap's image after a scene holds them.
- **melee-hd:** modeled: the draw shares a name where the entry counts match, and the image writes the names as each setup does.
- **Fix:** compare `t0->lut` with `t1->lut`.
- **Fix impact:** picture only, in such a material; no gameplay, replay or Slippi compatibility change (a palette's name in a freed block is a leftover no match reads).
- **Source:** the decompilation's `DifferentTluts` (`MUST_MATCH`); `crates/melee-sim/src/hsd/export.rs` (`tlut_names`).

### The blurred copy's TEV colors take unset stack bytes

- **Where:** `setTevAlpha` and `lb_800122F0` (`lbspdisplay.c`, the single-player clear screen's blurred copy of the frame), `crates/melee-render/src/hsd/blur.rs`.
- **Defect:** `setTevAlpha` sets only the alpha of a stack `GXColor` and loads it into `GX_TEVREG0`, its red, green and blue the stack's unset bytes; `lb_800122F0` loads three konst colors whose alpha it never sets. No active stage reads those components (the first stage's alpha takes `A0`, the colors `KONST`'s red, green and blue).
- **Effect:** none observable.
- **melee-hd:** melee-render sends 0 there and marks the components unset (`Gx::unset`), so a draw that read them would be noted; none does.
- **Fix:** set the whole colors.
- **Fix impact:** none.
- **Source:** `lbspdisplay.c` `setTevAlpha`, `lb_800122F0`.

### A freed fighter's parts stay in the ID table

- **Where:** the fighters' part joints keyed by their skeleton's descriptors (`ftParts`' `HSD_IDInsertToTable`, `crates/melee-sim/src/game/ft/create_model.rs`; Kirby's hat's, `game/ft/kirby/hat.rs`) and `JObjRelease` (`jobj.c`, `hsd/jobj.rs`'s `delete`).
- **Defect:** a joint's release removes only its own descriptor's entry (`jobj->id`, the costume's), and only when that entry names it, so the skeleton's entries keep pointing at the part joints once a fighter is freed mid-scene (`Fighter_Unload_8006DABC`, then its model's release).
- **Effect:** none observable: nothing looks a skeleton's descriptor up until a fighter of the kind is made again, which inserts it anew. The memory the pointers name goes to the next objects (in `m6-oracle/ending-test`, the trophy fall's second cut's trophy takes Captain Falcon's hip's).
- **melee-hd:** modeled: as a joint the table names by another key goes (`JObj::named`), those entries name its address (`jobj::DANGLING`), which the comparer checks against memory's pointer.
- **Fix:** remove the part entries as the fighter goes.
- **Fix impact:** none.
- **Source:** `crates/melee-sim/src/hsd/jobj.rs` (`delete`, `DANGLING`); `tools/capture/src/stage.rs` (`ids`).

## Saves and the memory card

### A new card file's blocks run past their files

- **Where:** `fn_803B1338` (a new card file's blocks, `sysdolphin/baselib/card.c`), `crates/melee-save/src/hsd.rs` (`write_new_blocks`).
- **Defect:** it queues every block of a file with data at a whole block's length (`sector_size - 0x20`) from the file's data, whatever the file's size, so each file's last block takes the bytes that follow the file in memory. The writes after (`fn_803AE7F8`, `fn_803AF3F0`, `fn_803B0120`) give the last block only the bytes left.
- **Effect:** none observable in play: a read copies only the file's size. The card keeps what followed each file when the save was made: after the save data the first 0x850 bytes of the first name tag bank, after each bank the next one's first 0xB4, and after the seventh bank 0xB4 bytes of whatever `gmMainLib`'s data holds after the card data; a snapshot's last block, what follows the snapshot. A later write that changes a file gives its blocks zeros there, so a save's banks at sequence 0 keep the bytes for good (1,143 such blocks in the card corpus).
- **melee-hd:** modeled: melee-save's create writes what the caller puts after each file (`SaveData::after` for the bytes after the banks), and the corpus's three freshly made saves come out of a format and a create byte for byte.
- **Fix:** give each file's last block the bytes left, as the writes do.
- **Fix impact:** changes only what a new card file holds past its files; no gameplay.
- **Source:** [saves](saves.md); `crates/melee-save/src/hsd.rs` (`write_new_blocks`).

### The spare blocks' file table names file 9

- **Where:** `fn_803B1338` writing the spares, through `fn_803AC3F8` (a block's file table), `crates/melee-save/src/state.rs` (`pack_table`).
- **Defect:** the spares are written with the file index the loop over files 1 to 8 ends on, 9, so their table covers files 7, 8 and 9, and entry 9 reads `file_sizes[9]` and `file_flags[9]`, one past the nine-entry arrays: `file_data[0]`, file 0's data address, as a size, and `file_sizes[0]` as flags.
- **Effect:** none observable for the game's files: Melee's save has no file 0, so the entry is `09 00 00 00` on every card. A layout with both file 0 data and spares would write file 0's address into the table, and a scan would take it in as file 9's size, written past the arrays again (`hsd_803AC558`).
- **melee-hd:** modeled: melee-save keeps the layer's state as the original's bytes, so the read lands where the original's does.
- **Fix:** write the spares with a file of their own or none.
- **Fix impact:** none for Melee's files.
- **Source:** [saves](saves.md); `crates/melee-save/src/state.rs` (`pack_table`).

### The directory's and table's check codes compare without wrapping

- **Where:** `VerifyDir` and `VerifyFAT` (`dolphin/card/CARDCheck.c`, the CARD library Melee links), `crates/melee-save/src/card.rs` (`verify_dir`, `verify_fat`).
- **Defect:** the newer of two copies is the one whose check code is higher, the two `s16` codes subtracted as ints rather than as `s16`, so when a code passes from 32,767 to -32,768 the newest copy reads as the older.
- **Effect:** at that write, the next mount takes the directory (or table) as it was before it: the write's change is lost (a file's time, or a file made or deleted then), and later writes go on from there. Every save that changes something writes the directory at least twice (each `CARDWrite` stamps the file's time), so a card's directory gets there after some 16,000 such saves; the table only on creates and deletes.
- **melee-hd:** modeled.
- **Fix:** compare `(s16)(a - b)`.
- **Fix impact:** none in play; a card at the wrap keeps its last write.
- **Source:** [saves](saves.md); `crates/melee-save/src/card.rs` (`verify_dir`, `verify_fat`).

## Menus and the attract loop

### The attract match's rumble is worked out from the last match's players and dropped

- **Where:** `onEnterVs` (`gmopeningmode.c`), `crates/melee-sim/src/game/gm/attract.rs` (`opening_on_enter_vs`).
- **Defect:** the entry calls `gm_LoadRumbleEnabled` on the start data before it resets the players (`gm_SetupAllPlayerDefaults`), so the rumble it works out is the last attract match's players' (or, the first time, the zeroed data's: human players with name tag 0, whose rumble it looks up in the save's name tags), and the reset overwrites it at once.
- **Effect:** none observable: the reset sets every player's rumble again, and the lookups have no side effects.
- **melee-hd:** the call is left out, with this proof in the port's comment.
- **Fix:** call `gm_LoadRumbleEnabled` after the players are set up, or drop it (every attract player is a computer, whose rumble is off).
- **Fix impact:** none.
- **Source:** `crates/melee-sim/src/game/gm/attract.rs` (`opening_on_enter_vs`).

### A cursor's unhover reads its arrow's frame and drops it

- **Where:** `mn_8022A440`, `crates/melee-sim/src/game/mn/main.rs` (`cursor_unhover`).
- **Defect:** the cursor's unhover reads its arrow's animation frame (`mn_8022F298(sp24[2])`) and throws it away, then sets the arrow's unhovered loop's start; the hover (`mn_80229F60`) uses the same read to carry the arrow's place over.
- **Effect:** none observable: the read has no side effects.
- **melee-hd:** modeled (the read is kept).
- **Fix:** drop the read.
- **Fix impact:** none.
- **Source:** `crates/melee-sim/src/game/mn/main.rs` (`cursor_unhover`).

### The rumble screen reads its title before writing it

- **Where:** `mnVibration_CreateScreen`, `crates/melee-sim/src/game/mn/vibration.rs` (`vibration_make_screen`).
- **Defect:** the screen's user data (`MnVibrationData`, 0x98 bytes from `HSD_MemAlloc`) is never cleared, and the creation tests its `title_text` (`+0x90`) and frees the text it names (`HSD_SisLib_803A5CC4`) before writing it, so it frees whatever text the heap block's last occupant left a pointer to there.
- **Effect:** none observable in the sessions: the block was fresh (zero) memory each time. Were a live text to sit where a freed title was (a text made in its slot of the text arena since), the original would free it, a text another screen still shows.
- **melee-hd:** modeled from the heap's image: the creation frees the live text at the word the block held, if any (`Running::destroy_text_word`), the screen's block laid out with its title as it goes back; a word the image doesn't know stops by name while any text is live ([the engine notes](engine.md#uninitialized-values)). Until 2026-11-12 only the last rumble screen's block and title were known (`Vibration::left`), any other block's word taken to name no text.
- **Fix:** clear `title_text` with the other texts.
- **Fix impact:** none in play.
- **Source:** `mnvibration.c`'s `mnVibration_CreateScreen`; `crates/melee-sim/src/game/mn/vibration.rs` (`vibration_make_screen`).

### The sound screen reads its description from freed user data

- **Where:** `fn_80249A1C`, `crates/melee-sim/src/game/mn/sound.rs` (`sound_think`).
- **Defect:** when the flow leaves the screen, its process frees the screen's GObj, its user data with it (`HSD_Free`), then reads the description's text from that user data to free it.
- **Effect:** none observable: nothing allocates between the two, so the freed block still holds the pointer.
- **melee-hd:** the text is read before the GObj goes, the same text freed.
- **Fix:** read the text first, or free it before the GObj.
- **Fix impact:** none.
- **Source:** `mnsound.c`'s `fn_80249A1C`.

### Erasing all data frees the sound bank under a playing sound

- **Where:** `lbAudioAx_80028690` and `lbAudioAx_80027AB0` (`AXDriver_8038DCFC`), `crates/melee-sim/src/lb/audio/boot.rs` (`driver_replace_bank`) and `crates/melee-sim/src/audio/driver.rs` (`driver_stream_word`).
- **Defect:** a change of language frees the sound bank (`smash2.sem`) and loads the other language's, while the driver's voices keep their command streams as pointers into the old block. `lbAudioAx_80027AB0` keys every sound off first, which stops the effects but leaves a voice's stream running; `lbAudioAx_80028690` keys nothing off unless the audio was never set up. Erase All in Japanese reaches it twice in one tick: the save's reset puts the language back to English (`lbAudioAx_80028690`: the English bank), then the screen sets it back to Japanese (`lbAudioAx_80027AB0`: the Japanese bank again), with the confirming sound (0xBD) still running.
- **Effect:** the playing voice reads its next commands from the freed block: the old bank's bytes, while nothing has written over them, or the new bank's at an unrelated offset where the new block covers the old. In the `lang` session the confirming sound's next command is read from the freed Japanese bank during the English bank's load, and the voice is then taken for Erase All's sound (0xBF), so nothing is heard of it. A stream reading a new bank's bytes as commands could play or stop any sound.
- **melee-hd:** modeled: a voice's stream stays an address, and a read outside the current bank reads the freed bank that held the address (`Driver::freed_banks`).
- **Fix:** key every voice off, streams too, before freeing the bank.
- **Fix impact:** none in the sessions: the stale read's command is the confirming sound's own.
- **Source:** `lbaudio_ax.c`'s `lbAudioAx_80028690` and `lbAudioAx_80027AB0`, `axdriver.c`'s `AXDriver_8038DCFC`.

### The sound screen asks for the rules and drops them

- **Where:** `mnSound_80249C08`, `crates/melee-sim/src/game/mn/sound.rs` (`sound_make`).
- **Defect:** the screen's creation calls `gmMainLib_GetGameRules` and drops what it returns.
- **Effect:** none: the call reads nothing and has no side effects.
- **melee-hd:** the call is left out.
- **Fix:** drop the call.
- **Fix impact:** none.
- **Source:** `mnsound.c`'s `mnSound_80249C08`.
### Hovering the item switch or the extra rules copies an unwritten byte into the menu's value

- **Where:** `fn_8022F538` and `mn_80230E38` (`mnmainrule.c`), `fn_8023201C` and `mn_80233218` (`mnruleplus.c`); `crates/melee-sim/src/game/mn/rules.rs`, `rule_plus.rs`.
- **Defect:** the rules' list data's bytes `x7` and `x8` (`indexed.values[5]` and `[6]`) and the extra rules' `x7` (`rule_values.values[5]`) are never written (the lists' setups write the rules and the stock count only), but hovering the item switch, the extra rules or the random stage switch, or coming back to a list from one of them, copies the hovered option's value from them into the menu's value (`mn_804A04F0.confirmed_selection`), which then holds what the heap block held there.
- **Effect:** none observable: on those options left and right return before the value is read, the list's change test compares the byte with itself, A opens a screen that sets the value anew, and up and down set it from a written option.
- **melee-hd:** stale (`RulesMenus::confirmed_stale`): the comparer leaves the value out while it holds the byte, and a read of it stops ([the engine notes](engine.md#uninitialized-values)).
- **Fix:** write the bytes (zero) when a list is made.
- **Fix impact:** none.
- **Source:** [engine notes](engine.md#uninitialized-values).

### An item's arrow starts from a register's leftover after the frequency

- **Where:** `mnItemSw_8023453C` (`mnitemsw.c`), `crates/melee-sim/src/game/mn/item_switch.rs` (`items_update`).
- **Defect:** moving from one item to another carries the hover arrow's frame over (`anim_val`, read from the old item's arrow); moving from the frequency to an item never sets it, so the new item's arrow starts at whatever `f30` held: the boot's 0.0, since nothing from `main` down to the process writes `f30`.
- **Effect:** the arrow starts from its first frame there instead of carrying its place over; always the same, so nothing varies.
- **melee-hd:** modeled (`item_switch::PROC_F30`).
- **Fix:** start the arrow from its loop's start.
- **Fix impact:** none (the same frame).
- **Source:** [engine notes](engine.md#uninitialized-values).

### The item switch's last bit spills into the mask's upper half

- **Where:** `mn_8022E978` (`mnmain.c`), `crates/melee-sim/src/game/mn/item_switch.rs` (`set_item_enabled`).
- **Defect:** shifts an `int` 1 by the item's bit and widens it to the preferences' 64-bit item mask, so bit 31 (the item in place 22) sign-extends: turning it on sets bits 31 to 63, turning it off clears them all.
- **Effect:** none on play: the mask's readers (`gm_8016403C`, `fn_801640B0`, the VS start data's setup in `gm_1601.c`) read bits 0 to 31 only; the upper half goes into the save as it stands.
- **melee-hd:** modeled.
- **Fix:** shift a 64-bit 1.
- **Fix impact:** the save's bytes only.
- **Source:** `crates/melee-sim/src/game/mn/item_switch.rs` (`set_item_enabled`).

### The item switch reads its texts from its freed user data

- **Where:** `fn_80234C24` (`mnitemsw.c`), `crates/melee-sim/src/game/mn/item_switch.rs` (`item_switch_proc`).
- **Defect:** at the end of its way out it frees its GObj, and with it its user data (`HSD_Free`), then reads its two texts from that data to free them.
- **Effect:** none observable: nothing allocates in between, and the free leaves the block's words.
- **melee-hd:** modeled (the texts read before the free).
- **Fix:** read them before the free.
- **Fix impact:** none.
- **Source:** `crates/melee-sim/src/game/mn/item_switch.rs` (`item_switch_proc`).

### The item and random stage switches left as they come in free their blocks' leftover words as texts

- **Where:** `fn_80234C24` (`mnitemsw.c`) and `fn_80236998` (`mnstagesw.c`), `crates/melee-sim/src/game/mn/item_switch.rs` (`item_switch_proc`) and `stage_switch.rs` (`stage_switch_proc`).
- **Defect:** each switch makes its texts (the item switch's two under the columns, `jobjs[7]` and `jobjs[8]`; the stage switch's 29 names, `x40`) only when its way in ends, and its user data's setup never clears them, but the end of its way out frees them unconditionally (`HSD_SisLib_803A5CC4`). B is read during the way in (its first 9 frames; the A that opened it holds the inputs off for 5), so a switch left that soon frees the words its heap block held before as texts. The text library only compares each live text's address with the word, so the words are never followed: a word that is a live text's address frees that text.
- **Effect:** visible when the block is the last switch's (the same screen opened again in the same place, as first fit gives it): its words are the last visit's texts' addresses, whose slots in the text arena the screen behind has since taken, so the rules' description (after the item switch) or the extra rules' description (after the stage switch) is freed and the box under the list stays empty until the cursor moves. Otherwise the words were other menus' pointers (the main menu's list's joints, the rules' list's joints, a character select's hand's GObj) and named no text. Reachable by a player: open the item switch from VS mode's rules and press B at once (`m6-itemsw-exit` sessions; ssbm-rs's lockstep job `mode2c`'s monkey did it in the menus game mode 0x2C starts).
- **melee-hd:** modeled: the switch's creation keeps the words its block held from the heap's image (`hsd::sis::TextWord::Left`, `Running::leftover_text_words`), its way out frees the live text at that address if any (`Running::destroy_text_word`), and the switches', the rules' lists' and the main menu's lists' blocks are laid out as they go back so the next block over them knows them ([the engine notes](engine.md#uninitialized-values)). A word the image doesn't know stops by name while any text is live.
- **Fix:** clear the texts in the user data's setup (or free them only once made).
- **Fix impact:** the description no longer vanishes; nothing else (the menus' state only).
- **Source:** `mnitemsw.c`'s `fn_80234C24` and `mnItemSw_802351A0`, `mnstagesw.c`'s `fn_80236998` and `mnStageSw_80236CBC`; ssbm-rs's `CALLS` on `HSD_SisLib_803A5CC4` over the sessions (`local/lockstep/m6-itemsw-exit/*.record.log`).

### New frees the names' description and keeps it

- **Where:** `mnName_MainInput` (`mnname.c`), `crates/melee-sim/src/game/mn/names.rs` (`name_list_input`).
- **Defect:** A on New frees the list's button description (`text2`) and leaves the pointer in the list's data.
- **Effect:** none observable: the list goes as the keyboard comes in, and only a new hovered button frees the description again, which the list's process doesn't look for under the keyboard.
- **melee-hd:** modeled: the handle kept as the original keeps its pointer, compared by the freed text.
- **Fix:** clear the pointer.
- **Fix impact:** none.
- **Source:** `crates/melee-sim/src/game/mn/names.rs` (`name_list_input`).

### Deleting a name moves the Multi-Man players' names twice

- **Where:** `gmMainLib_8015DBF4` (`gmmain_lib.c`), `crates/melee-sim/src/game/mn/names.rs` (`name_deleted`).
- **Defect:** adjusts the remembered players' name tags of each VS mode for the deleted name, but the Multi-Man mode's (`table[GmVsMode_Multiman]`) twice, first and again at the end.
- **Effect:** after a name is deleted, a Multi-Man player set to the name after it ends with none, and one set to a later name moves two names down instead of one, so the Multi-Man setup offers a name other than the one chosen (milestone 6's mode). The other modes move one.
- **melee-hd:** modeled.
- **Fix:** drop the second call.
- **Fix impact:** the Multi-Man setup's names after a deletion, which reach the match's name tags (presentation and the records).
- **Source:** `crates/melee-sim/src/game/mn/names.rs` (`name_deleted`).

### A name is the text library's format

- **Where:** `mnName_80239A24`, `mnNameNew_KeySetup`, `mnNameNew_8023CE4C`, `mnNameNew_8023D130`, through `HSD_SisLib_803A6B98`; `crates/melee-sim/src/game/mn/names.rs` (`as_format`).
- **Defect:** hands each name and glyph to the text library as its `vsnprintf` format with no arguments, so a `%` in one formats from registers and the stack.
- **Effect:** none from the game's keyboard (Shift-JIS, none of whose bytes is `%`); a save edited elsewhere with a `%` in a name would print what the registers held, or fault.
- **melee-hd:** stops.
- **Fix:** format with `"%s"`.
- **Fix impact:** none.
- **Source:** `crates/melee-sim/src/game/mn/names.rs` (`as_format`).

### The character select's "ready" check reads the first port's coin for every door

- **Where:** `mnCharSel_Scene_OnFrame`'s pending start (case 1), `crates/melee-sim/src/game/mn/charsel/procs.rs` (`charsel_on_frame`).
- **Defect:** the loop over the four doors tests each door's kind but the first port's coin (`mnCharSel_804A0BD0[0]->x5`, whether a hand holds it) every time, never door `i`'s.
- **Effect:** Start goes through to the stage select unless the first port's coin is held while some door is open; another port's held coin doesn't hold it back, and the first port's does even when its own door is closed.
- **melee-hd:** modeled.
- **Fix:** test `mnCharSel_804A0BD0[i]`.
- **Fix impact:** changes when Start leaves the character select; nothing in a match.
- **Source:** `crates/melee-sim/src/game/mn/charsel/procs.rs` (`charsel_on_frame`).

### The stage select's preview reads past its table with no stage hovered

- **Where:** `mnStageSel_80259D84`'s and the preview's reads of `mnStageSel_803F06D0[hovered]`, `crates/melee-sim/src/game/mn/stagesel.rs` (`stage_frame`, the preview process).
- **Defect:** with no stage hovered the index is 30, one past the table's 30 entries, so the entry's fields come from the bytes after it, the string `"MnSlMap.usd"`: its frame byte is the `'s'` (115) and its shown byte the `'u'`.
- **Effect:** none observable: the preview's animation is requested at frame 50 × 115 on the hidden preview, and the shown byte (not below 2) leaves the preview on "none".
- **melee-hd:** modeled (the two bytes are the string's).
- **Fix:** test the index against the table's length first.
- **Fix impact:** none.
- **Source:** `crates/melee-sim/src/game/mn/stagesel.rs` (`stage_frame`).

### A name tag list's row with no character names Captain Falcon

- **Where:** the name box's list on the character select, `crates/melee-sim/src/game/mn/charsel/procs.rs` (`icon_name_or_none`).
- **Defect:** a door with no icon (25) hands `gm_80160980` `icons[25].char_kind`, one past the 25 icons, whose zero entry is Captain Falcon's kind.
- **Effect:** none observable: the text holding his name stays hidden.
- **melee-hd:** modeled.
- **Fix:** skip the name when the door has no icon.
- **Fix impact:** none.
- **Source:** `crates/melee-sim/src/game/mn/charsel/procs.rs` (`icon_name_or_none`).

### The character select's back and name entry on one tick play Master Hand

- **Where:** `mnCharSel_CursorThink` (B held past 30 frames asks to go back: `mnCharSel_804D6CF6` 2), `fn_802633B0` (A on the name list's "NAME ENTRY" asks for the keyboard: 4), `mnCharSel_Scene_OnFrame` and `mnCharSel_Scene_OnExit`, with the coins' setup (`mnCharSel_802640A0`'s, which gives a player whose character isn't on the screen `CKind_Playable_Count`, 0x1A); `crates/melee-sim/src/game/mn/charsel/cursor.rs`, `procs.rs` (`charsel_tag_list`, `charsel_on_frame`, `charsel_on_exit`) and `mod.rs` (`charsel_tokens`).
- **Defect:** the frame function acts on the change the processes asked for in the tick before, and runs before them. With the name list open and B held, the back request (2) ends the scene in the next tick's frame function; the name list's process still runs in that tick, and A on "NAME ENTRY" then overwrites the request with 4, which the exit stores in the select's data. Every mode's select exit treats only 2 as going back, so the mode goes on to its stage select or match with the door's character as it stands: 0x1A, Master Hand's character kind, for a player who has none on the screen (a mode's first visit on a card with no last character, or after a coin was dropped and the screen built again).
- **Effect:** the community's Master Hand glitch: a human plays Master Hand (his attacks from port 3's buttons, `ftMh_MS_341_80150894`; on any other port he only hovers). Master Hand can't be knocked out, so 15-Minute Melee is won by waiting; the clear's records go to Mario's, since `ckind_to_selkind_map` maps 0x1A to Mario (`gmMainLib_8015D780(8)`, Mario's 15-Minute record and clear), and the mode's records by character kind (`lbl_803D8D08`: 27 scores, 28 icons and times) take index 26 within their bounds. Any select with a name box reaches it, so VS mode, Training and the Home-Run Contest can too.
- **melee-hd:** modeled: the processes and the frame function run in the original's order, so the reads do what they do on a console. `m6-multiman/mh-15min` plays it from power-on on the unlock-all card (the 15-Minute select's first visit: the hand up to the name box, A and B together, B held, A on "NAME ENTRY" in the tick after the back request) and wins as Master Hand ([the oracle](oracle.md#sessions)).
- **Fix:** take the name list's A only while nothing is pending, or let the exit refuse a change it didn't expect.
- **Fix impact:** removes a well-known glitch players use; changes what sessions reach. Nothing in VS matches.
- **Source:** SmashWiki's "Master Hand glitch" (the steps; it gives no version); confirmed on NTSC 1.02 by ssbm-rs's run of `mh-15min`'s reads (`CALLS`: `ftMh_MS_343_801510B0` at field 1435, `gmMainLib_8015D780(8)`, `gm_80173C70(0x1A, …)`).

### The character select's exit after L, R and Start reads its freed coins

- **Where:** `mnCharSel_Scene_OnExit`, `crates/melee-sim/src/game/mn/charsel/procs.rs` (`charsel_on_exit`, `charsel_exit_coin_up`).
- **Defect:** L, R and Start on the character select free every GObj on process links 1 to 8 (`mn_8022F138`), the coins' among them with their user data (`HSD_Free`), and end the scene with no change pending; the exit then works out the characters' sound banks from each door's coin (`mnCharSel_804A0BD0[i]->x5`, whether a hand holds it) through the table's pointers, which now name freed blocks. The hands' and name tags' tables keep dangling pointers too.
- **Effect:** the read takes the byte the freed block kept, as the coin last had it: nothing allocates between the free and the exit, in the same tick. The banks it asks for are the ones a normal exit would ask for, which the main menu's entry then lets go. Seen in `select-sessions/lras` (tick 783).
- **melee-hd:** modeled: a freed coin's block and its `x5` stay (`CharSel::left_tokens`), and the exit reads them; a block the heap has handed out again stops (`unported_call`). The tables' freed blocks stay as addresses for the comparer (`left_hands`, `left_tags`).
- **Fix:** test the scene's pending change (or clear the tables) before reading the coins.
- **Fix impact:** none in play.
- **Source:** `mncharsel.c`'s `mnCharSel_Scene_OnExit` and `mnCharSel_Scene_OnFrame`'s L, R and Start; `crates/melee-sim/src/game/mn/charsel/procs.rs`.

### The trophy collection frames every layout as the rings

- **Where:** `_tyDisplay_80319EF0` with the layouts `_tyDisplay_80318CB4`, `_tyDisplay_80319540` and `_tyDisplay_80319994` (`tydisplay.c`), `crates/melee-sim/src/game/ty/collection.rs` (`coll_frame`, `coll_clear_grid`).
- **Defect:** the scene's entry stores the layout the buttons held choose (L rows, R even rings, Y the triangle, else jittered rings) in the grid's first word (`TyDspGrid.x00`), and the framing reads it back to pick the view's sides (a margin of 14 for the rings, 7 for the rows, none for the triangle) and, for the triangle, to center the camera on x 0. But each layout starts by clearing the whole grid (`memzero(grid, 0x12E4)`), that word too, so the framing always reads 0.
- **Effect:** the rows and the triangle get the rings' sides (which bound the camera's turn), and the triangle, which grows to the left, is framed on its places' middle rather than on 0. Only the collection's view is affected.
- **melee-hd:** modeled: the layout's word clears with the grid.
- **Fix:** keep the layout outside the grid, or set it again after the layout.
- **Fix impact:** none in play; it changes the collection's framing for the L and Y layouts.
- **Source:** `tydisplay.c`'s `tyDisplay_Scene_OnEnter` and the layouts' `memzero`; `crates/melee-sim/src/game/ty/collection.rs` (`coll_frame`).

### The other records read their title before writing it

- **Where:** `mnCount_Create`, `crates/melee-sim/src/game/mn/count.rs` (`count_open`).
- **Defect:** the screen's user data (`MnCountData`, 0x5C bytes from `HSD_MemAlloc`) has its title (`+0x58`) left out of `mnCount_InitUserData`, and the creation tests it and frees the text it names (`HSD_SisLib_803A5CC4`) before writing it, so it frees whatever text the heap block's last occupant left a pointer to there, as the rumble screen does with its title.
- **Effect:** none observable in the sessions: the block held no live text's address each time. Were a live text to sit where an earlier screen's freed title was, the original would free it.
- **melee-hd:** modeled from the heap's image, as for the rumble screen (`Running::destroy_text_word`, the screen's block laid out with its title as it goes back); until 2026-11-12 only the last screen's block and title were known (`Count::left`).
- **Fix:** clear the title with the rows.
- **Fix impact:** none in play.
- **Source:** `mncount.c`'s `mnCount_Create` and `mnCount_InitUserData`.

### The VS records read their cursors before writing them

- **Where:** `mnDiagram_CreateScreen`, `crates/melee-sim/src/game/mn/diagram.rs` (`diagram_screen_make`).
- **Defect:** the screen's user data (`Diagram`, 0x50 bytes from `HSD_MemAlloc`) has each cursor (`+0x3C`, `+0x3E`) set from its own low byte (`(u8) fighter_cursor_pos`), a word the block's last occupant left, then masked to its high byte, so the read is dropped and the cursors are always 0; the cursors the pages save in the rules (`xE` to `x11`) are never read back.
- **Effect:** none observable: the masked value is 0 whatever the word held. The screens always open on the first characters and names.
- **melee-hd:** the cursors start at 0.
- **Fix:** take the saved cursors from the rules, or set the cursors without reading them.
- **Fix impact:** a fix that restores the saved cursors would change where the grid opens.
- **Source:** `mndiagram.c`'s `mnDiagram_CreateScreen`.

### A VS records cell's detail aligns its name where it meant the numbers

- **Where:** `mnDiagram_PopupAnimProc`, `crates/melee-sim/src/game/mn/diagram.rs` (`diagram_popup_anim`).
- **Defect:** each frame the detail places its texts on their joints, setting the name's alignment (`text[0]`) to left first, then, after placing each of the other texts, setting the name's alignment to centered again where each placed text's was meant.
- **Effect:** the row's name is drawn centered on its joint, not left-aligned as its creation sets it, from the detail's first frame.
- **melee-hd:** modeled.
- **Fix:** set each placed text's alignment, or none.
- **Fix impact:** the name's place in the detail (presentation only).
- **Source:** `mndiagram.c`'s `mnDiagram_PopupAnimProc`.

### The VS records step through names by slot, not by the order they show

- **Where:** `mnDiagram_InputProc`'s scrolling (`mnDiagram_FindPrevName`, `mnDiagram_FindNextName`), `mnDiagram_GetPrevNameIndex` and `mnDiagram_GetNextNameIndex` (the statistics' left and right), `mnDiagram2_GetAggregatedFighterRank`; `crates/melee-sim/src/game/mn/diagram.rs`, `diagram2.rs`.
- **Defect:** the grid's and the statistics' places are indices into the names in the order shown (`mnDiagram_NameDisplayOrder`, by KOs), but the steps test the name slot of the same index for a name (`GetNameText(i)`), and the aggregated ranking takes the names' slots 0 to the count, not the names.
- **Effect:** none in the sessions: the game keeps names packed from slot 0 (`DeleteName` moves them up), so the first count of places and slots both hold names. An edited save with a gap among its names would scroll past or stop short of names, and the most and least played counts would skip some.
- **melee-hd:** modeled.
- **Fix:** test the name the place names (`GetNameText(mnDiagram_GetNameByIndex(i))`), and rank over the names.
- **Fix impact:** none for a save the game made.
- **Source:** `mndiagram.c`, `mndiagram2.c`.

### The sound test writes a sound's three-digit number past its buffer

- **Where:** `mnSoundTest_8024AA70`, `crates/melee-sim/src/game/mn/sound_test.rs` (`sound_test_sound_box`, `sound_test_number`).
- **Defect:** entering a category's sounds shows the picked sound's number, written by `mn_8022EA08` into a 3-byte stack buffer (`char string[3]`, at `sp+0x24`): a number of three digits and its terminator take four bytes. Categories hold up to 113 sounds, and the number picked stays when B leaves the category, so leaving and entering again with a sound from 100 on writes the terminator one byte past the buffer. The song's number (`mnSoundTest_8024A958`, at most 79) and the number shown as left and right move (`fn_8024AED0`, a 20-byte buffer) fit.
- **Effect:** none observable: the byte past the buffer (`sp+0x27`) is a stack slot the function never uses, and the text takes the whole number. Seen in `sound-sessions/jp` (the last category, sound 112, left and entered again).
- **melee-hd:** the number is made as a string of its own; nothing models the stack byte.
- **Fix:** a 4-byte buffer.
- **Fix impact:** none.
- **Source:** `mnsoundtest.c`'s `mnSoundTest_8024AA70`; `crates/melee-sim/src/game/mn/sound_test.rs`.

### Main Menu submenus leave a 0.001-scale vertical sliver of the "Main Menu" header

- **Where:** `MnMaAll.usd`'s `MenMainPanel_Top` (`MenMainPanel_Top_animjoint`, joint 86) with SysDolphin's `JObjUpdateFunc` (`0x80370350`–`0x80370398`), `crates/melee-sim/src/game/mn/main.rs` and `crates/melee-sim/src/hsd/jobj.rs`.
- **Defect:** the "Main Menu" header text joint has no `JOBJ_HIDDEN` flag or visibility channel; on all five submenus (`1-P Mode`, `VS. Mode`, `Trophies`, `Options`, `Data`), HAL's animation tries to hide it by keying its `SCAX` channel to `0.0` at `TRAX = -13.0`, which SysDolphin clamps up to `1e-3` to avoid singular joint matrices.
- **Effect:** the "Main Menu" quad remains rendered as a `0.1875`-console-pixel-wide vertical strip (`X = [76.5625, 76.7500]`) to the left of every submenu title (gone on the topmost Main Menu, where `SCAX = 1.0`). At stationary 1× 4:3 (`640×480`) it falls between pixel centers `76.5` and `77.5` and stays invisible unless the C-stick tilts the menu camera; at HD internal resolutions or 16:9 widescreen (in both `melee-hd` and Dolphin), pixel centers hit the strip and sample a faint pale vertical sliver through the "Main Menu" letters.
- **melee-hd:** modeled (preserves the asset animation and `JObjUpdateFunc`'s `1e-3` scale clamp).
- **Fix:** set `JOBJ_HIDDEN` on joint 86 outside Main Menu instead of scaling `SCAX` to `0.0`.
- **Fix impact:** presentation only (menu header art); breaks bit-identical display-pass parity with retail Melee and Dolphin.
- **Source:** `MnMaAll.usd` (`MenMainPanel_Top`, joint 86); `crates/melee-sim/src/hsd/jobj.rs:1258-1272`; `crates/melee-sim/src/game/mn/main.rs:111-125,659`.

## Special Melee and Camera Mode

### Stamina Mode's stage select asks for no stage's sound bank

- **Where:** `gm_801B927C` (Stamina Mode's stage select exit), `crates/melee-sim/src/game/gm/special.rs` (`stamina_exit_sss`, `stamina_stage_banks`).
- **Defect:** where VS mode's exit (`gmVsMelee_ExitSss`) asks for the picked stage's sound bank (`lbAudioAx_80026EBC(vs->start.rules.stkind)`), Stamina Mode's passes the select's forced stage (`sss->force_stage_id`), which is -1 whenever the player picked the stage. `Stage_8022519C(-1)` reads the entry before `stage_id_map`, whose ground kind is four bytes of the assertion string before the table (`"no!=St_Player_InitPos_None"`'s `"s_No"`, 0x735F4E6F), past the banks' table, so no bank is asked for.
- **Effect:** the stage's sound bank isn't wanted from the stage select (bank 8 asked for with an empty mask); the match's own load brings the stage's sounds. Seen in `special-sessions/special-stamina`.
- **melee-hd:** modeled: a forced stage of -1 asks for no bank.
- **Fix:** pass `vs->start.rules.stkind`, as VS mode does.
- **Fix impact:** changes when the stage's bank loads, so the timeline (and what the disc and ARAM do before the match), not the match itself.
- **Source:** `gmstamina.c`'s `gm_801B927C`; `crates/melee-sim/src/game/gm/special.rs`.

### A snapshot's card file carries its header's padding as the buffer held it

- **Where:** `lbSnap_8001DC0C` and `lbSnap_8001DF6C` (`lb_8001BB48`), `crates/melee-sim/src/lb/snap_write.rs` (`snap_make`, `snap_save`).
- **Defect:** the snapshot's header (`Unk80433380_0`) is written field by field into the preload cache's buffer, which nothing clears, and the whole struct up to the compressed image (`x38`) goes to the card: the padding after `x8` (3 bytes) and after `stkind` (2 bytes) are whatever the buffer held, and the file's last block, written whole, takes the buffer's bytes past the image too.
- **Effect:** five bytes of each snapshot file (and its last block's tail) are the heap's leftovers; the album never reads them.
- **melee-hd:** modeled: the file is made from the heap's image of the buffer, the header's fields over what it held; the card `2026-10-06_17-11-18` leaves is the next recorded session's byte for byte.
- **Fix:** clear the buffer (or the header) before writing it.
- **Fix impact:** none in play; card files made after a fix differ in those bytes.
- **Source:** `lbsnap.c`'s `lbSnap_8001DC0C`; `crates/melee-sim/src/lb/snap_write.rs`.

### Camera Mode's match frees the last match's texts

- **Where:** `gmCamera_801A31FC` (the match's start) through `gmCamera_801A26C0` (the menu's first state's entry), `crates/melee-sim/src/game/gm/camera_mode.rs` (`camera_match_start`, `cam_resume`).
- **Defect:** the match's start enters the menu's first state, which frees the menu's texts (`gmCamera_VsCamUiState.x48`) when the first is set, before the start clears them: a second Camera Mode match in a session finds the last match's text pointers there, into a text arena the scene's end made anew, and `HSD_SisLib_803A5CC4` frees whatever text the new scene has at those places.
- **Effect:** none observed: no recorded session plays two Camera Mode matches. A text of the new match's at one of those places would vanish.
- **melee-hd:** modeled: the menu keeps the old texts' arena places (`CamUi::texts`) and frees what the text list holds there.
- **Fix:** clear `x48` before entering the first state.
- **Fix impact:** none in play but the vanished text.
- **Source:** `gmcamera.c`'s `gmCamera_801A31FC` and `gmCamera_801A26C0`; `crates/melee-sim/src/game/gm/camera_mode.rs`.

## Results and records

### A boss winning a debug VS match crashes the results screen

- **Where:** `fn_80176F60` and `fn_80176BF0` (`gmresult.c`), the results screen's flames and winner's emblem; `crates/melee-sim/src/game/gm/results_scene.rs` (`results_flames`).
- **Defect:** the emblem is looked up by the winner's character (`fn_80176BF0_inline`); a boss (Master Hand, Crazy Hand and the others the debug menu's Versus page can field) has none, so the lookup returns no joint, and `fn_80176F60` reads its DObj (`data->x20->u.dobj`) through null.
- **Effect:** after a debug VS match the hand wins (every human out of stocks), the results screen faults reading address 0x18 as it opens (ssbm-rs: an unmapped read in `fn_80176F60`, `m6-master-hand/mh-1p` and the other five Master Hand sessions). A no-contest shows the eleventh emblem and doesn't crash (`m6-oracle/mh-fd`).
- **melee-hd:** stops by name where the original faults ("Melee crashes: the results' winner (character 26) has no emblem", design call 7).
- **Fix:** skip the emblem, or take the no-contest one, for a winner without one.
- **Fix impact:** none on gameplay; only debug matches reach it (a single-player match with a boss ends in its own scenes).
- **Source:** `gmresult.c` (`fn_80176F60`, `fn_80176BF0`).

### A results pose's fighter takes an unset byte of its allocation info

- **Where:** `ftDemo_CreateFighter` (with `initFighter`'s `plAllocInfo` inlined), `crates/melee-sim/src/game/ft/demo.rs`.
- **Defect:** the stack `plAllocInfo` handed to the fighter's creation never has its byte +5 set (sp+0x11 at `0x804EEA21` in the results screen's setup), and `Fighter_Create` copies it into the fighter (`x61C`).
- **Effect:** none observable: the byte's only reader, `ftData_800859A8`, never runs for a results pose's fighter. On a console the slot holds byte 1 of the saved r28 of `HSD_ArchiveGetPublicAddress`, 0; ssbm-rs's ported callers leave a stale register's byte there (61 in its traces), from probes of its port mode (`$SSBM_RS_LOCAL/research/x61c-byte`). The costume-list corruption the byte seemed to cause isn't real.
- **melee-hd:** stand-in: the byte is 0, as a console's, and the comparer leaves `x61C` out for a demo fighter (`render_target_view`, the comment there), with the proof in the engine notes.
- **Fix:** set the byte (or clear the struct) before the creation.
- **Fix impact:** none.
- **Source:** `ftdemo.c`'s `ftDemo_CreateFighter`; the x61C probe logs.

### The automatic handicaps after a tie index the stack by the retrace count

- **Where:** `fn_80169000` (the automatic handicaps moved by the places), called by `gm_80168638` from VS mode's results' exit (`gmVsMelee_ExitResults`), Camera Mode's match exit (`gm_801B2AF8`) and a Special Melee mode's results' exit (`gm_801B9154` and the like), and by Tournament's next match-up (`gm_8019E634`); `crates/melee-sim/src/game/gm/results_exit.rs` (`move_handicaps`) and `results_tie.rs`.
- **Defect:** the function lists its players by place in a stack array, one entry a place (`positions`, `sp+0x20`), and indexes its handicaps (`sp+0x24`) through the first and the last place's entries, and with three or more players the second's. Tied players share a place, which leaves the places after them unset: after Sudden Death the match's winners take Sudden Death's places by score (`gm_80166CCC`), so two or three who fell in it tie. An unset entry is the byte the stack held there, and the function reads, and when the winner's handicap allows moves by one or two, `handicaps[b]` for that byte: any byte from its handicaps up to 255 above them. On VS mode's exit the word is `OSSleepThread`'s saved `r30` from the scene loop's last wait (`HSD_VIWaitXFBFlush` > `VIWaitForRetrace` > `OSSleepThread`), which is `VIWaitForRetrace`'s `retraceCount` as the wait began. So the place after a tie for second of three is the count's second byte, and the last of four after a three-way tie for second is its low byte. A byte under 4 is a player's handicap. Above that it's the exit's call chain's frames (`gm_80168638`, `gmVsMelee_ExitResults`, `onExitResults`, `gm_801A4014`, `runGameMode`, `gm_801A4510`): back chains, saved registers and return addresses, padding that earlier calls left, and the boot's calendar (`main`'s `gm_801692E8`).
- **Effect:** after a tie, the winner's handicap drops or doesn't, and the moved player is whichever the count's byte names, so the next match's handicaps depend on how long the session has run. Only the last place can be unset (Sudden Death has one winner, so place 1 is always taken), and only a byte of 8 or less moves, up by one or two. A move into the stack changes a byte nothing reads (padding, a back chain, a register its owner sets again before reading it: `gmVsMelee_ExitResults`'s `r29` and `r30`, `gm_801A4014`'s `r25` to `r27`, `onExitResults`'s `r31`, `runGameMode`'s `r27`), or the low byte of `gmVsMelee_ExitResults`'s saved `r28`, the next state, which then skips the character select for the state one or two on, or a register `main`'s frames keep through the modes' loop (`main`'s `r25` to `r28`, `gm_801A4510`'s `r31`), which keeps the move: nothing reads them for a value (`gm_801A4510`'s `r31` overwrites the reset flag only after the console's reset button), but every later exit saves them where the next tie can read them, so the handicaps after one tie can depend on an earlier one's. The yday a tie can read is the boot's report's: a three-way tie for second of four whose count's low byte is 0xFB moves the winner by one on 2000-01-09 and by two from 2000-01-10 (yday 8 against 9). In Tournament's next match-up and a Special Melee mode's results' exit the unset places lie 0x10 bytes higher, on `VIWaitForRetrace`'s save of 1, so they read a player's handicap (port 1's of three, port 2's of four); Camera Mode's match exit has no Sudden Death and no tie.
- **melee-hd:** modeled. VS mode's exit: the retrace count is the VI's (`Clock::retraces`, compared with the trace's `retraceCount` every tick), the flush's wait keeps it (`Clock::flush_count`), and the frames above the handicaps are an image of the chain's cells read off ssbm-rs's run of the original code (`results_tie::VS_EXIT`), the next state taken from the moved `r28`, `main`'s kept registers from the game's state (`results_tie::MainRegs`, moved for good), and the boot's calendar from the clock's seconds the session's boot read (`gm::Globals::boot_report_secs`). The Special Melee modes' and Tournament's exits read 1 (`TieStack::Shallow`). It stops when a move hits a register the callers restore and use (none has a byte of 8 or less), and for a tie in Camera Mode (none can happen).
- **Fix:** list the players by sorted place rather than by place (a counter, not `is_small_loser`), or skip unset places.
- **Fix impact:** the next match's handicaps after a tie under the automatic handicap; no replay or Slippi play reaches the menus' handicaps.
- **Source:** `gm_1601.s`'s `fn_80169000` and `gm_80168638`, `OSThread.s`'s `OSSleepThread`, `vi.s`'s `VIWaitForRetrace`; ssbm-rs's `WATCH_ADDR` runs on the stack (`results-sessions`, the tie sessions). ssbm-rs's `--port all` holds another word (0x80401168, a stale register its ported `__VIRetraceHandler` saves) and another stack (its ported functions keep their saved registers out of memory), and until its `b0abe5e` its original code delivered interrupts at the wait without `OSSleepThread`'s frames (0x804EEACC held 0xFFFFFFF0, where a console has `OSSleepThread`'s saved return address). The tie sessions are traced in its original code at `b0abe5e`. The other exits' stacks: ssbm-rs's original code with `WATCH_ADDR` on 0x804EEA80 to 0x804EEBFF through `exit-sessions/sd-giant`, `camera-exit` and `tournament-sessions/winner-next2` (2026-10-30), `gmcameramode.s`'s `gm_Mode_Camera_States`, `gm_1A3F.s`'s `gm_801A4014`, `runGameMode` and `gm_801A4510`.

### A winner's camera stays current when it takes no image

- **Where:** `fn_80179990` (the players' cameras' render callback, through `fn_80179D3C` to `fn_80179DA8`), `crates/melee-sim/src/game/gm/results_fighters.rs` (`results_player_render`).
- **Defect:** the callback makes its camera current (`HSD_CObjSetCurrent`) and ends it (`HSD_CObjEndCurrent`) only after it copies an image; a winner's camera copies once, when its pose has run out and the flames have gone, so on every other frame it returns with its camera still current.
- **Effect:** none observable: the next camera's callback makes its own current before drawing, and nothing between them draws.
- **melee-hd:** modeled: no `Draw::EndCamera` on those frames.
- **Fix:** end the camera on every path that set it.
- **Fix impact:** none.
- **Source:** `gm_1798.c`'s `fn_80179990` and its machine code (`.L_80179BD8` returns without `HSD_CObjEndCurrent`).

### Every column's "more below" arrow counts the first player's statistics

- **Where:** `fn_80174B4C` (a player's statistics page), `crates/melee-sim/src/game/gm/results_panel.rs` (`stats_page`).
- **Defect:** the page's count of rows to show, which decides whether the "more below" arrow (`x0_2`) shows, is `fn_80174A60(list, 0)`: the rows the first player's statistics show, whichever player's page it is. The rows a KO page shows depend on the player (a player's own row and an absent player's are left out).
- **Effect:** on the KOs page a player's arrow can show with nothing below or stay hidden with rows below, by the first player's count; the scroll itself (`fn_80177B7C`, `fn_80177DD0`) counts the player's own rows. Only what the arrow shows differs.
- **melee-hd:** modeled: the count takes slot 0.
- **Fix:** pass the page's player.
- **Fix impact:** the arrow; nothing else reads `x0_2`.
- **Source:** `gmresult.c`'s `fn_80174B4C`; ssbm-rs's port.

### The statistics' rows clip to the first player's column

- **Where:** `fn_801749B8` (the statistics' texts' render callback), `crates/melee-sim/src/game/gm/results_panel.rs` (`results_stats_text_render`).
- **Defect:** every player's statistics' texts set the scissor from the first player's statistics' spot to the first player's last row's joint (`player_data[0]`), not their own.
- **Effect:** none observable: the four columns' spots and rows' joints sit at the same heights.
- **melee-hd:** modeled.
- **Fix:** use the text's own column.
- **Fix impact:** none.
- **Source:** `gmresult.c`'s `fn_801749B8`.

### The panel's setup makes texts it never uses

- **Where:** `fn_80175C5C` and `fn_80175DC8`, `crates/melee-sim/src/game/gm/results_panel.rs` (`results_panel_texts`, `results_panel_model`).
- **Defect:** `fn_80175C5C` makes two text buffers (`HSD_SisLib_803A6754(0, 0)`) and drops them; `fn_80175DC8` frees the title text `x2C`, which nothing sets, and makes the match kind's title without keeping it there.
- **Effect:** none observable: the two empty buffers hold no string and draw nothing; the texts live in the text heap until the scene ends.
- **melee-hd:** modeled: the texts are made and kept in the text list.
- **Fix:** drop the two calls; keep the title in `x2C`.
- **Fix impact:** the text heap's layout.
- **Source:** `gmresult.c`'s `fn_80175C5C` and `fn_80175DC8`.

### Sudden Death's team count reads past the five teams

- **Where:** `gm_80166CCC` (the match's results with Sudden Death's), `crates/melee-sim/src/game/gm/records.rs` (`merge_sudden_death`).
- **Defect:** counting Sudden Death's active teams, the loop runs over six where `team_standings` has five, so its sixth `active` byte is 0xA bytes past the fifth team: the first player's self-destructs' high byte (`player_standings[0].self_destructs`).
- **Effect:** with 256 or more self-destructs by the first player in Sudden Death, the count is one more, and in a team battle the winning teams that sat Sudden Death out place one lower. No match reaches that many.
- **melee-hd:** modeled: the sixth team counts by that byte.
- **Fix:** loop over five.
- **Fix impact:** none in play.
- **Source:** `gm_1601.c`'s `gm_80166CCC`; ssbm-rs's port, which reads the byte from memory.

### A winner's portrait shows its image's uninitialized bytes until the pose ends

- **Where:** `fn_80179990` (a player's camera's render callback) and the panel's columns (`fn_80177748`), `crates/melee-sim/src/game/gm/results_fighters.rs` (`results_image_alloc`, `results_player_render`).
- **Defect:** each player's second image is a block from the scene's heap (`lb_800121FC`), which nothing clears; a loser's camera copies its fighter into it every frame, but a winner's only once its pose's frames have run out, while its column shows the image from the panel's arrival on.
- **Effect:** visible: for the seconds a winner poses, its portrait in the panel shows whatever the block held (the match's freed fighters, lights and files) as RGB5A3 texels, a field of colored noise; then the copy replaces it. It changes with the match before.
- **melee-hd:** modeled: the renderer starts each results image from the bytes the heap's image says its block held (`ResultsFighters::leftovers`); where the image doesn't know a byte it shows zero and notes it.
- **Fix:** clear the images when the scene takes them, or take the winner's copy before its column shows.
- **Fix impact:** the portraits during the pose; nothing the simulation reads.
- **Source:** `gm_1798.c`'s `fn_80179990`; ssbm-rs's renderer's frames of `results-sessions/stock` (frames 2451 to 3401).

### The results' 32-bit records wrap where the code means to hold them

- **Where:** `fn_80161C90` (a player's statistics added), `gm_8016247C` (the coins the KOs earn), `gm_80162968` (a challenger approach's match's seconds added to the single-player time), `crates/melee-sim/src/game/gm/records.rs` (`add_stats`), `results_exit.rs` (`results_add_coins`) and `approach.rs` (`approach_vs_exit`).
- **Defect:** the 32-bit sums (attacks, damage dealt, taken and recovered, play time, the distances, the coins collected, swiped and lost, the save's coin totals, the single-player time) are added as unsigned words and then tested against `0xFFFFFFFF` to hold them there; the test can never hold, so each sum wraps past the largest word instead. The 16-bit counts are held at 0xFFFF as meant.
- **Effect:** none in play: no save reaches four billion of any of them. A save edited to the largest value (`results-sessions/ko-max`) wraps to small numbers after a match.
- **melee-hd:** modeled: the sums wrap.
- **Fix:** add in 64 bits, or test before adding.
- **Fix impact:** the records' values past the largest word.
- **Source:** `gm_1601.c`'s `fn_80161C90` and `gm_8016247C`; `results-sessions/ko-max`, whose card after compares.

### The select's 1P totals wrap where the code means to hold them

- **Where:** `gm_80162C48`, `gm_80162E44` and `gm_80163040` (Classic's, Adventure's and All-Star's high scores summed over the 25 characters), `gm_801631F0` (the Home-Run Contest's distances), `gm_801634D4` (Target Test's times), which the one-door select shows (`mnCharSel_8025C020`); `crates/melee-sim/src/game/gm/one_player.rs` (`high_score_1p_total`, `homerun_record_total`, `target_time_total`).
- **Defect:** each running sum is tested against `0xFFFFFFFF` (`(u32) (sum + score) > -1U`) to hold it there; an unsigned word is never over the largest one, so the sums wrap, and the scores' total is then printed as a signed `int` (`"%09d"`), negative past 2^31. Target Test's adds its times with no test at all.
- **Effect:** none in play: 25 high scores can't reach two billion. Only an edited save shows a wrapped or negative total.
- **melee-hd:** modeled: the sums wrap and the scores' total prints as signed.
- **Fix:** add in 64 bits and hold the total at the largest value.
- **Fix impact:** the select's totals for edited saves.
- **Source:** `gm_1601.c`'s `gm_80162C48`, `gm_80162E44`, `gm_80163040`, `gm_801631F0`, `gm_801634D4`.

### The challenger approach's screen counts its ticks in 16 bits

- **Where:** `gm_Scene_Approach_OnFrame` (`gmapproach.c`), `crates/melee-sim/src/game/gm/approach.rs` (`approach_on_frame`).
- **Defect:** the screen counts its ticks in a `u16` (`gm_80480D98.xC`) that it adds to every tick with no stop, and takes A or Start only once the count is 0xB4 or more; after 65,536 ticks the count wraps to 0.
- **Effect:** a player who leaves the "A new foe has appeared!" screen for 18 minutes and 12 seconds finds A and Start ignored for the next three seconds, as when the screen came in.
- **melee-hd:** modeled: the count wraps.
- **Fix:** stop counting at 0xB4.
- **Fix impact:** none in play but that wait.
- **Source:** `gmapproach.c`'s `gm_Scene_Approach_OnFrame`; not recorded elsewhere.
### A tournament match's teams run past the five into the players' decision tables

- **Where:** `fn_80165E7C` (the teams' scores and subscores at a match's end), `crates/melee-sim/src/game/gm/results.rs` (`team_scores`, `TeamStanding`).
- **Defect:** the function indexes the match end's five `team_standings` by each player's team byte with no bound; Tournament mode's matches give every player team 0xFF (`gm_801905F0`), so the index runs 250 entries past the table, into the players' decision tables (`x44C`).
- **Effect:** each player of a tournament match adds its score and subscore into the second player's `x104[110]` and `x104[111]` and sets the third byte of its `x104[112]` (the team's active flag). Whether anything reads those words afterwards: not recorded; the bytes reach the results screen's state, which the comparer checks.
- **melee-hd:** modeled: `TeamStanding::Past` maps a team past the five to the words it lands on.
- **Fix:** skip players whose team is outside the table (or not a team match).
- **Fix impact:** not recorded (none if the words are never read).
- **Source:** `gm_1601.c`'s `fn_80165E7C`; session `2026-10-06_12-42-06` at its match's end.

### The endings' exit hands the challenger approach the costume as the human's slot

- **Where:** `gm_801BEE9C` (the game over modes' congratulations' exit, `gmgover.c`), `crates/melee-sim/src/game/gm/endings/congrats.rs` (`gover_congrats_exit`).
- **Defect:** with no character unlocked, it asks for the challenger approach for a waiting notice with `gm_80173754(1, gm_801BEFD0())`: the second argument is the human's slot, and it passes the ending's costume (`gm_801BEFD0`) where the port (`gm_801BF010`) was meant.
- **Effect:** the challenger approach's data (`challenger_data.human_slot`) holds the costume. The approach for a notice has no fighter, and nothing in it was seen to read the slot: `m6-endings-2/regend-adv` (costume 1) and `regend-gw` (costume 0) go to the approach for their notices and compare clean.
- **melee-hd:** modeled (`challenger_check(1, color)`).
- **Fix:** pass `gm_801BF010()`.
- **Fix impact:** none known.
- **Source:** `gmgover.c`; `crates/melee-sim/src/game/gm/endings/congrats.rs` (`gover_congrats_exit`).

## Tournament

### Four computers' last two places weigh the wrong seat once

- **Where:** `fn_801967E0` (a computers-only match of four drawn by the players' levels), `crates/melee-sim/src/game/gm/tournament/bracket.rs` (`tou_draw_ranks_4`).
- **Defect:** the draw picks the first place, then the second among the other three, then splits the last two by their levels; in the branch where the first seat came first and the fourth second, the code tests the draw against the later seat's level instead of the earlier one's, so that seat's chance takes the other's weight.
- **Effect:** in that one case, the third and fourth places of a computers-only match go by the swapped levels: the two computers' chances of third place are exchanged.
- **melee-hd:** modeled.
- **Fix:** compare against the earlier remaining seat's level, as the other branches do.
- **Fix impact:** changes the third and fourth places of those matches; no replay or Slippi play reaches Tournament mode.
- **Source:** `gmtou_1.c`'s `fn_801967E0`; `bracket.rs`'s `tou_draw_ranks_4`.

### The next match-up's automatic handicaps go by places, not seats

- **Where:** `gm_8019E634`, `crates/melee-sim/src/game/gm/tournament/alt.rs` (`tou_next_match_up`).
- **Defect:** with the automatic handicap (`handicap` 1), the function reads each player's handicap into `fn_80169000`'s buffer, and writes the moved ones back, through the entrant whose kept seat (`xF`) is the player's place after sorting (`results[i]`) rather than the player's seat (`i`).
- **Effect:** while the places all differ the sorted places are the seats and nothing changes. On a tie the match-up still goes on when the tie decides nothing (`gm_8018F1B0`), and then one entrant's handicap is read for two players and written twice, the other tied player's never moves, and `fn_80169000` sees the wrong player's handicap in that slot.
- **melee-hd:** modeled.
- **Fix:** index by the seat `i`.
- **Fix impact:** the next match's handicaps after a tie with the automatic handicap; no replay or Slippi play reaches Tournament mode.
- **Source:** `gmtou_2.c`'s `gm_8019E634`; ssbm-rs's port.

### The next match-up loads its players' sound banks by their icons

- **Where:** `gm_8019E634` (winner-out's and loser-out's next match-up after a match's results), `crates/melee-sim/src/game/gm/tournament/alt.rs` (`tou_next_match_up`).
- **Defect:** the players' sound banks are asked for by `lbAudioAx_80026E84(x4B8[k].x1)`, where `x1` is the player's icon (the select's order) and the function takes a character kind (`fn_8018F6FC` converts one to the other, as the match-up screen's entry does).
- **Effect:** the banks of other characters are asked for and start loading as the results end; the match-up screen's entry asks for the right ones again (its characters through `fn_8018F6FC`), so the match plays with the right sounds. What changes is the loads made in between and their time on the audio side.
- **melee-hd:** modeled: the icons go to `character_banks` as they are.
- **Fix:** convert each icon with `fn_8018F6FC` first.
- **Fix impact:** the loads between the results and the match-up screen; nothing heard.
- **Source:** `gmtou_2.c`'s `gm_8019E634`; ssbm-rs's port.

## Debug mode

The developers' menus and tools, reached only above retail's debug level (milestone 5's task 19: a session's developer setting, `session::Develop`).

### The All entries' callbacks return nothing

- **Where:** `un_80300758` (All Char), `un_80300790` (All PKind) and `un_80301CE0` (the result test's All Player), `crates/melee-sim/src/game/hud/debug_items.rs` (`debug_item`).
- **Defect:** the C has no `return`; the machine code returns what `r3` holds: the argument the menu passed, or after A the count (4) `un_802FFCD0` was called with, or after Start (`un_80301CE0`) the address `gm_801A4B60` left (`gm_80479D58`).
- **Effect:** the menu's own callback runs after an entry's only when the entry's answers 0 (`un_80302E00`): it runs for B (argument 0), so B closes the submenu as on any other entry, and not after A or Start. None observable beyond that.
- **melee-hd:** modeled: the callbacks answer what the machine code leaves.
- **Fix:** return 0 (or 1 where the menu's callback mustn't run).
- **Fix impact:** none on gameplay; the debug menus behave the same.
- **Source:** `if_3004.s` (`un_80300758`, `un_80301CE0`), `if_2FFC.s` (`un_802FFCD0` leaves `r3`).

### The test menus' own callbacks return nothing

- **Where:** `fn_80300CC8`, `fn_80300DE0`, `fn_80300ED0` (the Otoguro test's submenus' own callbacks, `crates/melee-sim/src/game/hud/debug_items.rs`, `debug_item`) and `fn_803011EC` (the Nagasima test's, not ported: it goes to a single-player game over).
- **Defect:** the C has no `return`.
- **Effect:** none observable: a menu's own callback's answer is never read (`un_80302E00` returns it to `un_80303AC4`, which drops it, and `un_80304344` calls it last).
- **melee-hd:** the three answer 0, which no caller reads.
- **Fix:** return 0.
- **Fix impact:** none.
- **Source:** `if_3004.c`, `if_3004.s`.

### The sound readout's first count is the second's

- **Where:** `fn_UpdateSoundInfo` (the match's develop tools, X and D-pad left), `crates/melee-sim/src/game/db.rs` (`db_update_sound`).
- **Defect:** the readout reads the voices playing an effect (`lbAudioAx_80028B2C`) into `x`, keeps its peak, then reads the active list's voices (`lbAudioAx_80028B4C`) into the same `x`, and prints `x` on both lines: the `PVoice` line shows the active list's count beside the playing voices' peak.
- **Effect:** the readout's first column is wrong in its `PVoice` row. Nothing else reads it.
- **melee-hd:** modeled.
- **Fix:** keep the first count in its own variable.
- **Fix impact:** the readout's text only.
- **Source:** `dbsound.c`.

### The sound readout's BGM toggle scales the announcer

- **Where:** `fn_CheckSoundInfo`'s `lbAudioAx_80025064(bgm, fgm)`, `crates/melee-sim/src/game/db.rs` (`db_sound_mix`).
- **Defect:** the readout labels its toggles FGM and BGM, but the first argument sets `lbl_804D38C4`, which `fn_80024654` multiplies into channel 1's volume (the announcer's, with `lbl_804D3884`), not into the music stream's (`lbl_804D38C0`).
- **Effect:** "BGM:OFF" silences the announcer and leaves the music playing.
- **melee-hd:** modeled (`voice_scale`).
- **Fix:** scale the stream's volume.
- **Fix impact:** the debug mix only.
- **Source:** `dbsound.c`, `lbaudio_ax.c`.

### The debug menu sets the saved language as it opens

- **Where:** `un_80300218` (the first page's Language), told the menu is made by `un_80303FD4`, `crates/melee-sim/src/game/hud/debug_items.rs` (`debug_language`).
- **Defect:** the callback sets the save's language from the entry's value whatever it's told, and every entry's callback is told when its menu is made; the entry's value (`un_803FA258.x0`) starts at 0, Japanese, not the save's.
- **Effect:** entering the debug menu switches the save's language to Japanese (or to whatever the entry last held), so the scenes after it load the Japanese files and texts.
- **melee-hd:** modeled.
- **Fix:** act only on left and right, or start the entry from the save.
- **Fix impact:** none on gameplay; the debug menus' language changes.
- **Source:** `if_2FFC.c` (`un_80300218`), `textlib_1.c` (`un_80303FD4`'s `initEntries`).

### Go to Kinoko's arena brings its opponents in at scale 0

- **Where:** `gm_801674C4` (`gm_1601.c`, the adventure route's arena: the single-player setup `lbl_8046B488` for the opponents who join), then `fn_8016A4C8` (`gm_16A2.c`, each joining opponent's player block, its model scale from `lbl_8046B488.x1C`) and `ftCo_CalcYScaledKnockback` (`ftchangeparam.c`); in melee-hd `crate::game::gm::start_stage_event` (not ported) and `ft::coll::scaled_by_height`.
- **Defect:** `gm_801674C4` fills the setup's counts, kinds and costumes but not its model scale or its attack and defense ratios (`x1C`, `x14`, `x18`); the single-player modes' own setups write them first (`gm_8016A22C`'s 1.0, `gm_8016A414`), but the debug menu's Otoguro test (its Go to Kinoko: debug VS on stage 59) runs no such setup, so in a session that played no single-player match before they hold the static's zeros.
- **Effect:** when Fox reaches the route's arena, its first opponent joins with model scale 0, and `Fighter_Create`'s attributes at that scale (`ftCo_800D105C`, `ftCo_800CF6E8`) fail `scale != 0.0F` (`ftchangeparam.c`, line 30): the game halts. Recorded in ssbm-rs as `m6-mk-route/mk-run` (the assertion at field 4634, from `fn_8016A4C8` under `gm_Scene_Vs_OnFrame`). The adventure's Icicle Mountain's climb ends the same way (`stageGObj10_GObjProc`'s `gm_801674C4(14, 2, 2, 0, fn_801FA4CC)` once its speeds' list is spent): a debug VS match on stage 76 halts on the same assertion about 52 seconds in (`m6-icicle-climb/im-end`, field 5159). Debug only: on a retail disc the arenas are reached only from Adventure, whose setup writes the scale.
- **melee-hd:** modeled: `gm_801674C4` is ported (`Running::start_stage_event`) and leaves the scale and ratios as the static holds them; `mk-run` and `im-end` compare clean to their traces' ends, where the console halts, and with `--past` run the next tick on: the joiner's character, costume and animation files read from the disc mid-match (`lbArchive_80017040`, `lbFile_800168A0` into the ARAM heap), then the same assertion in `Fighter_Spawn` (`the original's assertion failed: ftchangeparam.c:30 (scale != 0.0F)`), where the simulation stops as the console does.
- **Fix:** set `x1C`, `x14` and `x18` (1.0) in `gm_801674C4`, or in the Otoguro test's setup.
- **Fix impact:** none on gameplay; the debug test's arena would play.
- **Source:** `gm_1601.c:3529` (`gm_801674C4`), `gm_16A2.c:641` and `:679` (the writes of `x1C`), `gm_16A2.c:836` (`Player_SetModelScale(spawn_slot, gp->x1C)`); ssbm-rs's log of `mk-run`'s recording ("assertion "scale != 0.0F" failed in ftchangeparam.c on line 30", stack `ftCo_800CF6E8`, `ftCo_800D105C`, `Fighter_Spawn`, `Fighter_Create`, `Player_80031AD0`, `fn_8016A4C8`).

### The Hanyu character select reads KO counts through a null pointer

- **Where:** `gm_801BED3C` (the Hanyu select's entry, `gmhanyucss.c`), then `mnCharSel_8025D1C4` (a door's KO stars) and the name tags' resets in `mncharsel.c`; `crates/melee-sim/src/game/mn/charsel/mod.rs` (`css_ko_counts`).
- **Defect:** the mode's `CSSData` (`gm_8049BEE8`) never gets its KO counts' pointer (`x4`, which VS mode's entry points at its counts), and its first match type is VS Melee's, whose doors show KO stars read through it.
- **Effect:** the select crashes as it opens its doors (ssbm-rs: an unmapped read of address 0 in `mnCharSel_8025D1C4`, `debug-sessions/hanyu-css`), so the debug menu's Hanyu test's Select Char can't be used on a console.
- **melee-hd:** stops by name where the original faults (`css_ko_counts`: "Melee crashes: the Hanyu character select reads its KO counts through a null pointer", design call 7). The select opens in VS Melee's match type every time (its block's `.bss` 0, which only its exit would change), so it faults on every entry, and its exit and the odd match types' relock (`gm_801BEDA8`, `gm_80164A0C`) never run (`ledger/dead.txt`). `debug-sessions/hanyu-css` with `--past 300` reaches the stop in tick 962, the tick the trace can't hold; the entry before it is checked by leaf-check's `hanyu`.
- **Fix:** point `x4` at VS mode's KO counts in the entry.
- **Fix impact:** none on gameplay; the debug select would open.
- **Source:** `gmhanyucss.c`, `mncharsel.s` (`mnCharSel_8025D1C4+0x68`, `lbzx r29, r4, r3` with `r4` the null pointer).

### The debug menu's stage 77 halts on a missing stage parameter

- **Where:** the debug menu's Versus page (`un_803FB168`'s Stage entry, `un_803FA258.x8`), then `gm_Scene_Vs_OnEnter`, `Stage_802251E8`, `Ground_801C0754` and `Ground_801C28CC` (`ground.c`); `crates/melee-sim/src/game/gr/setup.rs` (`item_frequencies`).
- **Defect:** the Stage entry offers every stage kind up to 85, and its "10-2" (stage kind 77) is Icicle Mountain's ground (kind 22) like "10-1" (76), whose parameters list no entry for stage kind 77. `Ground_801C28CC` finds none for the stage being set up and fails its assert (`ground.c:2310: not found stage param in DAT(grkind=22 stkind=77,num=9)`), and the console halts.
- **Effect:** a debug VS match on stage 77 hangs as its scene starts (ssbm-rs: stuck at `Ground_801C28CC+0x1E0`, from `Ground_801C0754+0x7C`, in the `m6-oracle/stages-1p` recording's run after "10-2" was picked), so the debug menu's stage 77 can't be played on a console.
- **melee-hd:** stops (`item_frequencies` panics naming the stage and the parameters' count, design call 7's stop at the fault).
- **Fix:** leave stage 77 out of the entry, or give Icicle Mountain's parameters an entry for it.
- **Fix impact:** none on gameplay; the debug menu's stage 77 would play.
- **Source:** `ground.c` (`Ground_801C28CC`'s missing-parameter report and panic); `$SSBM_RS_LOCAL/lockstep/m6-oracle/stages-1p.record.log`.

### Snag the Trophies in a debug VS match fails HSD's joint assert

- **Where:** the debug menu's Versus page, stage 83 ("figureget", Snag the Trophies), then the stage's process `grFigureGet_80219898` (`grfigureget.c`), which spawns a trophy through `it_802F2094` (`itcoin.c`, with `tyDisplay_8031C5E4`). melee-hd stops there by name (`it_802F2094`'s null model, `it::kinds::trophycoin::spawn`); the session's trace ends before.
- **Defect:** in a debug VS match the trophy `it_802F2094` makes gets a null joint, and HSD's `jobj` assert (`jobj.h`, line 776) fails. Why the joint is null there (likely the trophy data a single-player mode loads for the stage) isn't probed yet.
- **Effect:** the console halts in the match's first seconds (ssbm-rs: `assertion "jobj" failed in jobj.h on line 776`, from `it_802F2094+0x1B4` under `grFigureGet_80219898+0x168`, in the `m6-oracle/stages-1p-b` recording's run), so the debug menu's stage 83 can't be played on a console.
- **melee-hd:** stops (the stage's kind isn't ported yet; its port stops at the fault by name, design call 7).
- **Fix:** leave the bonus stages out of the debug menu's stage entry, or load the trophies' data for a debug match on them.
- **Fix impact:** none on gameplay; the debug menu's stage 83 would play.
- **Source:** `$SSBM_RS_LOCAL/lockstep/m6-oracle/stages-1p-b.record.log` (the assert and its stack).

### A closing menu's screen removed through the menu's own pointer

- **Where:** `un_80304344`'s `DevText_Remove(&arg0->x4)`, `crates/melee-sim/src/game/hud/debug_menu.rs` (`menu_close`, `devtext::Link::Held`).
- **Defect:** `DevText_Remove` takes the link that points to the screen; the menu passes its own field, not the draw list's link, so for a screen first in the draw list the draw list keeps pointing to it after it goes back on the free list, and the menu's freed block takes the next screen's address.
- **Effect:** none observed: a menu's screen is never first in the draw list in the debug menus (the first menu's screen comes first, and only submenus close), and the freed block's word is never read.
- **melee-hd:** modeled (the write through the menu's pointer goes nowhere in the game's state: the menu is freed right after; the heap's image lays the freed block's `x4` out as the write leaves it, `game::export::debug_menu`).
- **Fix:** pass the draw list.
- **Fix impact:** none.
- **Source:** `textlib_1.c` (`un_80304344`), `textdraw.c` (`DevText_Remove`).

### The computer player's debug drawing ignores the pass

- **Where:** `ftCo_800B395C` (the fighters' display `b3`, from `ftDrawCommon_800805C8`), `crates/melee-sim/src/game/ft/draw.rs` (`cpu_debug_drawing`).
- **Defect:** it never tests the pass it's called for (`arg1`), as every other debug drawing does (`lbColl_80009F54` and the rest draw only in the pass their colour's alpha picks).
- **Effect:** a computer player's target bubble and reach boxes draw once in each of the fighter's render passes, the translucent ones blended over themselves, so they show darker and more opaque than their colours say.
- **melee-hd:** modeled: the drawing pushes its draws in every pass it's called for.
- **Fix:** return false unless `arg1` is the pass the colour's alpha picks.
- **Fix impact:** presentation only, at the develop tools' level.
- **Source:** `ftCo_0A01.c`, `ftCo_0A01.s`.

### A dynamics chain's line reads its blend slot as a count

- **Where:** `lb_800117F4` (the fighters' display `b5`), called with `dynamic_bone_sets[i].bone_id`, `crates/melee-sim/src/game/ft/draw.rs` (`fighter_debug_drawings`).
- **Defect:** the chain's links before the count draw in half the colour, the count read from the slot `ftCo_8009CB40` writes: a bone count, 0x100 while the chain's physics is off, or the figatree an animation's blend slot gives it, an address the signed compare reads as negative.
- **Effect:** with physics off every link of a chain shorter than 256 draws dark; with a figatree in the slot none does. Presentation only.
- **melee-hd:** modeled: a figatree reads as `i32::MIN`.
- **Fix:** pass the count of links the animation drives.
- **Fix impact:** presentation only, at the develop tools' level.
- **Source:** `lb_00F9.c`, `ftdrawcommon.c`.

### The collision lines' drawing returns nothing

- **Where:** `mpLib_DrawMatchingLines` (`mpLib_80059E60`'s terrain and ledge steps), `crates/melee-sim/src/game/mp_draw.rs` (`map_matching_lines`).
- **Defect:** declared to return an `int`, it returns nothing (the decompilation spells its type `UNINITIALIZED(int)`): `r3` holds what the last call left.
- **Effect:** none observable: no caller reads it.
- **melee-hd:** returns nothing.
- **Fix:** declare it `void`.
- **Fix impact:** none.
- **Source:** `mplib.c`, `mplib.s`.

### The debug text's colour codes read decimal digits as 0

- **Where:** `hsd_80391AC8` (its inline hex digit, `hexval`), from the performance monitor's lines (`hsd_8039254C`), `crates/melee-sim/src/game/perf.rs` (`hexval`).
- **Defect:** a `\cRRGGBB` code's digit is tested against 10 (`ch < 0x0A`) rather than `ch - '0'`, so `'0'` to `'9'` fall to the "not a digit" case and read as 0; only `A` to `F` and `a` to `f` read their value.
- **Effect:** none observable: every code the monitor's lines use (`00ff00`, `ffffff`, `00ffff`, `ffff00`, `e0e0ff`) has only 0 among its decimal digits.
- **melee-hd:** modeled: the port reads the digits as the original does.
- **Fix:** test `ch - '0' < 10`.
- **Fix impact:** none for the lines the game draws.
- **Source:** `hsd_3915.c` (`hexval`), ssbm-rs's `inl_hexval_unfused`.

### The performance monitor's frame rate line's second type from `.bss`

- **Where:** `fn_801652D8` (the scene loop's monitor line), `crates/melee-sim/src/game/perf.rs` (`scene_items`).
- **Defect:** it sets its first line's type (`lines[0].unk_04 = 0`) but never its second's, which keeps what `lbl_8046B378` held: `.bss` zero, which nothing else writes.
- **Effect:** none observable: zero is a text line, as meant.
- **melee-hd:** modeled: the line is text.
- **Fix:** set `lines[1].unk_04 = 0`.
- **Fix impact:** none.
- **Source:** `gm_1601.c`.

### The performance monitor's list outlives its blocks

- **Where:** `hsd_80392474` (each scene's setup, `gm_801A4BD4`) and `gm_801653C8` (the monitor off), `crates/melee-sim/src/game/perf.rs` (`perf_scene_setup`, `perf_free`).
- **Defect:** turning the monitor off frees its GObj but leaves its callbacks listed, and each scene's setup drops the list without freeing its event blocks (`HSD_MemAlloc`) or its list nodes.
- **Effect:** none observable in play: each scene that turned the monitor on loses two or three 8-byte heap blocks (the scene's heap is made anew anyway) and keeps as many list nodes counted as in use in HSD's list pool.
- **melee-hd:** modeled: the blocks and nodes are allocated in the allocator model and never given back.
- **Fix:** free the list's entries at the scene's setup.
- **Fix impact:** the list pool's counts and free list from then on, which reach no gameplay.
- **Source:** `hsd_3924.c`, `gm_1601.c`, `gmscene.c`.

### The screenshot sends an unset frame buffer when none was drawn

- **Where:** `db_TakeScreenshotIfPending`, `crates/melee-sim/src/game/gm/scene.rs` (`db_take_screenshot_if_pending`).
- **Defect:** when `HSD_VIGetXFBLastDrawDone` finds no frame buffer it reports "cant find xfb!" and goes on, handing the write a pointer (`xfb`) it never set.
- **Effect:** none observable: after the frame's copy and the flush's wait a buffer always shows, and the write returns before reading it without a USB host, which a console here never has.
- **melee-hd:** the buffer isn't modeled; the write returns -5.
- **Fix:** return when no buffer is found.
- **Fix impact:** none.
- **Source:** `dbscreenshot.c`.

### The bars' marks aren't perpendicular to a slanted bar

- **Where:** `hsd_80391F28`, `crates/melee-sim/src/game/perf.rs` (`bar_draws`).
- **Defect:** the marks' direction is (`-dy`, `-dx`) over the length, which is perpendicular to the bar only when it's level or upright; a perpendicular is (`-dy`, `dx`).
- **Effect:** none observable: the monitor's bars are level.
- **melee-hd:** modeled.
- **Fix:** take (`-dy`, `dx`).
- **Fix impact:** a level bar's marks would point the other way.
- **Source:** `hsd_3915.c`.

### The trophy unlock editor's cursor goes one past its last class

- **Where:** `_Toy_80310B48`, `crates/melee-sim/src/game/ty/debug.rs` (`toy_editor_proc`, `editor_slot`).
- **Defect:** the editor (R held into the gallery at the debug ROM's level) lets its cursor reach 9, though it has nine classes (0 to 8): a count changed there reads and writes `values[9]`, the halfword past the editor's 0x18-byte heap block (the next block's header), and bounds it by `Toy_80304B94(9)`, whose `switch` has no case for 9 and returns the register it never set.
- **Effect:** with Y, X, the D-pad or the stick's x on the tenth line, the heap's next header is overwritten; its line is never printed, so nothing shows the count.
- **melee-hd:** the cursor goes to 9 as on a console; a count changed there stops the port (`unported`, `game::menus_audit`'s stops). The `gal-editor` session takes the cursor there and back without changing it.
- **Fix:** bound the cursor at 8.
- **Fix impact:** none in play: debug code.
- **Source:** `toy.c` (`_Toy_80310B48`, `Toy_80304B94`).

### The trophy screens' debug texts are removed through their statics

- **Where:** `_tyDisplay_8031B850`'s `DevText_Remove(&_tyDisplay_804D6F24)` and `_Toy_80311F5C`'s `DevText_Remove(&_Toy_sbss_804D6E98)` and `(&_Toy_sbss_804D6E9C)`, `crates/melee-sim/src/game/ty/collection.rs` (`coll_on_frame`), `ty/debug.rs` (`toy_debug_leave`).
- **Defect:** as [a closing menu's screen](#a-closing-menus-screen-removed-through-the-menus-own-pointer): `DevText_Remove` takes the link that points to the screen, and these pass the static that holds it, so the draw list keeps pointing to a screen first in it after it goes back on the free list.
- **Effect:** none observed: each is the scene's only screen, so the draw list's head names a free screen until the next scene sets the screens up again (`DevText_InitPool`), and the scene ends in the same tick.
- **melee-hd:** modeled (`devtext::Link::Held`); `coll-debug`, `gal-editor` and `gal-editor-start` compare the pool and both lists every tick.
- **Fix:** pass the draw list.
- **Fix impact:** none.
- **Source:** `tydisplay.c` (`_tyDisplay_8031B850`), `toy.c` (`_Toy_80311F5C`), `textdraw.c` (`DevText_Remove`).

### The collection's debug view frees a trophy's archive before its model

- **Where:** `_tyDisplay_8031BF34`, `crates/melee-sim/src/game/ty/collection.rs` (`coll_debug_model`).
- **Defect:** showing the next trophy, it gives the last one's archive back to the heap (`lbArchive_80016EFC`) and loads the next one's before `Toy_803087F4` frees the GObj whose model was loaded from the first: for that moment the model's joints point into freed blocks, which the new archive can take.
- **Effect:** none observed: freeing the GObj releases the joints and their objects without reading the archive's data, and nothing draws in between. `coll-debug` compares clean through each change with `--heap`.
- **melee-hd:** the same order.
- **Fix:** free the GObj first.
- **Fix impact:** none.
- **Source:** `tydisplay.c` (`_tyDisplay_8031BF34`).

### An effect the limiter refuses is counted all the same

- **Where:** `efLib_Create` (`eflib.c`), with `efLib_RemoveLast`; `crates/melee-sim/src/game/ef/eflib.rs` (`create`, `remove_last`).
- **Defect:** a counted effect (the spawns `efSync_Spawn`, `efAsync_Spawn` and `efAlt_Spawn` make below 0x4BA) adds itself to `efLib_EffectCount` before `HSD_ObjAlloc` gives it a block, and when the allocation returns null the count isn't taken back. The count comes down only as counted effects are destroyed, so each refused effect stays counted until the scene's next `efLib_Init`. Only the develop level's allocation limiter (`fn_UpdateObjAllocLimiter`, B and D-pad up) makes the allocation fail.
- **Effect:** with the effects' cap on, the count creeps up by one for each effect refused. Once it reaches 64, each counted spawn first destroys the oldest counted effects until fewer than 64 are counted (`efLib_RemoveLast`), so the match keeps fewer effects than its 64 from then on: in `m6-alloc-limiter/limiter-halt` Fox's blaster flashes are refused 63 times at a cap of two, after which 22 counted spawns find the count at 64 and destroy the oldest counted effect first, which leaves the new one room, so none is refused again. Were the count to reach 64 with no counted effect left to destroy (a refusal while uncounted effects fill the cap), `efLib_RemoveLast`'s assert ("can't remove no force effect!") would halt the console.
- **melee-hd:** modeled (`create` counts before its block's `try_alloc_stale`; `remove_last`'s assert stops by name, design call 7).
- **Fix:** count the effect after its block is allocated, or take the count back on null.
- **Fix impact:** develop level only; none on gameplay at the retail level, where no pool has a limit.
- **Source:** ssbm-rs's `efLib_Create` (`melee__ef__eflib.rs`); the `m6-alloc-limiter` sessions ([the oracle](oracle.md#sessions)).

### The Yoshiki Test's Init runs on every call and leaks what it made

- **Where:** `un_80301634`, `crates/melee-sim/src/game/hud/debug_card.rs` (`yoshiki_init`).
- **Defect:** Init is the page's first entry's callback and never tests what it's told, so it runs when the page is made (every entry is told so), and again on A, B or Start with the cursor on it. Each run allocates a new block for the slots' lists, a snapshot buffer (0x3E840 bytes), a 640 by 480 image (0x96000) and a sprite camera GObj from the scene's heap, and sets `un_804D6E08` to null without freeing the snapshot's sprite it named. Closing the page frees none of it either.
- **Effect:** each opening of the page, and each A, B or Start on Init, takes about 1.3 MB of the debug menu scene's heap until the scene ends; enough of them exhaust it and halt on `HSD_MemAlloc`'s assertion. The last snapshot's sprite stays drawn over the menus after the page closes or Init runs again, and the next SnapLoad0 draws a second one without freeing the first; every live sprite camera draws the sprites again. `yoshiki-basic` runs Init four times (the page made twice, A, and B closing the page) and shows two sprites at once.
- **melee-hd:** modeled; the six `yoshiki-*` sessions compare the heap with `--heap`.
- **Fix:** run Init only when the page is made, free the last sprite before forgetting it, and free the buffers, image and camera when the page closes.
- **Fix impact:** none in play: debug code.
- **Source:** `if_3004.c` (`un_80301634`, `un_803FD310`).

### The Yoshiki Test's snapshot entries trust their index

- **Where:** `un_80301964`, `un_80301A64` and `un_80301AD4`, `crates/melee-sim/src/lb/snap_read.rs` (`snap_entry_name`).
- **Defect:** SnapLoad0, SnapDelete0 and SnapSwap0 hand their index (0 to 127, set with left and right) to `lbSnap_8001E058`, `8001D5FC` and `8001D7B0` without comparing it with the snapshots SnapMount0 listed.
- **Effect:** an index past the last listed snapshot (any index on a card with none) halts the console on `lbsnap.c`'s assertion (`index < _p(slot)[chan].num`, line 410), as ssbm-rs's run of a full card shows. Before any listing the slot's result (8) refuses the entry harmlessly.
- **melee-hd:** the same assertion stops the port (a panic). No session asks past the listing.
- **Fix:** compare the index with `lbSnap_8001D394`'s count first.
- **Fix impact:** none in play: debug code.
- **Source:** `if_3004.c`, `lbsnap.c` (`lbSnap_FormatTime`).

### The Yoshiki Test's Load resets the save when the load is refused or fails

- **Where:** `un_80301840`, `crates/melee-sim/src/game/hud/debug_card.rs` (`yoshiki_entry`).
- **Defect:** Load hands `gmMainLib_8015FA34` whatever `lb_8001CBBC` answered, which resets every logical file of the save in memory unless the answer is 0 or 2: `lb_8001CBBC` refuses with 13 whenever the card's status isn't 0 (after Delete, with no card, on a full or broken card the memory card scene went on without, or once the card was swapped), and a load that fails answers its error.
- **Effect:** the records, trophies (a new first trophy drawn from the seed), name tags and options go back to a new save's, which the next save writes over the card's. At the debug ROM's level with `/develop.ini` each Load also runs HAL's debug unlock-all again, its special messages stamped with the time. `yoshiki-erase`, `-nocard`, `-full` and `-broken` each reset the save this way.
- **melee-hd:** modeled.
- **Fix:** reset only when the load ran and failed, or not at all from a debug entry.
- **Fix impact:** none in play: debug code.
- **Source:** `if_3004.c` (`un_80301840`), `gmmain_lib.c` (`gmMainLib_8015FA34`).

### The Yoshiki Test's Delete takes the card as gone

- **Where:** `un_803018BC`, `crates/melee-sim/src/game/hud/debug_card.rs` (`yoshiki_entry`).
- **Defect:** after deleting the save (`lb_8001CC4C`) Delete sets the card's status to 4 (no card) whatever the delete answered and with the card still in.
- **Effect:** until Create or a Load that reads the save sets it back, the game takes the card as gone: the save's writer drops every save (`lb_8001CC84` skips a status other than 0) and Load refuses and resets the save. `yoshiki-erase` shows both.
- **melee-hd:** modeled.
- **Fix:** set status 3 (going on without saving with a card in) when the delete went well, and leave it otherwise.
- **Fix impact:** none in play: debug code.
- **Source:** `if_3004.c` (`un_803018BC`).

### The gallery's Z view comes back from the close-up without its setup

- **Where:** `_Toy_8030B530`'s X in the close-up (state 2), `crates/melee-sim/src/game/ty/debug_view.rs` (`toy_z_view_proc`).
- **Defect:** the view's own way back (`_Toy_80309404`'s B) sets the return's steps (the interest's into `_Toy_804A26B8`, the distance's and pitch's into `_Toy_sbss_804D6E90` and `E94`) and hides the info board before it starts the return (state 3); the Z view's X starts it with neither, after putting the view back (`_Toy_80307828`). The ten frames of `_Toy_80308F04` then step the distance, pitch and interest by whatever the last return left (zero since power-on if none), and the info board the close-up showed stays up.
- **Effect:** the camera doesn't glide back from the close-up but jumps (or drifts by an older return's steps), and the info board's sprites stay over the view until the gallery is left (the Z view has nothing that hides them).
- **melee-hd:** modeled: the steps and the info board are state, kept from scene to scene. `gal-z` comes back once, with the steps at zero.
- **Fix:** set the steps and hide the info board as the view's B does.
- **Fix impact:** none in play: debug code.
- **Source:** `toy.c` (`_Toy_8030B530`, `_Toy_80309404`, `_Toy_80308F04`).

### The gallery's Z view edits the English table whatever table shows

- **Where:** `_Toy_803062EC`, `crates/melee-sim/src/game/ty/debug_view.rs` (`toy_param_edit`).
- **Defect:** the Z view writes each change into the English model table (`tyInitModelTbl`, `_Toy_sbss_804D6EC4`) and prints that entry, but the trophy is shown from the Japanese one (`tyInitModelDTbl`) where the language setting and the saved language differ and it has the trophy (`Toy_803060BC`).
- **Effect:** with the two languages differing, the text after a change shows the English entry while the model moved from the Japanese one's place, and the next time the trophy shows (`Toy_803087F4`) it and its text are back at the Japanese table's values, unedited. With them the same (as in every session), none.
- **melee-hd:** modeled (`datai_write` on the English entry, `toy_param` reading as the original).
- **Fix:** write the entry `Toy_803060BC` reads.
- **Fix impact:** none in play: debug code.
- **Source:** `toy.c` (`_Toy_803062EC`, `Toy_803060BC`).

### Z and R held into the gallery leave it with nothing to run

- **Where:** `Toy_Scene_OnEnter`, `_Toy_80311788` and `_Toy_803114E8`, `crates/melee-sim/src/game/ty/gallery.rs` (`toy_on_enter`), `ty/debug_view.rs` (`toy_z_text`), `ty/debug.rs` (`toy_editor`).
- **Defect:** both debug texts are screen 1: with Z and R held at the debug ROM's level, the Z view's text is made first, so the unlock editor's `DevText_Create(1, ...)` finds the id shown and fails; the editor then reports `*** Couldn't Open Debug Window2!` and returns without its GObj or process, and the gallery, which the editor opens when it's done, never starts.
- **Effect:** the scene has nothing that can end it: no gallery, no editor, no input read. The console has to be reset.
- **melee-hd:** modeled: the editor's block is allocated and nothing more runs; the scene idles as on a console. No session holds both.
- **Fix:** give the two texts different ids, or open the gallery when the editor's text fails.
- **Fix impact:** none in play: debug code.
- **Source:** `toy.c` (`Toy_Scene_OnEnter`, `_Toy_80311788`, `_Toy_803114E8`), `textdraw.c` (`DevText_Create`).

### Crazy Hand alone waits for Master Hand for good

- **Where:** `ftCh_TagRockPaper_Anim` (`ftcrazyhandtagrockpaper.c`), after his attack table's tag attacks (`ftCh_Wait1_0_Anim`'s `Squeezing1`, `Squeeze` and `Throw`, then `fn_8015AAC8`); `crates/melee-sim/src/game/ft/crazyhand/tag.rs` (`ch_tag_wait_anim`).
- **Defect:** at a tag attack's point he waits (state 0x180) until Master Hand starts the attack (`ftMh_Wait1_0_Anim`, once Master Hand's attack timer runs out with Crazy Hand waiting) or Master Hand is beaten (`ftBossLib_8015C2E0`) or out (`ftBossLib_8015C358`). With no Master Hand in the match neither test holds, and nothing else ends the wait.
- **Effect:** in a debug VS match with Crazy Hand and no Master Hand his table draws a tag attack in about one draw of five (its last row), and from then on he hovers at its point looping the wait for the rest of the match, attacking no more (`m6-crazy-hand/ch-probe` from field 4954, `ch-1p`). The single-player modes always field him with Master Hand.
- **melee-hd:** modeled.
- **Fix:** end the wait when there's no Master Hand (`ftBossLib_GetFighterGObj(Ft_Kind_MasterH)` null), or leave the tag attacks out of his draws then.
- **Fix impact:** changes debug VS matches with Crazy Hand alone; none in the single-player modes.
- **Source:** the decompilation's `ftCh_TagRockPaper_Anim`, `ftBossLib_8015C2E0` and `ftBossLib_8015C358`; `crates/melee-sim/src/game/ft/crazyhand/tag.rs`.

### All-Star's intro reads past its place table for the AllStar Enemy's last choices

- **Where:** `fn_80186F6C` (`gm_186E.c`, the intro's fighter's process), `crates/melee-sim/src/game/gm/intro_allstar.rs` (`intro_allstar_fighter_proc`).
- **Defect:** the process indexes `lbl_803D9498`, 28 places (an offset and a scale each), by the enter data's character, which the debug mode's AllStar Enemy (`onEnterIntroAllstar`, `un_80301C64`) sets from a choice of 34 (Captain Falcon to `ChKind_None`); its last six (the Female Wire Frame, Giga Bowser, Crazy Hand, Sandbag, Popo and none) read past the table, into the scene's symbol's string and the data after it.
- **Effect:** none observable in play: only the debug mode's state 7 enters the scene, and All-Star's own states never do. With those choices the fighter would take floats made of the string's bytes as its place and scale.
- **melee-hd:** stops by name (`All-Star's intro's place of character N`) for a character past the table; the 28 in it are modeled.
- **Fix:** bound the debug choice to the playable characters.
- **Fix impact:** none on gameplay (debug only).
- **Source:** `gm_186E.c` (`lbl_803D9498`'s 28 entries, `fn_80186F6C`), the debug menu's AllStar Enemy entry (`hud::debug_tables`, `max: 34`).

## Gameplay that reads the display pass

The game ticks on the pad alarm's 60.00 Hz while video runs at 59.94 Hz, so about once every 1,001 frames a round ticks twice and renders once ([the engine notes](engine.md#state-the-render-pass-writes)). State only the display pass writes is then a tick older on the second tick, and where gameplay reads it, the outcome depends on CPU timing rather than on the inputs. Slippi's online codes patch some of these as determinism fixes.

### A dropped fan lands or vanishes by a word it never sets

- **Where:** `itHarisen_UnkMotion8_Coll` (`itharisen.c`), the fan's collision after it's dropped; `crates/melee-sim/src/game/it/kinds/harisen.rs` (`coll8`).
- **Defect:** it lands when the item's `xD4C` is nonzero and is destroyed at the first floor when it's zero. `xD4C` is the shooting and swung items' ammo (the Ray Gun's, the Fire Flower's, the Super Scope's, the Star Rod's, the Lip's Stick's and the Hammer's, each set in its `Spawned`), and no fan code writes it. `Item_8026862C` takes the block from `HSD_ObjAlloc`, which doesn't clear it, so the fan reads whatever the block held before: an earlier item's ammo, or the bytes of what the heap held there.
- **Effect:** whether a fan a fighter drops (knocked out, grabbed, hit while holding it) stays or vanishes depends on the heap's history. In `m6-multiman/mh-15min-kongo` (tick 22580) the fan's block was carved from the freed shadow copy buffer of a Wire Frame that had left, so the word is a pixel of the shadows' texture as the GPU copied it; ssbm-rs's trace, made without its renderer, keeps the character select's archive word there (`04047FB4`, `MnSlChr.usd` at file offset 0x1CF48C; ssbm-rs's probe `research/m6-multiman-fan-xd4c`). On a console a shadow's pixels always land the fan: every byte of a fighter's shadow copy is nonzero ([the engine notes](engine.md#uninitialized-values), "A fan over the GPU's pixels"), but for the debug display's shadow volumes, which copy zeros; so do the results screen's players' images, opaque RGB5A3, under a VS match after them. Under Slippi's Dolphin, which keeps its copies on the GPU, the word is what memory held before the copy.
- **melee-hd:** modeled where the block's history is known (an earlier item's word, or the heap image's bytes), and over the copies known nonzero (`Src::Copied`): a fighter's shadow's and the results screen's RGB5A3 images, where the fan lands, and the debug volumes' zeros, the image's fill. Under the Slippi ruleset and in a replay's playback it reads the bytes from before the copy, as Slippi's Dolphin does (`Image::pre_copy_bytes`). Where the word holds another copy's pixels in vanilla (the magnifier's bubbles, Fountain of Dreams' reflection, Pokémon Stadium's screens, the 1P clear screen's and trophy fall's copies, Camera Mode's snapshot), it stops by name. No other item reads a `xD4C` it didn't set.
- **Fix:** clear `xD4C` at the item's creation, or test the fan's own state.
- **Fix impact:** whether a dropped fan stays; with a fix it would always vanish at the floor (or always land), which changes item play in every mode with items.
- **Source:** ssbm-rs's `local/research/m6-multiman-fan-xd4c/README.md`; `crates/melee-sim/src/game/it/kinds/harisen.rs` (`coll8`).

### Off-screen damage counts render-pass marks

- **Where:** `ftDrawCommon_80080E18` and `ftLib_UpdateScreenVisibility` (the fighter's render callback), `ifMagnify_802FBBDC`, read by `Fighter_procAnim`; `crates/melee-sim/src/game/ft/draw.rs` and `crates/melee-sim/src/game/hud/magnify.rs`.
- **Defect:** whether a fighter is off screen is decided in its draw callback against the camera, and the magnifier copies the previous pass's mark; `Fighter_procAnim` counts off-screen ticks from it and deals damage every `x7AC` of them.
- **Effect:** a doubled round while a fighter crosses the screen's edge moves the count's start or reset by a tick, so the damage lands a tick earlier or later, or once more or less; a widescreen code changes it too.
- **melee-hd:** modeled in the display pass (vanilla); the Slippi ruleset's BrawlOffscreenDamage (`Rule::OffscreenLimits`) tests the fighter's position against the stage's camera limits.
- **Fix:** test the position against fixed limits in logic, as Slippi's code does.
- **Fix impact:** changes off-screen damage timing in vanilla play; Slippi's ruleset already has it.
- **Source:** [engine notes, state the render pass writes](engine.md#state-the-render-pass-writes) (line 139).

### Pokémon Stadium's monitor tests a render-pass camera

- **Where:** `grStadium_801D32D0` (the monitor's close-up), reading the game camera's CObj that only `Camera_8002A4AC` in the display pass writes; `crates/melee-sim/src/game/gr/pokemon_stadium.rs`.
- **Defect:** the close-up asks whether its player's box stays in the camera's view, which logic sees a tick late (two on a doubled round's second tick); when it leaves, the monitor draws random numbers for its next mode.
- **Effect:** a doubled round as the box crosses the view's margin moves the mode change by a tick, and the random seed with it.
- **melee-hd:** modeled against the camera the display pass brought up to date; the Slippi ruleset's PSCameraIndependentMonitor tests fixed bounds (`gr::pokemon_stadium::zoom_keeps_player`), but still takes where the close-up copies from (`copy_x`, `copy_y`, what the monitor shows) through the same CObj, so a doubled round moves that by a tick under Slippi's rules too (watched by the display-phase tripwire since 2026-11-18: also taken through the other phase's view, a different origin counted into the playback note; after a pause and in the settling window each such read is counted, [the engine notes](engine.md#the-cameras-readers-after-a-pause)).
- **Fix:** test fixed bounds in logic.
- **Fix impact:** changes the random sequence in vanilla play on Pokémon Stadium; Slippi's ruleset already has it.
- **Source:** [engine notes, state the render pass writes](engine.md#state-the-render-pass-writes) (line 140).

### Opponents' direction counts fighters KO'd toward the screen

- **Where:** `ftLib_GetOpponentsDir` (through `ftLib_GetCameraBonePos`), read by Whispy, Green Greens and items' facing (`it_8026B684`); `crates/melee-sim/src/game/it/owner.rs` (`opponents_dir`).
- **Defect:** it counts every awake fighter's camera bone toward a side, dead ones included; a fighter KO'd toward the screen is placed by the render callback through the camera's inverse view matrix, so its bone follows the display pass. A tie draws `HSD_Randi(2)`.
- **Effect:** Whispy's blow direction (and the others') can depend on where the display pass last placed a KO'd fighter, and the tie's draw moves the seed.
- **melee-hd:** modeled; the Slippi ruleset's WhispyBlowDirFix leaves out fighters in motions up to 11 (Slippi 3.14's code set lacks it, so Whispy counts dead and sleeping fighters there as the original does).
- **Fix:** leave out dead and sleeping fighters, as Slippi's code does.
- **Fix impact:** changes Whispy's direction and item facing in vanilla play; Slippi's ruleset (3.16 on) already has it.
- **Source:** [engine notes, state the render pass writes](engine.md#state-the-render-pass-writes) (line 141); [the oracle](oracle.md) (line 137).

### Homing and nearest-opponent targeting through render-placed joints

- **Where:** `it_802B64FC` (Samus's homing missile) with `ftLib_FindNearestOpponentInDir`, and items using `ftLib_FindNearestOpponent`; `crates/melee-sim/src/game/it/kinds/samusmissile.rs`, `crates/melee-sim/src/game/it/owner.rs`.
- **Defect:** the missile turns toward the nearest opponent ahead through each fighter's camera bone, skipping only sleeping fighters, not dead ones; a fighter KO'd toward the screen has its root joint placed by the render callback from the camera, and `Fighter_procMap` puts it back at the position each tick at a later priority.
- **Effect:** a homing missile in flight while an opponent falls toward the screen can turn the other way on a doubled round's tick and fly on differently; with items on, the red shell, Like Like, Octorok, ReDead, Scizor and others are exposed the same way. Slippi doesn't patch it, so Slippi's peers can desync there.
- **melee-hd:** modeled (the joint placed in the display pass and read through the joints). Under Slippi's rules each such read is also computed with the other placement and a different outcome noted in the recording's metadata (`playbackNote`) and the player's log, the match playing on as the original's (design call 9 of [the Slippi ruleset](slippi-ruleset.md), `live::DisplayPhase`).
- **Fix:** target from logic positions, and skip dead fighters.
- **Fix impact:** changes homing in those rare cases; breaks replay and Slippi compatibility there.
- **Source:** [engine notes, state the render pass writes](engine.md#state-the-render-pass-writes) (line 145).

### Onett's cars read the render-pass camera

- **Where:** `grOnett_801E43E0` (the car's process) reading the CObj through `Camera_800307D0`, `crates/melee-sim/src/game/gr/onett.rs` (`proc_cars`).
- **Defect:** the car takes the camera's view edges from the CObj the display pass writes; when a car passes the view's right edge with a fighter on the ground, it draws `HSD_Randi(3)`, honks and sets `stage_info.x740`, which the computer player's car avoidance and the camera read.
- **Effect:** a doubled round as the edge passes the car moves that by a tick.
- **melee-hd:** modeled: the car reads the CObj the display pass keeps (`camera::ground_span`). Under Slippi's rules each decision through the edges is also taken with the view of the display pass's other phase and a different outcome noted in the recording's metadata (`playbackNote`), the match playing on as the original's (design call 9 of [the Slippi ruleset](slippi-ruleset.md), `live::DisplayPhase`); after a pause every such decision is noted, as the camera is off playback's course ([Slippi's defects](slippi-bugs.md#a-paused-matchs-recording)).
- **Fix:** take the edges from logic state.
- **Fix impact:** changes Onett's random sequence and car timing.
- **Source:** [engine notes, state the render pass writes](engine.md#state-the-render-pass-writes) (line 146).

### Kongo Jungle 64's birds start from the render-pass camera

- **Where:** `stageGObj2_GObjProc@802100FC` (the birds' process, groldkongo.c:482) reading the CObj through `Camera_800307D0`, `crates/melee-sim/src/game/gr/kongo_jungle_64.rs` (`proc_birds`).
- **Defect:** the birds' flight starts at the camera's view edge (where it lies past 200 from the stage's centre) taken from the CObj the display pass writes, not from the camera's logic state.
- **Effect:** a doubled round as the birds set off with the camera far back starts them at the edge of the view a tick older: the background's birds fly a little to one side. Nothing gameplay reads them (the random draws around the read are made whichever view, and only the display pass reads the joint), but a whole-state comparison between peers or with a replay's playback sees the joint differ.
- **melee-hd:** modeled: the birds read the CObj the display pass keeps (`camera::ground_span`). Under Slippi's rules each start is also made with the view of the display pass's other phase and a different start noted in the recording's metadata (`playbackNote`), the match playing on as the original's (design call 9 of [the Slippi ruleset](slippi-ruleset.md), `live::DisplayPhase`); after a pause every start is noted, as the camera is off playback's course ([Slippi's defects](slippi-bugs.md#a-paused-matchs-recording)).
- **Fix:** take the edges from logic state (`Camera_800307D0` over the camera's transform).
- **Fix impact:** none on gameplay; the birds' starting place could change by a tick of camera motion, which only a state comparison sees.
- **Source:** [engine notes, state the render pass writes](engine.md#state-the-render-pass-writes).

### Dream Land 64's clouds and stars start from the render-pass camera

- **Where:** `grOldPupupu_80210D10` (the flights' process, groldpupupu.c:388) reading the CObj through `Camera_800307D0`, `crates/melee-sim/src/game/gr/dream_land.rs` (`proc_flights`).
- **Defect:** a flight of one or three clouds or stars starts 50 past the camera's view edge (or past 200 from the stage's centre where the edge is nearer), the edge taken from the CObj the display pass writes.
- **Effect:** a doubled round as a flight sets off with the camera far back starts it from the edge of the view a tick older, a little to one side. Nothing gameplay reads the flyers (the flight's random draws are made whichever view, and only the display pass reads their joints), but a whole-state comparison between peers or with a replay's playback sees them differ. Dream Land is a tournament stage.
- **melee-hd:** modeled: the flights read the CObj the display pass keeps (`camera::ground_span`). Under Slippi's rules each start is also made with the view of the display pass's other phase and a different start noted in the recording's metadata (`playbackNote`), the match playing on as the original's (design call 9 of [the Slippi ruleset](slippi-ruleset.md), `live::DisplayPhase`); after a pause every start is noted, as the camera is off playback's course ([Slippi's defects](slippi-bugs.md#a-paused-matchs-recording)).
- **Fix:** take the edges from logic state.
- **Fix impact:** none on gameplay; the flights' starting places could change by a tick of camera motion, which only a state comparison sees.
- **Source:** [engine notes, state the render pass writes](engine.md#state-the-render-pass-writes).

### A sprite's palette object keeps bits from its block

- **Where:** `HSD_SObjLib_803A477C` (sobjlib.c) calling `GXInitTlutObj` on the sprite's own `x70_tlutobj` (a sprite with a palette), and `HSD_SObjLib_803A4A68`'s `GXLoadTlut`; `crates/melee-sim/src/game/export.rs` (`sobj`, the heap's image).
- **Defect:** the same as [the stack palette's](#a-palette-loads-address-goes-out-with-bits-from-the-stack): `GXInitTlutObj` sets only the low 21 bits and the top byte of `loadTlut0`, and the sprite's block comes uncleared from `HSD_ObjAlloc` (`HSD_SObjLib_804D10E0`), so bits 21 to 23 and the two padding bytes after `numEntries` keep what the block held (a previous scene's bytes), and `GXLoadTlut` sends the word.
- **Effect:** none observable, for the same reasons: a palette load reads only the address field.
- **melee-hd:** the heap's image keeps those bits as the block held them (the sprite's layout writes the fields `GXInitTlutObj` sets); the renderer sends 0 there, as for the stack's object.
- **Fix:** clear `loadTlut0` before setting its fields.
- **Fix impact:** none.
- **Source:** the decompilation's `HSD_SObjLib_803A477C` (sobjlib.c:176); `crates/melee-sim/src/game/export.rs` (`sobj`).

### Classic's first stage takes its color kind from before its table

- **Where:** `gmClassic_801B3A34` and `gmClassic_801B3B40` (`gmclassic.c`, a Classic stage's match and its exit), `crates/melee-sim/src/game/gm/classic.rs` (`classic_enter_vs`, `classic_exit_vs`).
- **Defect:** both index `gm_804908A0` (the stages' results, 1 lost or 2 won) by the stage's number minus one, so the first stage reads and writes the byte before the table: the last byte of `gmClassicIntroDataBuffer` (`0x8049089F`, the intro's enter data's padding), which nothing else writes.
- **Effect:** the first stage's match takes that byte as its color kind (`gm_8017CE34`'s last argument: the rules' `xA`, 0, 3 or 2): 0 in a power-on's first run, then whatever the last run's first stage left (1 or 2), so a later Classic run's first match starts with the rules' `xA` at 3 or 2. The intro copies the byte too (`lbl_8047368C`'s padding), which nothing reads.
- **melee-hd:** modeled: the first stage reads and writes the intro data's last byte (`m6-intros/classic-win`).
- **Fix:** give the first stage its own entry (or skip the read and write for it).
- **Fix impact:** a later run's first match's rules' `xA`; gameplay.
- **Source:** `gmclassic.c` (`gmClassic_801B3A34`: `gm_804908A0[(u16) gm_8017BE84(arg0->id) - 1]`); ssbm-rs's port (`melee__gm__gmclassic.rs`).

## Latent defects

Defects no game data or code reaches in play. For each, the effect is none observable, the fix is a guard or a defined value, and a fix changes nothing in play. melee-hd stops (panics, or reports an unported case) or counts a stale read where the original would go wrong, so a case that turns out reachable can't pass unnoticed.

| Defect | Where | What goes wrong | Source |
| --- | --- | --- | --- |
| A horde's joiner when five are in | `fn_80181C80` (`gm_181A.c`), `game/gm/multi_man.rs` (`multi_man_join`) | The count of opponents in writes the free slot to its stack slot (`sp38`) only for a slot it doesn't count, so with all five in it's never written, and an entry that lets more than five in would take a slot from that unset word; every entry of `GmKumite.dat`'s six tables lets in at most five (`x4`), so the join never runs then | `crates/melee-sim/src/game/gm/multi_man.rs` (`multi_man_join` panics) |
| A horde opponent's island pick | `ftCo_800A8940` (`ftCo_0A01.c`), `game/ft/cpu_ai.rs` (`cpu_to_other_island`) | Computer kind 24's pick of another island sums the widths of the islands that pass `ftCo_800A2718`'s safety test, but draws over a second pass that skips the test; the island it keeps (r31) is written only when the draw picks one, so a pass that picked none would take its caller's r31 and the list's end (r27, null) for the spot. The second pass takes every island the first did, so its sum reaches the first's total by its last island and an island is always picked; the unsafe islands only shift the odds (a safe island past them is picked less, an unsafe one sometimes) | `crates/melee-sim/src/game/ft/cpu_ai.rs` (`cpu_to_other_island` stops by name) |
| 15-Minute Melee's trophy given twice | `gm_80173C70` (`gm_1736.c`), `game/gm/multi_man.rs` (`multi_man_trophies`) | A won 15-Minute Melee gives trophy 0x50 (`fn_80172C78`) twice, once before and once after 100-Man Melee's four-minute check; the second finds it given and does nothing | `crates/melee-sim/src/game/gm/multi_man.rs` (`multi_man_trophies`) |
| A human Crazy Hand's slam tag | `ftCh_Init_80156AD8` (`ftcrazyhandwait10.c`), `game/ft/crazyhand/wait.rs` (`ch_human_attack`) | Y and left on port 4's pad set his next attack to `ftMh_MS_Slam` and glide him to its point to wait for Master Hand (`fn_8015AAC8`), but Master Hand's tag switch (`ftMh_Wait1_0_Anim`, `ftMh_MS_341_80150894`) only sets a point for the slam and starts nothing, so he waits for good though Master Hand is there; only a human-played Crazy Hand reaches it, which no setup makes (the hands are bosses or computers) | `crates/melee-sim/src/game/ft/crazyhand/wait.rs` (`ch_human_attack`); `crates/melee-sim/src/game/ft/masterhand/wait.rs` (`mh_tag_attack`) |
| Classic's intro's opponents tested by their teammates' characters | `fn_80185F5C` (`gm_1832.c`), `game/gm/intro.rs` (`intro_easy_enemies`) | Each opponent is made only when the player's side's character in its place (`xF1[i]`) isn't none, not its own (`xF4[i]`); every stage with more opponents than the player has teammates gives the player allies to match (`fn_8017DE54`), so each place tested holds a character | `gm_1832.c` `fn_80185F5C` (ported, the same test) |
| Classic's intro's opponents' names' first scale | `fn_801861B8` (`gm_1832.c`), `game/gm/intro.rs` (`intro_easy_names`) | Adds 340 to the opponents' names' first width scale as to their x; the names are blank until the screen's sixth tick sets them and their scale again (`fn_80160DE8`), so nothing shows the first | `gm_1832.c` `fn_801861B8` (ported, the 340 kept) |
| A single-player list read past its end | `fn_801695BC` (`gm_16A2.c`), `game/gm/opponents.rs` (`shuffle_costumes`) | The neighbours' swap starts at the costumes' list's second entry without checking the first, so a setup of no joiners (the list's end at entry 0) reads the bytes after the end until one is -2; every setup passes a count of one or more | `crates/melee-sim/src/game/gm/opponents.rs` (`at` stops past a list) |
| A light with no position | `setup_infinite_lightobj`, `setup_point_lightobj`, `setup_spot_lightobj` (lobj.c), `hsd/display.rs` | `HSD_LObjGetPosition` writes nothing for a light without a position WObj, and the setup transforms the stack vector it never set into the GX objects' position. The lights the game sets up have one: every infinite, point and spot light descriptor in every archive on the disc has a position WObj (509, 328 and 20 of them); of the executable's own descriptors that milestone 5's scenes load, the debug menu's infinite light (`if_2FF2.c`'s `light1`) has none but is neither diffuse nor specular, so `HSD_LObjSetupInit` passes it over before any setup; Adventure's static point lights (`grPushOn_803E7B74`, `grPushOn_803E7B90`, `grshrineroute.c`'s two) get one from `HSD_LObjSetPosition` right after loading; and no code takes a light's position WObj away. melee-render puts such a light at the origin rather than at what melee-sim left: neither is the stack's word, and nothing reaches it | `crates/melee-sim/src/hsd/display.rs` (`init_pos`, `GxLight::stale_pos`: the heap's image leaves the position unknown); `hsd::lobj`'s tests `lights_on_the_disc` and `executable_lights` (the proof, against the disc); [the player](player.md), **Spot lights** |
| A singular view's inverse | `HSD_CObjGetInvViewingMtxPtrDirect`, `hsd/cobj.rs` | `PSMTXInverse` leaves the matrix as it was when the view is singular, so a matrix allocated just then keeps its block's bytes; only a view never built (zero) is singular | `crates/melee-sim/src/hsd/cobj.rs` (`inv_viewing_mtx_direct`); `hsd/export.rs` (`cobj`: an all-zero inverse stays unknown in the heap's image) |
| IK with the effector on the chain's root | `resolveIKJoint1`, `hsd/jobj.rs` | Reads two registers and two stack vectors it never set; no joint on the disc has an IK role | [engine notes](engine.md#uninitialized-values) (line 52); `crates/melee-sim/src/hsd/jobj.rs:1573` |
| A cutscene motion file another motion names | `ftMr_Init_GetMotionFileString`, `ftLg_Init_GetMotionFileString`, `ftKb_Init_GetMotionFileString`, `ftGk_Init_GetMotionFileString`, `game/ft/demo.rs` (`motion_symbol`) | Their switches set the table's index only for their cutscenes' motions (9 and 10, 11 and 14, 15), and index the table with the unset register otherwise; `ftDemo_SetArchiveData` asks only for those (`Player_80036E20`'s 4 to 8) | `crates/melee-sim/src/game/ft/demo.rs` (`motion_symbol` panics) |
| A demo pose a kind's callback doesn't know | `ftMr_Init_UnkDemoCallbacks0`, `ftLg_Init_UnkDemoCallbacks0`, `ftKb_Init_UnkDemoCallbacks0`, `ftGk_Init_UnkDemoCallbacks0`, `game/ft/demo.rs` (`cutscene_anims`) | Each sets the demo animations' range only for its cutscene poses, and `ftDemo_CreateFighter` reads the range from its unset stack slots otherwise; the cutscenes make each kind only in its poses | `crates/melee-sim/src/game/ft/demo.rs` (`cutscene_anims` panics) |
| The race's lights without a position, or fewer than three | `grPushOn_80218888`, `gr/race_to_the_finish.rs` (`proc_lights`) | Measures each kept light's distance from `HSD_LObjGetPosition` without its answer, so a non-ambient light without a position WObj would leave the stack vector it never set; and reads the second and third nearest lights whatever the count, past the counted entries with fewer than three. The race's fighter lights all have positions, and there are ten | `crates/melee-sim/src/game/gr/race_to_the_finish.rs` (`position_of`, the count's assertion) |
| The Home-Run Contest's labels' camera off a non-perspective game camera | `fn_8021EB10` (grhomerun.c), `game/gr/home_run_contest.rs` (`homerun_text_camera_render`) | Copies the game camera's field of view and aspect with `HSD_CObjGetPerspective`, which writes nothing for a camera of another projection, then sets its own perspective from the two stack floats it never set; the game camera is always a perspective | `crates/melee-sim/src/game/gr/home_run_contest.rs` (`homerun_text_camera_render` stops) |
| A trophy field past the last | `Toy_803060BC` (toy.c), `game/ty/mod.rs` (`toy_param`), `game/gm/trophies.rs` | Its switch on the field has no default, so a field past 8 returns whatever its caller left in `f1`; every caller passes 0 to 8 (the Bowser cutscenes and the game over 0 to 5 for the stand's placement, the trophy screens 6 to 8) | `crates/melee-sim/src/game/ty/mod.rs` (`toy_param` asserts its fields); ssbm-rs ports the cutscenes' entries (`vi1201v1_Scene_OnEnter`, `vi1201v2_Scene_OnEnter`, `vi1202_Scene_OnEnter`) from their machine code for it |
| The adventure's Icicle Mountain's fields' ids and indices | `grIceMt_801F686C`, `gr/icicle_mountain.rs` (`on_init`, `field_id_at`) | The setup picks the three fields after its list's first two by comparing the list's entries, which are indices into `icemt_field`, with the table's map ids, and then indexes `icemt_field` with the ids it picked; an id of 6 would read past the table into `grIm_803E40B0`. With the disc's list (indices 0 to 4 in turn) the picks are ids 2, 3 and 4, which index the table within it and happen to give the heights of the fields the list puts third to fifth | `crates/melee-sim/src/game/gr/icicle_mountain.rs` (`field_id_at` panics past the table) |
| Event 21's sleeping count with a partner gone | `gm_801BD46C` (gmevent.c), `game/gm/event.rs` (`event_asleep_proc`) | Counts the two computer Ice Climbers asleep by each one's second fighter (`Player_GetEntityAtIndex(i, 1)`) and tests `ftLib_IsSleeping_8008731C`'s answer only where there is one, but adds to the count by the answer's register (`var_r30`) either way: with Nana gone for the first, it reads what the register held before the loop; with her gone for the second, the first's answer counts again. The process is called straight from `HSD_GObj_RunProcs` (`blrl`), and r30 there is the low word of the scheduler's skip mask, which it loads at its start (`lwz r30, 0x4(r3)` from `HSD_GObjLibInitData`'s mask pointer, 0 with none) and keeps through the pass | `gmevent.c`'s `gm_801BD46C`; melee-hd starts the count's answer at the low word of the skip mask the pass read (`World::skip_links`, set just before `run_procs` and unchanged through it); `ck03-ev21` (task 25's session of Event 21, stood through) compares clean to its end, and whether a Nana is out in it isn't probed |
| A score cap that can't apply | `gm_801BC4F4` (gmevent.c), `game/gm/event.rs` (`event_success`) | Caps a KO event's score with `if (score > -1) score = -1`, an unsigned compare with 0xFFFFFFFF that never holds, so the cap does nothing; the count is at most the KOs of five players | `crates/melee-sim/src/game/gm/event.rs` (`event_success`), the cap left out with this comment |
| Quakes of another kind | `Camera_RequestQuake`, `game/camera.rs` | Never sets the length and stores the epicenter argument's register (its address); no caller passes such a kind | [engine notes](engine.md#uninitialized-values) (line 53); `crates/melee-sim/src/game/camera.rs:1382` |
| The cutscene camera's fourth transition kind | `script_progress`, `game/camera.rs` | Leaves the ratio unset (a register its caller left); no code sets the kind | `crates/melee-sim/src/game/camera.rs:2865` |
| The rumble screen's name rows on an empty slot | `mnVibration_CreateNameRow`, `game/mn/vibration.rs` | A row's slot is the scroll plus the row, not the row's name: with a gap among the save's names, `GetNameText` hands `HSD_SisLib_803A6B98` a null format. The game keeps names packed (`DeleteName` moves them up), so only an edited save could leave a gap | `crates/melee-sim/src/game/mn/vibration.rs` (`vibration_name_row`) |
| An overflowing substep count | `mpColl_80043754`, `mp/coll/mod.rs` | Returns a register its caller left when a move over about 10¹⁰ units runs no substep | [engine notes](engine.md#uninitialized-values) (line 64) |
| No logged hit above -1 knockback | `ftColl_8007A06C`, `game/ft/attack.rs`; `it_80270E30`, `game/it/coll.rs` | Leaves the index it reads uninitialized when every knockback is NaN or -1 and below | [engine notes](engine.md#uninitialized-values) (line 69); `crates/melee-sim/src/game/it/coll.rs:647` |
| Stages without spawn points | `Ground_801C2D24`, read by `Stage_80224E64` and `fn_80167638`; `game/gr/ground.rs`, `game/gm/vs.rs` | Leaves its vector alone (and adds into its out parameter for combined points) when the stage lacks the point; every VS stage has them | [engine notes](engine.md#uninitialized-values) (line 78); `crates/melee-sim/src/game/gr/ground.rs:207` |
| A string ending in a lead byte | `HSD_SisLib_803A67EC`, `hsd/sis.rs` | Reads past a string that ends in a Shift-JIS lead byte; the game's strings end in whole characters | [engine notes](engine.md#uninitialized-values) (line 91) |
| An output that ends exactly at its room | `hsd_803B3398` and `hsd_803B46D4` (HAL's JPEG writer), `hsd/jpeg.rs` | A block of bytes is refused unless it ends before the output's end (`<` where `<=` would do), so an image that would fill the room exactly is dropped as too big; the snapshot's room is 256,000 bytes, and the frames compressed in the sessions took up to 248,093 | `crates/melee-sim/src/hsd/jpeg.rs` (`Encoder::bytes`, `jfif`) |
| The character select's setup's return value | `mnCharSel_802640A0`, `game/mn/charsel/mod.rs` (`charsel_setup`) | Returns an `int` it never sets: r3 holds the last call's result (`lbAudioAx_80023F28`'s, the screen's song) as it returns. Its two callers, the scene's entry and the rules' way back (`mn_8022F4CC`), drop it; ssbm-rs's transliterations note both | ssbm-rs's `melee__mn__mncharsel.rs` and `melee__mn__mn_22EC.rs` (the transliterations' notes) |
| The sound test's category checks | `lbAudioAx_80023968` and `lbAudioAx_80023A44`, `lb/audio/sound_test.rs` | Guard a category and a sound with `arg0 < 0 && arg0 >= 30` and `arg1 < 0 && 0x83D60 <= arg1`, which no value passes, so an out-of-range category reads past `lbAudioLoadData`'s table; the sound test passes only categories 0 to 29 and sounds of their lists | `lbaudio_ax.c` (`MUST_MATCH`) |
| Character-specific effect spawns for another character | `efSync_Spawn`, `game/ef/sync.rs` | Case 0x501 reads Peach's part 85, past a shorter parts table, and action-state callbacks read the character's `mv` words | [engine notes](engine.md#uninitialized-values) (line 59) |
| The approach's roll with no target | `ftCo_800AB224` calling `ftCo_800BA2E8`, `game/ft/cpu_move.rs` | Passes the target on unchecked after its own null test, so with no target and `xF8_b6` set the roll reads a fighter at address 0; the VS decision sets the target on every frame it sets `xF9_b1`, which the approach needs, and nothing before the walk clears it | `crates/melee-sim/src/game/ft/cpu_move.rs:664` |
| Unown's swarm from an edge past the four | `it_802CED54`, `game/it/kinds/unknown.rs` | Spawns the swarm from an uninitialized stack vector when the edge index (`+0x84`) is outside 0 to 3; `it_802CE8D0` always sets it | `crates/melee-sim/src/game/it/kinds/unknown.rs:305` |
| Judgement's roll past its sums | `ftGw_SpecialS_GetRandomInt`, `game/ft/gamewatch/special_s.rs` | Returns a register it never set when the roll isn't below any running sum; a roll below their total always is | [engine notes](engine.md#uninitialized-values) (line 90) |
| Falcon Kick's flame in another state | `ftCa_SpecialHi_800E3EAC`, `game/ft/captain/special_lw.rs` | Reads a register and a stack word it never set outside the kick's two states; only those states call it | `crates/melee-sim/src/game/ft/captain/special_lw.rs:24` |
| The play time's cap | `gm_GetPlayTime`, `game/mn/count.rs` | Caps the VS and single-player times' sum at `u32::MAX` by testing whether the sum is over it, which a wrapped sum never is: past 2^32 seconds (136 years) it wraps | `gm_1601.c`'s `gm_GetPlayTime`; `crates/melee-sim/src/game/mn/count.rs` (`count_row_number`) |
| A statistic past the table | `mnDiagram2_GetStatValue`, `mnDiagram2_GetAggregatedFighterRank`; `game/mn/diagram2.rs` | Return or use a register they never set for a statistic outside 0 to 23 (or 0x15 to 0x17); the pages only ask for those | `crates/melee-sim/src/game/mn/diagram2.rs` (`stat_value`, `aggregated_rank`) |
| A ranking past the unlocked characters | `mnDiagram3_PopulateRankings`, `game/mn/diagram3.rs` | A rank past the unlocked characters is 25, whose records (`GetPersistentFighterData(25)`) lie past the 25 characters'; at least 14 are always unlocked and the page ranks five | `crates/melee-sim/src/game/mn/diagram3.rs` (`d3_rankings`) |
| A special message the table doesn't have | `un_802FE3F8`, `game/hud/prize.rs` | Leaves its string unset for a message outside 0 to 65; every caller asks for one of those | `crates/melee-sim/src/game/hud/prize.rs` (`message_strings`) |
| A walk's animation outside the walk | `ftWalkCommon_800DFDDC`, `game/ft/co/ground.rs` | Leaves the rate in `f31` from its caller for a state that isn't one of the walk's three | `crates/melee-sim/src/game/ft/co/ground.rs:243` |
| A Corneria talk of five lines | `grCorneria_801E2598`, `game/gr/corneria.rs` | Reads the next talk's first line past a talk's five; no talk in the table has five lines | `crates/melee-sim/src/game/gr/corneria.rs` (`talk_has_line`) |
| Venom's Arwings held still | `grVenom_80205F30`, `game/gr/venom.rs` | Tests a flag (`grVe_804D6A3C`) nothing writes, so the Arwings never hold; Corneria's counterpart holds them before the start | `crates/melee-sim/src/game/gr/venom.rs` (`FROZEN`, read through `ARWINGS.frozen` by the shared `corneria::proc_arwing`) |
| Dancing Blade's switch from another state | Marth's side special switches, `game/ft/mars/special_s.rs` | Leaves the state it changes to unset | `crates/melee-sim/src/game/ft/mars/special_s.rs:219` |
| No surface touched | `it_80276CEC`, `game/it/maplib.rs` | Stores an unset register as the surface | `crates/melee-sim/src/game/it/maplib.rs:365` |
| Stadium's screen without its texture | `grStadium_801D1290`, `game/gr/pokemon_stadium.rs` | Leaves its stack slot as it was when no texture is found; one always is | `crates/melee-sim/src/game/gr/pokemon_stadium.rs:309` |
| Stadium's monitor weights leaving no mode | `grStadium_801D2A60`, `game/gr/pokemon_stadium.rs` | Draws until the mode differs from the current and last ones, forever if the weights leave none that can | `crates/melee-sim/src/game/gr/pokemon_stadium.rs:1004`; [engine notes](engine.md#players-codes) (line 273) |
| A damage display that isn't one | `ifStatus_802F4EDC`, `game/hud/status.rs` | Reads a null display | `crates/melee-sim/src/game/hud/status.rs:342` |
| Peach's Castle's path draw with no path left | `grCastle_801CE054`, `game/gr/peachs_castle.rs` | Takes the first entry of a stack array it never filled when all nine Bullet Bill paths are among the last three flown; only three are ever recorded | `crates/melee-sim/src/game/gr/peachs_castle.rs` (`pick_path`) |
| A sound command's pan direction past 3 | `ftAction_80072320`, `game/ft/commands.rs` | Passes what `f31` holds | `crates/melee-sim/src/game/ft/commands.rs:973` |
| PK Flash of another kind | `itNesspkflash_UnkMotion0_Anim`, `game/it/kinds/nesspkflash.rs` | Reads a register it never set | `crates/melee-sim/src/game/it/kinds/nesspkflash.rs` (`owner_holding`) |
| The main menu's light color for a list past the table | `mn_8022C010`, `mn_8022BFBC` (inlined in `fn_8022C128`, `mn_8022C304`), `game/mn/main.rs` (`light_color`) | A list kind past 0x21 falls out of the switch and returns its own number as the color group, and a group past 4 returns its own number as the color's address (inlined, a callee-saved register its caller left); every list the menu reaches is in the table | `crates/melee-sim/src/game/mn/main.rs` (`light_color`) |
| A leaving list's process in another state | `fn_8022AF10`, `game/mn/main.rs` (`list_leave_proc`) | Leaves its animation loop pointer unset for a state other than the two it's set up for; only those two hand a list to it | `crates/melee-sim/src/game/mn/main.rs` (`list_leave_proc`) |
| An idle list without a description | `fn_8022AFEC`, `game/mn/main.rs` (`list_proc`) | Writes the description's `hidden` byte through a null pointer (address 0x4D) when an idle list has no description; every list the menu makes has its strings | `crates/melee-sim/src/game/mn/main.rs` (`list_proc`) |
| A fixed handicap of 0 | `gm_80167BC8`, `game/gm/vs_mode.rs` (`apply_menu_rules`) | Reads the handicap table one entry before its start (`handicap - 1` as an unsigned index); the menus set handicaps 1 to 9 | `crates/melee-sim/src/game/gm/vs_mode.rs` (`apply_menu_rules`) |
| Kirby's aerial Thunder Jolt for another copy | `ftKb_PkSpecialAirN_Anim`, `game/ft/pikachu/special_n.rs` (`pk_special_air_n_anim` with Kirby's `KindFrom::Copy`) | Takes the landing lag from `f31`, which its caller left, for a copy other than Pikachu's or Pichu's; only those two copies enter the state (ssbm-rs transliterates the function from its machine code for it) | `crates/melee-sim/src/game/ft/pikachu/special_n.rs:162` |
| Held needles of another kind | `it_802B18B0`, `game/it/kinds/seakneedleheld.rs` | Shows as many needles as a count it never set for a kind other than Sheik's and Kirby's copy's; only those two make them | `crates/melee-sim/src/game/it/kinds/seakneedleheld.rs:63` |
| Sheik's chain with no link out | `it_802BC080`, `game/it/kinds/seakchain.rs` | Stores a register its caller set (`env_flags`) when its loop doesn't run | `crates/melee-sim/src/game/it/kinds/seakchain.rs:634` |
| The chain's, the string's and the yo-yo's line-ups with no link out | `it_802BCB88`, `it_802C3520`, `it_802BFAFC`, `game/it/kinds/strand.rs` (`line_up`) | Walk from the hand's link toward the tip for the first link out without a null test, so with every link in they read through a null link; their states line up only with a link out (the tip, or the last link a draw-in keeps) | `crates/melee-sim/src/game/it/kinds/strand.rs` (`line_up` stops by name) |
| A floor probe that misses | `ftCo_800DC920`, `game/ft/co/grab.rs` | Leaves the offset a stack word it then compares | `crates/melee-sim/src/game/ft/co/grab.rs:503` |
| Rumble scripts | `HSD_PadRumbleInterpret1`, `input/rumble.rs` | Reads through a null pointer for a loop end before any loop start, and spins forever on opcodes 6 and 7 or a command that doesn't wait; no script in the game has these | `crates/melee-sim/src/input/rumble.rs:115`; `tools/leaf-check/tests/leaf/rumble.rs:64` |
| Particle commands past their tables | `hsd_8039930C` and the bank lookups, `hsd/particle.rs` | A texture group past the bank's table takes an unrelocated word for an address; a point joint past the table reads the particle links as joints; a callback index faults on the null `psCallback` | `crates/melee-sim/src/hsd/particle.rs:236`, `:850`, `:1602` |
| A tornado particle without a generator | `calcTornadoLastPos`, `melee-render/src/hsd/psdisp.rs` | Reads a null generator's position | `crates/melee-render/src/hsd/psdisp.rs:181` |
| Shape weights out of range | `PObjUpdateFunc`, `hsd/pobj.rs` | Writes past the weights for a channel out of their range | `crates/melee-sim/src/hsd/pobj.rs:582` |
| A Big Blue platform callback on another joint | `fn_801E8560`, `game/gr/big_blue.rs` | Reads the joint's index, which it never set, for a joint other than 0 to 2, and pushes the platform past the three when none has that index; only joints 0 to 2 take the callback, and the platforms' indices are 0 to 2 | `crates/melee-sim/src/game/gr/big_blue.rs:1308` |
| A Big Blue road piece without its joints | `grBigBlue_801EB004`, `game/gr/big_blue.rs` | Its asserts read the start and end joints it hasn't looked up when an earlier joint is missing; every piece's joints exist | `crates/melee-sim/src/game/gr/big_blue.rs:1827` |
| A texture's LOD bias animated | `TObjUpdateFunc`, `hsd/tobj.rs` | Writes the bias into the loaded LOD descriptor every TObj from it shares; no animation has the channel | `crates/melee-sim/src/hsd/tobj.rs:538` |
| Cameras without their parts | `makeProjectionMtx`, `HSD_CObjSetupViewingMtx`, `HSD_CObjSetRoll`, `hsd/cobj.rs` | Another projection type returns the caller's `r31`; a dirty view without an eye or interest builds from uninitialized stack and writes through a null WObj; a roll without an eye vector sets the up vector from uninitialized stack | `crates/melee-sim/src/hsd/cobj.rs:337`, `:358`, `:613` |
| A light id that isn't one | `HSD_LightID2Index`, `hsd/lobj.rs` | Asserts and returns an uninitialized index | `crates/melee-sim/src/hsd/lobj.rs:257` |
| An effect from an unloaded file | `ef::desc`, `game/ef/mod.rs` | Reads low memory for the descriptor | `crates/melee-sim/src/game/ef/mod.rs:532` |
| Waiting for banks nothing loads | `lbAudioAx_80027648`, `lb/audio.rs`; `HSD_SynthSFXBankDeflagSync`, `audio/bank.rs` | Waits, or spins with no wait point, forever | `crates/melee-sim/src/lb/audio.rs:1372`; `crates/melee-sim/src/audio/bank.rs:490` |
| The background flash's color commands | `fn_80021C80` with `fn_80021C18`, `lb/bgflash.rs` | `fn_80021C18` takes the owner's commands and does nothing, so a script with one would stay on it forever | `crates/melee-sim/src/lb/bgflash.rs:363` |
| `expf` and `powf` on large or NaN inputs | `expf`, `math.rs` | The series never settles for NaN or where the terms overflow (\|x\| about 12.7 to 14.7), and loops forever | `tools/leaf-check/tests/leaf/math.rs:154` |
| Kongo Jungle N64's barrel holding no one | `stageGObj1_GObjProc` (groldkongo.c), `game/gr/kongo_jungle_64.rs` | A hold (state 1) with no fighter clears the state but falls into the shot's start all the same (no `break`), and eleven ticks later reads the null fighter's `p_link`; nothing leaves a held barrel without its fighter (`grOldKongo_802105C8` clears both together) | `crates/melee-sim/src/game/gr/kongo_jungle_64.rs` (`proc_barrel`, its hold after the shared `kongo_jungle::turn_and_swing`) |
| Kongo Jungle's barrel holding nothing | `grKongo_801D577C` (grkongo.c), `game/gr/kongo_jungle.rs` | The same fall-through as Kongo Jungle N64's: a hold (state 1) with nothing held clears the state, falls into the shot and reads the null object's `p_link` in the same tick; nothing leaves a held barrel empty (`grKongo_801D828C` clears both together, and a held Klap Trap can't be hit) | `crates/melee-sim/src/game/gr/kongo_jungle.rs` (`proc_barrel`) |
| A results pose's fighter writes its lengths into the shared attributes | `ftDk_Init_OnLoad`, `ftPe_Init_OnLoad` from `ftDemo_CreateFighter`, `game/ft/donkey/init.rs`, `game/ft/peach/init.rs` | A demo fighter's `x58C` is its demo animations' count (`ftData_80085B98`), so `ftData_80085E50` finds none of Donkey Kong's cargo walks (296 to 298) or Peach's float falls (18, 19) and the lengths come out 0.0, which the creation writes over the character's loaded attributes: the preload cache's copy the next match takes. Every creation writes them again before copying, and a pose never enters those states | `crates/melee-sim/src/game/ft/donkey/init.rs` (`dk_anim_frames`); `layout-sessions/dk-pe-ys`, tick 2395 on |
| A parasol state without an animation | `it_8028B08C`, `game/it/kinds/parasol.rs` | Indexes its lengths by the state's animation, -1 for states 0 and 3, and reads the word before the table; its callers ask only for the held states, 4 to 10 | `crates/melee-sim/src/game/it/kinds/parasol.rs` (`anim_frames`) |
| A sticking item's slope with no surface touched | `it_8027649C`, `game/it/maplib.rs` | Takes its angle from a stack vector it never set when the item touches no surface (`it_80276408` writes nothing then); the motion-sensor bomb sticks only after touching one | `crates/melee-sim/src/game/it/maplib.rs:291` |
| The Flipper's spin past π | `itFlipper_UpdateSpin`, `game/it/kinds/flipper.rs` | Brings the spin's speed, not the paddle's angle, back within ±π by a whole turn; the attributes cap the speed at 0.873 radians a frame | `crates/melee-sim/src/game/it/kinds/flipper.rs:175` |
| A particle list on a displayed joint | HSD's joint traversal (displayfunc.c, `efLib_Cb_SPtcl`) | Spawns a joint's particle list on its first display, whose generators then draw from the game's random seed, so a spawn put off by a doubled round would shift every later draw; no joint descriptor on the disc carries a particle list | [engine notes](engine.md#state-the-render-pass-writes) (line 150) |
| A grab box after a failed grapple beam spawn | `it_802B7C18` (`game/it/kinds/tether.rs`) and Samus's `Catch`, `CatchDash` and `AirCatch` scripts, `game/ft/samus/tether.rs` | The parts table's last entry (part 139) keeps the freed tip joint after the beam goes, and her grab boxes on that bone would read it if the beam's spawn made no item before them; the spawn sets the entry anew every time it makes the beam | [engine notes](engine.md#uninitialized-values) (Samus's grapple beam's paragraph); `fighter_hitbox_from` |
| A Lip's Stick swing with nothing held | `ft_800CDB9C`, `game/ft/co/swing.rs` | Asserts the held item's kind before testing it for null, reading a null item; the swing always holds the stick | `crates/melee-sim/src/game/ft/co/swing.rs:257` |
| A file kept twice missing several mirrors | `fn_803AD16C` (the card layer's repair), `melee-save/src/hsd.rs` | Picks each missing mirror's block as the last free one, which it marks taken only when the copy is written, so every block of the file copies into the same block and only the last survives; Melee's save data takes one block | `crates/melee-save/src/hsd.rs` (`repair`) |
| A file table entry past nine files | `hsd_803AC558`, `melee-save/src/state.rs` | Takes a table entry's index byte unchecked and writes the size and flags past the file arrays into the rest of the card file's state (up to its comment and icon formats); a block must pass its checksum, and the game's blocks name files 0 to 9 only, 9 with size 0 | `crates/melee-save/src/state.rs` (`unpack_table`) |
| Logical file 0 stored as twice or alternating overruns the sector buffer | `hsd_803AD908` / `hsd_803ADE34` (`write_twice`, `write_alternating`), `melee-save/src/exec.rs` | Both planners slice block 0 at `0x1FE0` bytes even though block 0 starts at `first_block_offset` (after the banner and icons), so a hand-made card giving logical file 0 flags 0, 1, or 2 with size over `0x170` overruns the `0x2000`-byte heap sector buffer on write or verify; Melee's own save always leaves file 0 empty with flags 3 (melee-hd rejects with `BAD_FILE` / verify mismatch) | `crates/melee-save/src/exec.rs` (`WriteBlock`, `VerifyBlock`) |
| The saved language from a language setting past English | `gmMainLib_8015F600`, `game/gm/main_lib.rs` (`reset_card_file`) | Resetting the save data sets the saved language from a switch on the language setting with cases for Japanese (0) and English (1) only, so any other setting saves the uninitialized local `lang`; the boot sets the setting from the disc, always one of the two (melee-hd stops) | `crates/melee-sim/src/game/gm/main_lib.rs` (`reset_card_file`) |
| The memory card prompt sized for the message before | `gm_801AF250`, `game/gm/memcard.rs` (`memcard_probe_prompt`) | Shows the "load the save?" message (7) in a window sized for message 6's line count; the two have the same count in both languages (3 in English, 2 in Japanese) | `crates/melee-sim/src/game/gm/memcard.rs` (`memcard_probe_prompt`) |
| A trophy draw's guard one past its end | `Toy_80305058`, `game/gm/trophies.rs` (`draw_trophy_of_class`) | Resets a drawn index to 0 only when it exceeds the candidates' count, so an index equal to the count would read past them; `HSD_Randi(n)` is always below `n` | `crates/melee-sim/src/game/gm/trophies.rs` (`draw_trophy_of_class`) |
| The trophy screens' notice count reads a stale class | `_Toy_80304D30`, `game/gm/trophies.rs` (`trophy_class_notices`) | Its last loop tests the class of the last trophy the first loop met (`x`, `r29`) instead of each category's, so its count depends on that trophy, and with no trophy the region can win held it reads `r29` as the caller left it; every caller drops the count | `crates/melee-sim/src/game/gm/trophies.rs` (`trophy_class_notices`) |
| A rules list made coming in from neither side | `mn_80230E38` (`mnmainrule.c`), `mn_80233218` (`mnruleplus.c`), `game/mn/rules.rs`, `rule_plus.rs` | Takes its way in from an uninitialized pointer for state 2; every caller makes the list in state 1 or 3 (melee-hd stops) | `crates/melee-sim/src/game/mn/rules.rs` (`rules_list`) |
| A name list button past Erase | `mnName_80238964` (`mnname.c`), `game/mn/names.rs` | Returns `f1` unset for an index other than New, Sort and Erase; its only caller passes those three (melee-hd stops) | `crates/melee-sim/src/game/mn/names.rs` (`name_button_frame`) |
| The item switch left neither forward nor back | `fn_80234C24` (`mnitemsw.c`), `game/mn/item_switch.rs` | Takes its way out from an uninitialized pointer when the flow leaves it with neither the entering flag nor B; only B and the scene's end leave it (melee-hd stops) | `crates/melee-sim/src/game/mn/item_switch.rs` (`item_switch_proc`) |
| The keyboard's OK set twice | `mnNameNew_8023E0D8` (`mnnamenew.c`), `game/mn/names.rs` | Sets the OK button's joint (`jobjs[5]`) for the hovered key being OK, then again for it being back (`0x32`), whose joint is `jobjs[3]`; the keyboard opens on a key, so both are 0 | `crates/melee-sim/src/game/mn/names.rs` (`keys_first_frames`) |
| Brinstar's platform's columns no bubble reaches | `grZebes_801D881C`, `game/gr/brinstar.rs` | Leaves an inner column's x from an uninitialized stack array when no bubble's edge reaches it; while the platform is whole its bubbles have reached every column on every tick checked (melee-hd counts a stale read) | `crates/melee-sim/src/game/gr/brinstar.rs:607` |
| The album's dialog's answer | `mnSnap_8025441C` (`mnsnap.c`), `game/mn/snap.rs` (`album_dialog_input`) | Declared to return a value its code never sets: it returns whatever `r3` holds at its end (its buttons' high word, or what its last call left there; ssbm-rs transliterates it from its machine code for that); its only caller, the album's think, drops the result | `crates/melee-sim/src/game/mn/snap.rs` (`album_dialog_input`) |
| A swap that fails as it starts | `fn_802545C4` (`mnsnap.c`, state 11), `game/mn/snap.rs` (`album_state_moving`) | Tests the swap's start for 8 instead of busy, so a list that fails at its start with another result (a mount that finds no card, the card pulled since the pad alarm's last probe) is still stepped until it isn't busy, the queue's next call running none; nothing pulls a card between the alarm's probe and the move's A in any session (melee-hd stops) | `crates/melee-sim/src/lb/snap_read.rs` (`snap_task_step`) |
| A broken snapshot's stream | `hsd_803B5EA0`, `hsd_803B5D70`, `hsd_803B5C4C`, `hsd_803B6BE4` (`hsd_3B5C.c`), `hsd/jpeg_decode.rs` | A run of zeros past a block's end writes coefficients past its 64, taking places from the DC tables that follow the zigzag order: into the last DCs, then past the work area; a value size of 0 (no code in 16 bits) reads bits until the stream ends; the bit reader looks at the byte after a 0xFF, and the markers' scan at the halfword on the stream's last byte, before testing the stream's end. The card's checksums keep a snapshot's bytes as HAL's encoder wrote them, so only a hand-made file reaches it (melee-hd models the DCs and returns a clean decode failure past them so untrusted cards cannot panic the player) | `crates/melee-sim/src/hsd/jpeg_decode.rs` (`set_coef`, `bits`); `tools/leaf-check/tests/leaf/jpeg_decode.rs` |
| The results' places in a match neither free for all nor team | `fn_80177748`, `game/gm/results_panel.rs` (`results_rows`) | Takes a player's place picture from `r24`, which only the free for all's and the team battle's branches set, so another `is_teams` carries the caller's register over; `is_teams` is always 0 or 1 (melee-hd stops) | `crates/melee-sim/src/game/gm/results_panel.rs` (`results_rows`) |
| A race car out with all thirty out | `grBigBlueRoute_8020C530` and `grBigBlueRoute_8020C85C`'s inline `grBigBlueRoute_SpawnRoute`, `game/gr/fzero_race.rs` (`spawn_due`) | The pick returns -1 when every one of the thirty cars is out, and the spawn then clears a flag of entry -1, writes its speeds, lane and roll into the 44 bytes before the cars' heap block, and shows the first car with a second hurtbox item; the parameters' count (`x40`) lets out 30 after the sign's car, exactly the thirty, so the pick always finds one (melee-hd stops) | `grbigblueroute.c` (`grBigBlueRoute_SpawnRoute`'s `route_idx != -1` test comes after the flag's write); `m6-fzero-race/fz-run`'s 30 picks |
| A character's target stage past its table | `gm_801647F8` (gm_1601.c), `gm::one_player::target_stage` | The lookup's end test compares the table's stage kinds, bytes, with 0x148, which no byte equals: a character the table lacks would read past `lbl_803D5168` into the data after it. Every caller passes a character the one-door select offers, all of which the table lists (the Ice Climbers as Popo, turned back into 0xE first), so the loop always finds one | `crates/melee-sim/src/game/gm/one_player.rs` (stops by name past the table; `menus_audit::STOPS`) |
| The Underground Maze's arena ending without its portal | `grShrineRoute_80208F70` (grshrineroute.c, the maze's state 4), `game/gr/underground_maze.rs` (`proc_maze`) | Once the portal's overlay is done, or when there's no portal (`xD4` 0), the state reads the portal's joint (`((HSD_GObj*) xD4)->hsd_obj`) for `grLib_801C9908` before its own null check guards the destroy, so with no portal it reads through a null GObj; the portal (map 5) is made as the arena opens (state 1, `grShrineRoute_80209AF0`) and taken only here, so state 4 always has one | `crates/melee-sim/src/game/gr/underground_maze.rs` (`proc_maze` stops: "Melee crashes: the Underground Maze's arena ends without its portal") |
| The Underground Maze's lights without a position, or fewer than three | `grShrineRoute_8020A21C` (grshrineroute.c), `gr/race_to_the_finish.rs` (`proc_lights`, the race's, shared over `underground_maze::LIGHTS`) | The race's: measures each kept light's distance from `HSD_LObjGetPosition` without its answer, so a non-ambient light without a position WObj would leave the stack vector it never set; and reads the second and third nearest lights whatever the count, past the counted entries with fewer than three. The maze's fighter lights all have positions, and there are fifteen | `crates/melee-sim/src/game/gr/race_to_the_finish.rs` (`position_of`, the count's assertion) |
| The characters-left tally's placement hides one icon | `fn_802FA8C0` (`ifstock.c`) | Past the list's -2, the loop meant to push each later icon off the screen indexes `x10C[i]` (the -2's own slot, which has no icon) instead of `x10C[j]`, so it moves nothing; no later icon exists either (the first frame makes them only up to the -2) | `ifstock.c` `fn_802FA8C0` (ported: `stock.rs`'s `tally_place_proc`) |
| The joiners' tally's placement pushes off one icon only | `fn_802F8E08` (`ifstock.c`) | The same loop as `fn_802FA8C0`'s: past the costumes' -2, it indexes `x10C[i + 1]` (the -2's own slot, which has no icon, since the first frame `fn_802FA6C4` makes icons only up to the -2) instead of `x10C[j + 1]`, so it moves nothing; no later icon exists either, and the loop already stops at the first missing icon before it | `ifstock.c` `fn_802F8E08` (ported: `stock.rs`'s `joiners_place_proc`) |
| The HUD's camera and light freed, their pointers kept | `ifAll_802F3A64` (`ifall.c`), `game/hud/all.rs` (`free_hud`) | Frees `ifAll_804A0FD8.gobj` and `gobj_2` without clearing them, so `ifAll_GetHUDGObj` would answer a freed GObj; nothing asks after a single-player stage's end frees the HUD (the clear screen, then the scene's end) | `crates/melee-sim/src/game/hud/all.rs` (`free_hud` keeps the handles, as the comparer's dangling-pointer check sees) |
| The pause camera seeking a target with no awake fighter | `Camera_8002CB0C` and `Camera_8002CDDC` (`camera.c`), `game/camera.rs` (`seek_pause_target`) | The target search rejects `SLOT_STAGE` (10) and repeats `Camera_8002BA00` until it finds a slot with a camera box and an awake fighter, so if every present fighter is asleep or lacks a camera box the loop spins forever; normal matches have an awake fighter whenever pause is entered | `crates/melee-sim/src/game/camera.rs` (`seek_pause_target` stops by name after 8 slot steps) |

## Unsure

- **The race's follower light is hidden for good.** `grPushOn_80218ED4` adds a diffuse point light hidden (`HSD_LObjSetFlags(new_lobj, 0x20)`), and the lights' process (`grPushOn_80218888`) moves it 20 from the first fighter toward the nearer lights, points it at him and sets 0x400 every frame, but nothing clears its hidden flag, so it never lights anything; it may be a light HAL turned off on purpose. melee-hd models it (`gr::race_to_the_finish::proc_lights`). Source: `grpushon.c:447` and `:509`.
- **Master Hand's grab takes its escape time from the hand.** A fighter caught by Master Hand (`ftMh_MS_388_80155A58`) gets its mash timer from `ftCo_800DA824` of the grabber, so it grows with his damage, rank and handicap rather than the victim's, as every other grab's does; it may be intended (the more he's hurt, the longer he holds). melee-hd models it for both hands (`hand_capture_enter`; Crazy Hand's `fn_8015B548` is the same code). Source: ssbm-rs's `ftMh_MS_388_80155A58` (`ftCommon_InitGrab(ft_1, 0, ftCo_800DA824(ft_2))`); `crates/melee-sim/src/game/ft/masterhand/grab.rs`.
- **The size classes' old array goes back as a piece.** When the memory pieces' size classes outgrow their array, `GetMemoryEntry` (class.c) copies it into a new `HSD_MemAlloc` block and gives the old one back with `hsdFreeMemPiece`, its size rounded down to 32, not `HSD_Free`: a block of the main heap joins a size class's free list (and the class counts one more allocated, so its books balance), and the heap never gets it back. It may be intended, recycling the array's memory as a piece. melee-hd models it (`Heap::memory_entry`), and the heap's image lays the old array out as it goes (the classes' addresses). Source: the decompilation's `GetMemoryEntry`; `crates/melee-sim/src/hsd/heap.rs` (`memory_entry`).
- **Yoshi's egg and Koopa Klaw's union words.** Yoshi's egg (`ftCo_800BBED4`) sets its shrink's frames left from `mv.co.walk.fast_anim_frame`, the same word as the frames it just set, and clears the Captain's up special's `vel.y`, the same word as its mash timer; Koopa Klaw's victim tests its struggle's frames as the Captain's `vel.y` and Whirling Fortress counts frames in a word its start clears under another name. These may be the decompilation's union names for the same intended fields rather than slips in the game's code. Source: [engine notes](engine.md#uninitialized-values) (lines 87 and 88).
- **Popo's hammer holder.** Squall Hammer's hammer joint lean and visibility (`ftPp_SpecialS_8011F720`) runs only with a holder (`specials.x8`) that the entries clear and nothing sets, so it never runs. It may be code HAL left disabled on purpose. Source: `crates/melee-sim/src/game/ft/popo/special_s.rs:149`.
- **Luigi's `x222C`.** `Fighter_Create` leaves thousands of a fighter's bytes unwritten, which creation never reads; the decompilation notes a later read of Luigi's `x222C`, which on a console would see a previous object's bytes. Whether that read happens before a write isn't settled. Source: [engine notes](engine.md#uninitialized-values) (line 67).
- **Per-use lengths written into shared loaded data.** Samus's grapple beam (`it_802B75FC`) and Link's and Young Link's hookshot (`it_802A2BA4`) write their lengths for the user's height over their attributes in the loaded archive, which every user of that character shares in a match. It's a design choice that would misbehave only for users of different heights or grab kinds at once; whether it ever changes play isn't recorded. Source: [engine notes, loaded data the game writes into](engine.md#loaded-data-the-game-writes-into).
- **Relocations at unaligned offsets.** Some archives relocate words at offsets no pointer can have (not a multiple of 4), and the loader adds the load address there all the same. That is a defect in the disc's data rather than in the code. Source: `crates/melee-data/src/archive.rs:228`; [the porting guide](porting.md#when-to-stop-and-ask).
- **The mash out's buffered jump.** A thrown fighter's mash out (`ftCo_800DE5A4`) jumps free when `mv.co.thrown.xC` is set, a byte no thrown state writes: for a victim held before the throw it is the capture wait's buffered jump at the same offset (`mv.co.capturewait.xC`), so a jump pressed early in the hold carries over, but otherwise it is whatever the union held. That may be the intended hand-over rather than a slip. melee-hd reads the byte as the original does (it had read the whole word, which took the union's next bytes for a jump in a Kirby CPU match). Source: `crates/melee-sim/src/game/ft/co/throw.rs:492`.
- **Wobbling.** Slippi's ruleset carries wobbling prevention (`800DB880`, `800DBBD4`, `8008F090`), but melee-hd's sources describe it as a ruleset change, not a defect in the code, and players treat wobbling as a technique. Source: [the oracle](oracle.md) (lines 133 and 134).
- **The record trophies' time, stamped again at every menu entry.** `fn_80172C78`, which gives the trophies the save's records earn without a notice (each mode's clears, the three sets', every event's: `gm_80173EEC`, before every entry to the main menu), gives one when `gmMainLib_8015DA90` finds its notice bit (`x1B58`) clear, then sets the time it was got (`gmMainLib_8015D970`), its owned flag and that bit, and clears the bit at once (`gmMainLib_8015DA68`). The test reads the bit it then clears rather than the owned flag, so every later check gives the trophy again and stamps its time anew. It may be the intended way to give a trophy silently, with the time's restamping unnoticed or unused; whether the time shows anywhere isn't recorded. melee-hd models it. Source: `crates/melee-sim/src/game/gm/unlocks.rs:109`.
