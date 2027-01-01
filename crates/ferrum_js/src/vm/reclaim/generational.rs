//! Generational GC metadata, card table / remembered set, exact root stack
//! maps, and tri-color incremental marking state machine (`JS-18` / `P0-02`).
//!
//! Architecture & soundness note:
//! - `HeapArena` keeps stable linear `ObjId` indices across collections, so
//!   promotion from `Young` to `Old` is metadata-only (no object relocation or
//!   pointer rewriting required).
//! - [`GenerationalState`] tracks every slot's generation/age, a card table
//!   (one byte per 64 object slots), a deduplicated remembered set of old→young
//!   object and environment edges, an [`ExactRootStack`] with [`StackMap`]
//!   descriptors, and a tri-color [`IncrementalMarker`] with Dijkstra and SATB
//!   write-barrier hooks.
//! - **Soundness boundary**: `JsRuntime` currently mutates some interior
//!   containers (`ObjectKind::Array`/`Map`/`Set`, direct `LexEnv` writes)
//!   outside the central property write barrier. Therefore
#![allow(dead_code)]
//!   `JsRuntime::maybe_collect_garbage` keeps full mark-and-sweep (which also
//!   updates generational aging, promotion, and card cleanup), while
//!   [`GenerationalState::collect_minor`] runs true minor-only collection on
//!   barrier-clean heaps (or explicit `collect_minor_checked` callers) without
//!   ever risking premature reclamation of unbarriered old→young references.

use crate::v2::value::V2Value;
use crate::v2::V2Val;
use crate::value::{EnvId, JsVal, ObjId};

/// Slots covered by a single card-table byte (`64` slots = `16` cards per 1024-slot page).
pub const CARD_SHIFT: u32 = 6;
/// Number of surviving minor (or major) cycles before a young object promotes to old.
pub const TENURE_THRESHOLD: u8 = 2;
/// Default nursery size triggering minor-collection checks on barrier-clean heaps.
pub const DEFAULT_NURSERY_LIMIT: usize = 4096;

/// Object generation classification (metadata-only over stable `ObjId` slots).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Generation {
    Young,
    Old,
}

/// Tri-color state for incremental marking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Color {
    /// Unvisited; reclaimed if still white when marking finishes.
    White = 0,
    /// Discovered and queued for child scanning.
    Gray = 1,
    /// Fully scanned; must not hold an unqueued edge to a `White` object.
    Black = 2,
}

/// Incremental collector lifecycle phase.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum IncrementalPhase {
    #[default]
    Idle,
    Marking,
    ReadyToSweep,
}

/// Outcome of a minor-collection attempt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MinorGcStats {
    pub traced_young: usize,
    pub reclaimed_young: usize,
    pub promoted: usize,
    pub scanned_remembered: usize,
    pub scanned_cards: usize,
}

/// Read-only snapshot of generational & incremental GC telemetry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GenerationalGcStats {
    pub young_live: usize,
    pub old_live: usize,
    pub nursery_len: usize,
    pub remembered_objs: usize,
    pub remembered_envs: usize,
    pub dirty_cards: usize,
    pub minor_collections: u64,
    pub promotions: u64,
    pub barriers_hit: u64,
    pub incremental_steps: u64,
    pub incremental_cycles: u64,
    pub exact_root_slots: usize,
    pub exact_root_frames: usize,
    pub stack_map_entries: usize,
    pub phase: IncrementalPhaseSnapshot,
}

/// Copyable phase tag for public telemetry structs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum IncrementalPhaseSnapshot {
    #[default]
    Idle,
    Marking,
    ReadyToSweep,
}

impl From<IncrementalPhase> for IncrementalPhaseSnapshot {
    fn from(value: IncrementalPhase) -> Self {
        match value {
            IncrementalPhase::Idle => Self::Idle,
            IncrementalPhase::Marking => Self::Marking,
            IncrementalPhase::ReadyToSweep => Self::ReadyToSweep,
        }
    }
}

/// Byte-per-64-slot card table accelerating old→young write tracking.
#[derive(Default)]
pub struct CardTable {
    cards: Vec<u8>,
    dirty_count: usize,
}

impl CardTable {
    #[inline]
    pub fn ensure_slot(&mut self, slot: usize) {
        let card = slot >> CARD_SHIFT;
        if card >= self.cards.len() {
            self.cards.resize(card + 1, 0);
        }
    }

    #[inline]
    pub fn mark_dirty(&mut self, slot: usize) {
        let card = slot >> CARD_SHIFT;
        if card >= self.cards.len() {
            self.cards.resize(card + 1, 0);
        }
        if self.cards[card] == 0 {
            self.cards[card] = 1;
            self.dirty_count += 1;
        }
    }

    #[inline]
    pub fn is_dirty(&self, slot: usize) -> bool {
        let card = slot >> CARD_SHIFT;
        self.cards.get(card).copied().unwrap_or(0) != 0
    }

    #[inline]
    pub fn dirty_count(&self) -> usize {
        self.dirty_count
    }

    /// Visits every dirty card's slot range `[start, end)` and clears the table.
    pub fn take_dirty_ranges(&mut self, max_slot: usize) -> Vec<(usize, usize)> {
        if self.dirty_count == 0 {
            return Vec::new();
        }
        let mut ranges = Vec::with_capacity(self.dirty_count);
        for (idx, flag) in self.cards.iter_mut().enumerate() {
            if *flag != 0 {
                *flag = 0;
                let start = idx << CARD_SHIFT;
                if start < max_slot {
                    let end = (start + (1 << CARD_SHIFT)).min(max_slot);
                    ranges.push((start, end));
                }
            }
        }
        self.dirty_count = 0;
        ranges
    }

    pub fn clear(&mut self) {
        for flag in &mut self.cards {
            *flag = 0;
        }
        self.dirty_count = 0;
    }

    pub fn truncate_for_slots(&mut self, slots: usize) {
        let needed = if slots == 0 {
            0
        } else {
            ((slots - 1) >> CARD_SHIFT) + 1
        };
        if needed < self.cards.len() {
            let removed_dirty = self.cards[needed..].iter().filter(|&&c| c != 0).count();
            self.dirty_count = self.dirty_count.saturating_sub(removed_dirty);
            self.cards.truncate(needed);
        }
    }
}

/// Exact typed root slot tracked by [`ExactRootStack`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootSlot {
    Object(ObjId),
    Env(EnvId),
    V2(V2Val),
}

/// Lexical scope frame inside [`ExactRootStack`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RootFrame {
    pub tag: &'static str,
    pub base: usize,
    pub stack_map_id: Option<u32>,
}

/// Exact stack-map descriptor recording live root offsets within a VM frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackMapEntry {
    pub id: u32,
    pub pc: u32,
    /// Indices of live register slots holding traceable object/descriptor values.
    pub live_regs: Vec<u16>,
    /// True when the frame's `this` slot holds a traceable reference.
    pub this_live: bool,
}

/// Exact root stack with scoped push/pop and stack-map descriptors.
#[derive(Default)]
pub struct ExactRootStack {
    slots: Vec<RootSlot>,
    frames: Vec<RootFrame>,
    stack_maps: Vec<StackMapEntry>,
}

impl ExactRootStack {
    pub fn push_frame(&mut self, tag: &'static str, stack_map_id: Option<u32>) -> usize {
        let base = self.slots.len();
        let depth = self.frames.len();
        self.frames.push(RootFrame {
            tag,
            base,
            stack_map_id,
        });
        depth
    }

    pub fn pop_frame(&mut self, expected_depth: usize) {
        if expected_depth < self.frames.len() {
            let base = self.frames[expected_depth].base;
            self.frames.truncate(expected_depth);
            self.slots.truncate(base);
        }
    }

    #[inline]
    pub fn push_obj(&mut self, id: ObjId) {
        self.slots.push(RootSlot::Object(id));
    }

    #[inline]
    pub fn push_env(&mut self, id: EnvId) {
        self.slots.push(RootSlot::Env(id));
    }

    #[inline]
    pub fn push_v2(&mut self, val: V2Val) {
        self.slots.push(RootSlot::V2(val));
    }

    pub fn push_js_val(&mut self, val: &JsVal) {
        if let JsVal::Object(id) = *val {
            self.push_obj(id);
        }
    }

    /// Registers a stack-map descriptor for exact frame slot enumeration.
    pub fn register_stack_map(&mut self, pc: u32, live_regs: Vec<u16>, this_live: bool) -> u32 {
        let id = self.stack_maps.len() as u32;
        self.stack_maps.push(StackMapEntry {
            id,
            pc,
            live_regs,
            this_live,
        });
        id
    }

    pub fn stack_map(&self, id: u32) -> Option<&StackMapEntry> {
        self.stack_maps.get(id as usize)
    }

    /// Enumerates exact live `ObjId`, `EnvId`, and v2 heap-table descriptors.
    pub fn trace(
        &self,
        mut mark_obj: impl FnMut(ObjId),
        mut mark_env: impl FnMut(EnvId),
        mut mark_v2_heap: impl FnMut(u32),
    ) {
        for slot in &self.slots {
            match *slot {
                RootSlot::Object(id) => mark_obj(id),
                RootSlot::Env(id) => mark_env(id),
                RootSlot::V2(v) => {
                    if let Some((idx, _)) = v.as_object() {
                        mark_obj(ObjId::new(idx));
                    }
                    if let Some(desc) = v.as_heap_ref() {
                        mark_v2_heap(desc);
                    }
                }
            }
        }
    }

    /// Traces a v2 frame's registers precisely using a registered [`StackMapEntry`].
    pub fn trace_v2_frame_with_map(
        &self,
        map_id: u32,
        regs: &[V2Val],
        this_val: V2Val,
        mut mark_obj: impl FnMut(ObjId),
        mut mark_v2_heap: impl FnMut(u32),
    ) -> bool {
        let Some(entry) = self.stack_map(map_id) else {
            return false;
        };
        for &r in &entry.live_regs {
            if let Some(&val) = regs.get(r as usize) {
                if let Some((idx, _)) = val.as_object() {
                    mark_obj(ObjId::new(idx));
                }
                if let Some(desc) = val.as_heap_ref() {
                    mark_v2_heap(desc);
                }
            }
        }
        if entry.this_live {
            if let Some((idx, _)) = this_val.as_object() {
                mark_obj(ObjId::new(idx));
            }
            if let Some(desc) = this_val.as_heap_ref() {
                mark_v2_heap(desc);
            }
        }
        true
    }

    #[inline]
    pub fn slots_len(&self) -> usize {
        self.slots.len()
    }

    #[inline]
    pub fn frames_len(&self) -> usize {
        self.frames.len()
    }

    #[inline]
    pub fn stack_maps_len(&self) -> usize {
        self.stack_maps.len()
    }
}

/// Tri-color incremental mark state machine supporting bounded slice stepping
/// plus Dijkstra (forward) and SATB (snapshot-at-the-beginning) write barriers.
#[derive(Default)]
pub struct IncrementalMarker {
    phase: IncrementalPhase,
    obj_colors: Vec<u8>,
    env_colors: Vec<u8>,
    obj_gray: Vec<ObjId>,
    env_gray: Vec<EnvId>,
    satb_buffer: Vec<ObjId>,
    steps: u64,
    cycles: u64,
}

impl IncrementalMarker {
    #[inline]
    pub fn phase(&self) -> IncrementalPhase {
        self.phase
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.phase != IncrementalPhase::Idle
    }

    #[inline]
    pub fn obj_color(&self, id: ObjId) -> Color {
        match self.obj_colors.get(id.0).copied().unwrap_or(0) {
            1 => Color::Gray,
            2 => Color::Black,
            _ => Color::White,
        }
    }

    #[inline]
    pub fn env_color(&self, id: EnvId) -> Color {
        match self.env_colors.get(id.0).copied().unwrap_or(0) {
            1 => Color::Gray,
            2 => Color::Black,
            _ => Color::White,
        }
    }

    /// Starts a new incremental mark cycle with the given object/env capacities.
    pub fn begin(&mut self, obj_len: usize, env_len: usize) {
        self.obj_colors.clear();
        self.obj_colors.resize(obj_len, Color::White as u8);
        self.env_colors.clear();
        self.env_colors.resize(env_len, Color::White as u8);
        self.obj_gray.clear();
        self.env_gray.clear();
        self.satb_buffer.clear();
        self.phase = IncrementalPhase::Marking;
        self.cycles += 1;
    }

    #[inline]
    pub fn mark_obj_gray(&mut self, id: ObjId) {
        if id.0 >= self.obj_colors.len() {
            self.obj_colors.resize(id.0 + 1, Color::White as u8);
        }
        if self.obj_colors[id.0] == Color::White as u8 {
            self.obj_colors[id.0] = Color::Gray as u8;
            self.obj_gray.push(id);
        }
    }

    #[inline]
    pub fn mark_env_gray(&mut self, id: EnvId) {
        if id.0 >= self.env_colors.len() {
            self.env_colors.resize(id.0 + 1, Color::White as u8);
        }
        if self.env_colors[id.0] == Color::White as u8 {
            self.env_colors[id.0] = Color::Gray as u8;
            self.env_gray.push(id);
        }
    }

    /// Newly allocated objects during an active mark cycle start `Black`
    /// (allocate-black policy) so they are never mistakenly swept.
    #[inline]
    pub fn record_alloc(&mut self, id: ObjId) {
        if self.phase != IncrementalPhase::Idle {
            if id.0 >= self.obj_colors.len() {
                self.obj_colors.resize(id.0 + 1, Color::White as u8);
            }
            self.obj_colors[id.0] = Color::Black as u8;
        }
    }

    /// Dijkstra forward write barrier: when a `Black` owner receives a `White`
    /// reference, gray the child immediately to preserve the tri-color invariant.
    #[inline]
    pub fn dijkstra_barrier(&mut self, owner: ObjId, new_target: ObjId) {
        if self.phase == IncrementalPhase::Marking
            && self.obj_color(owner) == Color::Black
            && self.obj_color(new_target) == Color::White
        {
            self.mark_obj_gray(new_target);
        }
    }

    /// SATB barrier: remember an overwritten `White` target so objects reachable
    /// at the start of the cycle remain live for this sweep.
    #[inline]
    pub fn satb_barrier(&mut self, old_target: ObjId) {
        if self.phase == IncrementalPhase::Marking && self.obj_color(old_target) == Color::White {
            self.satb_buffer.push(old_target);
        }
    }

    /// Advances incremental marking by at most `work_budget` popped objects/envs.
    /// Returns `true` when the gray worklists and SATB buffer are empty.
    pub fn step(
        &mut self,
        work_budget: usize,
        mut trace_obj: impl FnMut(ObjId, &mut dyn FnMut(ObjId), &mut dyn FnMut(EnvId)),
        mut trace_env: impl FnMut(EnvId, &mut dyn FnMut(ObjId), &mut dyn FnMut(EnvId)),
    ) -> bool {
        if self.phase == IncrementalPhase::Idle {
            return true;
        }
        if self.phase == IncrementalPhase::ReadyToSweep {
            return true;
        }
        let mut remaining = work_budget.max(1);
        while remaining > 0 {
            if let Some(satb) = self.satb_buffer.pop() {
                self.mark_obj_gray(satb);
                continue;
            }
            if let Some(oid) = self.obj_gray.pop() {
                if oid.0 >= self.obj_colors.len() {
                    self.obj_colors.resize(oid.0 + 1, Color::White as u8);
                }
                self.obj_colors[oid.0] = Color::Black as u8;
                let mut child_objs: Vec<ObjId> = Vec::new();
                let mut child_envs: Vec<EnvId> = Vec::new();
                trace_obj(
                    oid,
                    &mut |c| child_objs.push(c),
                    &mut |e| child_envs.push(e),
                );
                for c in child_objs {
                    self.mark_obj_gray(c);
                }
                for e in child_envs {
                    self.mark_env_gray(e);
                }
                remaining -= 1;
                self.steps += 1;
                continue;
            }
            if let Some(eid) = self.env_gray.pop() {
                if eid.0 >= self.env_colors.len() {
                    self.env_colors.resize(eid.0 + 1, Color::White as u8);
                }
                self.env_colors[eid.0] = Color::Black as u8;
                let mut child_objs: Vec<ObjId> = Vec::new();
                let mut child_envs: Vec<EnvId> = Vec::new();
                trace_env(
                    eid,
                    &mut |c| child_objs.push(c),
                    &mut |e| child_envs.push(e),
                );
                for c in child_objs {
                    self.mark_obj_gray(c);
                }
                for e in child_envs {
                    self.mark_env_gray(e);
                }
                remaining -= 1;
                self.steps += 1;
                continue;
            }
            self.phase = IncrementalPhase::ReadyToSweep;
            return true;
        }
        false
    }

    /// Exports final object/env mark bitmaps when marking is complete and resets
    /// the marker to [`IncrementalPhase::Idle`].
    pub fn finish(&mut self, obj_len: usize, env_len: usize) -> (Vec<bool>, Vec<bool>) {
        while let Some(satb) = self.satb_buffer.pop() {
            self.mark_obj_gray(satb);
        }
        let mut obj_marked = vec![false; obj_len];
        for (i, out) in obj_marked.iter_mut().enumerate() {
            if let Some(&c) = self.obj_colors.get(i) {
                *out = c != Color::White as u8;
            }
        }
        let mut env_marked = vec![false; env_len];
        for (i, out) in env_marked.iter_mut().enumerate() {
            if let Some(&c) = self.env_colors.get(i) {
                *out = c != Color::White as u8;
            }
        }
        self.reset();
        (obj_marked, env_marked)
    }

    pub fn reset(&mut self) {
        self.phase = IncrementalPhase::Idle;
        self.obj_gray.clear();
        self.env_gray.clear();
        self.satb_buffer.clear();
        self.obj_colors.clear();
        self.env_colors.clear();
    }
}

/// Complete generational + incremental GC coordinator embedded in `JsRuntime`.
pub struct GenerationalState {
    /// Per-slot generation flag (`true` = young, `false` = old or free).
    young: Vec<bool>,
    /// Per-slot survival counter for young objects (promotes at `tenure_threshold`).
    age: Vec<u8>,
    /// Active nursery slot list (may contain duplicates removed on collection).
    nursery: Vec<ObjId>,
    nursery_limit: usize,
    tenure_threshold: u8,
    /// Deduplicated remembered set of old objects that received young references.
    remembered_objs: Vec<ObjId>,
    remembered_obj_flag: Vec<bool>,
    /// Deduplicated remembered set of old environments that received young references.
    remembered_envs: Vec<EnvId>,
    remembered_env_flag: Vec<bool>,
    /// Byte-per-64-slot card table covering object heap slots.
    pub cards: CardTable,
    /// Exact typed root stack and frame stack-map descriptors.
    pub roots: ExactRootStack,
    /// Tri-color incremental mark state machine.
    pub marker: IncrementalMarker,
    /// Cached counts and cumulative counters.
    young_live: usize,
    old_live: usize,
    minor_collections: u64,
    promotions: u64,
    barriers_hit: u64,
}

impl Default for GenerationalState {
    fn default() -> Self {
        Self::new()
    }
}

impl GenerationalState {
    pub fn new() -> Self {
        Self {
            young: Vec::new(),
            age: Vec::new(),
            nursery: Vec::new(),
            nursery_limit: DEFAULT_NURSERY_LIMIT,
            tenure_threshold: TENURE_THRESHOLD,
            remembered_objs: Vec::new(),
            remembered_obj_flag: Vec::new(),
            remembered_envs: Vec::new(),
            remembered_env_flag: Vec::new(),
            cards: CardTable::default(),
            roots: ExactRootStack::default(),
            marker: IncrementalMarker::default(),
            young_live: 0,
            old_live: 0,
            minor_collections: 0,
            promotions: 0,
            barriers_hit: 0,
        }
    }

    #[inline]
    fn ensure_slot(&mut self, slot: usize) {
        if slot >= self.young.len() {
            self.young.resize(slot + 1, false);
            self.age.resize(slot + 1, 0);
            self.remembered_obj_flag.resize(slot + 1, false);
        }
        self.cards.ensure_slot(slot);
    }

    #[inline]
    fn ensure_env(&mut self, slot: usize) {
        if slot >= self.remembered_env_flag.len() {
            self.remembered_env_flag.resize(slot + 1, false);
        }
    }

    /// Generation of `id` (defaults to `Old` for out-of-range/untracked slots).
    #[inline]
    pub fn generation_of(&self, id: ObjId) -> Generation {
        if self.young.get(id.0).copied().unwrap_or(false) {
            Generation::Young
        } else {
            Generation::Old
        }
    }

    /// Current survival age of `id` (0 for newly allocated or old slots).
    #[inline]
    pub fn age_of(&self, id: ObjId) -> u8 {
        self.age.get(id.0).copied().unwrap_or(0)
    }

    /// Records a newly allocated object in the nursery (`Young`, age 0).
    #[inline]
    pub fn record_alloc(&mut self, id: ObjId) {
        self.ensure_slot(id.0);
        if !self.young[id.0] {
            self.young[id.0] = true;
            self.young_live += 1;
        }
        self.age[id.0] = 0;
        self.remembered_obj_flag[id.0] = false;
        self.nursery.push(id);
        self.marker.record_alloc(id);
    }

    /// Write barrier for `owner.prop = val`: records old→young edges in the
    /// card table / remembered set and forwards to the incremental marker.
    #[inline]
    pub fn record_obj_write(&mut self, owner: ObjId, val: &JsVal) {
        if let JsVal::Object(target) = *val {
            self.record_obj_edge(owner, target);
        }
    }

    /// Write barrier for `owner -> target` object references.
    #[inline]
    pub fn record_obj_edge(&mut self, owner: ObjId, target: ObjId) {
        self.ensure_slot(owner.0);
        self.ensure_slot(target.0);
        if !self.young[owner.0] && self.young[target.0] {
            self.barriers_hit += 1;
            self.cards.mark_dirty(owner.0);
            if !self.remembered_obj_flag[owner.0] {
                self.remembered_obj_flag[owner.0] = true;
                self.remembered_objs.push(owner);
            }
        }
        self.marker.dijkstra_barrier(owner, target);
    }

    /// Write barrier for lexical environment binding writes (`env[name] = val`).
    #[inline]
    pub fn record_env_write(&mut self, owner_env: EnvId, val: &JsVal) {
        if let JsVal::Object(target) = *val {
            self.ensure_env(owner_env.0);
            self.ensure_slot(target.0);
            if self.young[target.0] && !self.remembered_env_flag[owner_env.0] {
                self.barriers_hit += 1;
                self.remembered_env_flag[owner_env.0] = true;
                self.remembered_envs.push(owner_env);
            }
            if self.marker.is_active() && self.marker.env_color(owner_env) == Color::Black {
                self.marker.mark_obj_gray(target);
            }
        }
    }

    /// SATB write barrier for overwritten object references during incremental marking.
    #[inline]
    pub fn record_overwrite(&mut self, old_val: &JsVal) {
        if let JsVal::Object(target) = *old_val {
            self.marker.satb_barrier(target);
        }
    }

    /// Returns `true` when the nursery reached its configured allocation threshold.
    #[inline]
    pub fn should_collect_minor(&self) -> bool {
        self.nursery.len() >= self.nursery_limit
    }

    /// Updates generation metadata, aging, promotion, and card/remembered sets
    /// after a full major mark-and-sweep cycle completes.
    pub fn finish_major(&mut self, obj_marked: &[bool], new_heap_len: usize) {
        self.marker.reset();
        let mut young_live = 0usize;
        let mut old_live = 0usize;
        let mut kept_nursery = Vec::new();
        let len = obj_marked.len().min(self.young.len());

        for (i, &marked) in obj_marked.iter().enumerate() {
            if i >= self.young.len() {
                self.ensure_slot(i);
            }
            if !marked {
                self.young[i] = false;
                self.age[i] = 0;
                self.remembered_obj_flag[i] = false;
                continue;
            }
            if self.young[i] {
                let next_age = self.age[i].saturating_add(1);
                if next_age >= self.tenure_threshold {
                    self.young[i] = false;
                    self.age[i] = 0;
                    self.promotions += 1;
                    old_live += 1;
                } else {
                    self.age[i] = next_age;
                    young_live += 1;
                    kept_nursery.push(ObjId::new(i));
                }
            } else {
                old_live += 1;
            }
        }
        // Any slots past `obj_marked.len()` were swept dead.
        for i in len..self.young.len() {
            self.young[i] = false;
            self.age[i] = 0;
            self.remembered_obj_flag[i] = false;
        }

        // Rebuild clean remembered-set flags after a full sweep (cards cleared).
        for oid in self.remembered_objs.drain(..) {
            if oid.0 < self.remembered_obj_flag.len() {
                self.remembered_obj_flag[oid.0] = false;
            }
        }
        for eid in self.remembered_envs.drain(..) {
            if eid.0 < self.remembered_env_flag.len() {
                self.remembered_env_flag[eid.0] = false;
            }
        }
        self.cards.clear();
        self.nursery = kept_nursery;
        self.young_live = young_live;
        self.old_live = old_live;

        if new_heap_len < self.young.len() {
            self.young.truncate(new_heap_len);
            self.age.truncate(new_heap_len);
            self.remembered_obj_flag.truncate(new_heap_len);
        }
        self.cards.truncate_for_slots(new_heap_len);
    }

    /// Executes a **minor (young-generation) collection** over a barrier-clean
    /// heap: traces only `roots`, `remembered_objs`, `remembered_envs`, and
    /// dirty card ranges into `Young` slots, leaves clean `Old` objects untouched,
    /// reclaims dead young objects via `reclaim_young`, and promotes survivors
    /// whose age reaches `tenure_threshold`.
    ///
    /// Callers must guarantee that every live old→young edge created since the
    /// last collection was reported via [`Self::record_obj_edge`] /
    /// [`Self::record_env_write`] or lies inside a dirty card.
    pub fn collect_minor(
        &mut self,
        heap_len: usize,
        root_objs: &[ObjId],
        mut trace_edges: impl FnMut(ObjId, &mut dyn FnMut(ObjId)),
        mut trace_env_edges: impl FnMut(EnvId, &mut dyn FnMut(ObjId)),
        mut reclaim_young: impl FnMut(ObjId),
    ) -> MinorGcStats {
        let mut stats = MinorGcStats::default();
        let mut young_marked = vec![false; self.young.len().max(heap_len)];
        let mut work: Vec<ObjId> = Vec::new();

        let enqueue_if_young = |id: ObjId, young: &[bool], marked: &mut [bool], work: &mut Vec<ObjId>| {
            if id.0 < young.len() && young[id.0] && id.0 < marked.len() && !marked[id.0] {
                marked[id.0] = true;
                work.push(id);
            }
        };

        // 1. Seed worklist from explicit roots.
        for &r in root_objs {
            enqueue_if_young(r, &self.young, &mut young_marked, &mut work);
        }

        // 2. Seed from exact root stack.
        let mut stacked_objs = Vec::new();
        let mut stacked_envs = Vec::new();
        self.roots.trace(
            |obj| stacked_objs.push(obj),
            |env| stacked_envs.push(env),
            |_| {},
        );
        for obj in stacked_objs {
            enqueue_if_young(obj, &self.young, &mut young_marked, &mut work);
        }
        for env in stacked_envs {
            trace_env_edges(env, &mut |obj| {
                enqueue_if_young(obj, &self.young, &mut young_marked, &mut work);
            });
        }

        // 3. Seed from remembered old objects & dirty cards.
        let remembered_objs = std::mem::take(&mut self.remembered_objs);
        stats.scanned_remembered += remembered_objs.len();
        for owner in &remembered_objs {
            if owner.0 < self.remembered_obj_flag.len() {
                self.remembered_obj_flag[owner.0] = false;
            }
            trace_edges(*owner, &mut |target| {
                enqueue_if_young(target, &self.young, &mut young_marked, &mut work);
            });
        }
        let dirty_ranges = self.cards.take_dirty_ranges(heap_len);
        stats.scanned_cards = dirty_ranges.len();
        for (start, end) in dirty_ranges {
            for slot in start..end {
                if slot < self.young.len() && !self.young[slot] {
                    trace_edges(ObjId::new(slot), &mut |target| {
                        enqueue_if_young(target, &self.young, &mut young_marked, &mut work);
                    });
                }
            }
        }

        // 4. Seed from remembered old environments.
        let remembered_envs = std::mem::take(&mut self.remembered_envs);
        stats.scanned_remembered += remembered_envs.len();
        for env in &remembered_envs {
            if env.0 < self.remembered_env_flag.len() {
                self.remembered_env_flag[env.0] = false;
            }
            trace_env_edges(*env, &mut |target| {
                enqueue_if_young(target, &self.young, &mut young_marked, &mut work);
            });
        }

        // 5. Transitive closure strictly within the young generation.
        while let Some(oid) = work.pop() {
            stats.traced_young += 1;
            trace_edges(oid, &mut |target| {
                enqueue_if_young(target, &self.young, &mut young_marked, &mut work);
            });
        }

        // 6. Sweep nursery: reclaim dead young objects, age & promote survivors.
        let prev_nursery = std::mem::take(&mut self.nursery);
        let mut seen = vec![false; self.young.len().max(heap_len)];
        let mut next_nursery = Vec::new();
        let mut young_live = 0usize;
        let mut promoted_objs: Vec<ObjId> = Vec::new();

        for oid in prev_nursery {
            if oid.0 >= self.young.len() || !self.young[oid.0] || seen[oid.0] {
                continue;
            }
            seen[oid.0] = true;
            if young_marked[oid.0] {
                let next_age = self.age[oid.0].saturating_add(1);
                if next_age >= self.tenure_threshold {
                    self.young[oid.0] = false;
                    self.age[oid.0] = 0;
                    self.old_live += 1;
                    self.promotions += 1;
                    stats.promoted += 1;
                    promoted_objs.push(oid);
                } else {
                    self.age[oid.0] = next_age;
                    young_live += 1;
                    next_nursery.push(oid);
                }
            } else {
                self.young[oid.0] = false;
                self.age[oid.0] = 0;
                self.remembered_obj_flag[oid.0] = false;
                stats.reclaimed_young += 1;
                reclaim_young(oid);
            }
        }

        // Any newly promoted object that still references a surviving young
        // object MUST enter the remembered set so the next minor GC retains it.
        for old_oid in promoted_objs {
            let mut has_young_edge = false;
            trace_edges(old_oid, &mut |target| {
                if target.0 < self.young.len() && self.young[target.0] {
                    has_young_edge = true;
                }
            });
            if has_young_edge {
                self.cards.mark_dirty(old_oid.0);
                if !self.remembered_obj_flag[old_oid.0] {
                    self.remembered_obj_flag[old_oid.0] = true;
                    self.remembered_objs.push(old_oid);
                }
            }
        }

        // Any previously remembered old object that STILL points to a surviving
        // young object must stay in the remembered set for the next minor cycle.
        for owner in remembered_objs {
            if owner.0 >= self.young.len() || self.young[owner.0] {
                continue;
            }
            let mut has_young_edge = false;
            trace_edges(owner, &mut |target| {
                if target.0 < self.young.len() && self.young[target.0] {
                    has_young_edge = true;
                }
            });
            if has_young_edge {
                self.cards.mark_dirty(owner.0);
                if !self.remembered_obj_flag[owner.0] {
                    self.remembered_obj_flag[owner.0] = true;
                    self.remembered_objs.push(owner);
                }
            }
        }

        for env in remembered_envs {
            let mut has_young_edge = false;
            trace_env_edges(env, &mut |target| {
                if target.0 < self.young.len() && self.young[target.0] {
                    has_young_edge = true;
                }
            });
            if has_young_edge && env.0 < self.remembered_env_flag.len() && !self.remembered_env_flag[env.0] {
                self.remembered_env_flag[env.0] = true;
                self.remembered_envs.push(env);
            }
        }

        self.nursery = next_nursery;
        self.young_live = young_live;
        self.minor_collections += 1;
        stats
    }

    /// Returns a snapshot of current generational and incremental GC counters.
    pub fn stats(&self) -> GenerationalGcStats {
        GenerationalGcStats {
            young_live: self.young_live,
            old_live: self.old_live,
            nursery_len: self.nursery.len(),
            remembered_objs: self.remembered_objs.len(),
            remembered_envs: self.remembered_envs.len(),
            dirty_cards: self.cards.dirty_count(),
            minor_collections: self.minor_collections,
            promotions: self.promotions,
            barriers_hit: self.barriers_hit,
            incremental_steps: self.marker.steps,
            incremental_cycles: self.marker.cycles,
            exact_root_slots: self.roots.slots_len(),
            exact_root_frames: self.roots.frames_len(),
            stack_map_entries: self.roots.stack_maps_len(),
            phase: self.marker.phase().into(),
        }
    }

    #[inline]
    pub fn set_tenure_threshold(&mut self, cycles: u8) {
        self.tenure_threshold = cycles.max(1);
    }

    #[inline]
    pub fn set_nursery_limit(&mut self, limit: usize) {
        self.nursery_limit = limit.max(1);
    }
}
