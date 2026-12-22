//! Per-level memory of observed terrain and of squares the caller told of, passability, shortest routes through
//! known squares, and the frontier.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};

use serde::{Deserialize, Serialize};

use crate::glyphs::{
    BLIND, Base, HALLU, Shade, feature_name, find_word, is_corridor_engraving, is_engraving_text,
    is_floor_engraving, is_item, is_monster, is_warning, is_word, liquid_name, shade, trap_kind,
};
use crate::screen::View;
use crate::types::{MAP_SQUARES, Pos, SquareSet};

/// Remembered refused steps per level; the oldest is forgotten beyond this.
pub const REFUSED_STEPS: usize = 64;

/// Remembered ground a route may enter. Water and lava (`}`) are not ground: routes, like the game's own travel,
/// never cross them, unless a wet route is asked for, which may enter water, or a lava route, which may enter water
/// and lava.
const PASSABLE: &[char] = &['.', '#', '<', '>', '^', '{', '_', '\\'];

/// What a route may enter besides ground: nothing more (`Dry`), also remembered water (`Wet`), also remembered water
/// and lava (`Lava`), or less: no square beside remembered water past the start (`Inland`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Ground {
    #[default]
    Dry,
    Wet,
    Lava,
    Inland,
}

/// Sea-monster sightings remembered per level; the oldest is forgotten beyond this.
pub const SIGHTINGS: usize = 6;

/// A sea monster (`;`) the screen showed: its square, colour and the turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sighting {
    pub pos: Pos,
    pub shade: Shade,
    pub turn: Option<u32>,
}

/// Which remembered squares a route may enter: all of them (`Known`), or only those the screen has shown (`Shown`),
/// leaving out the squares the caller told of.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Squares {
    #[default]
    Known,
    Shown,
}

/// What a `+` is: a closed door and a spellbook are both drawn `+`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plus {
    Door,
    Object,
    DoorOrObject,
}

/// What the game said about a square the hero stood on: the notes merged across readings (`There is …`, `You see
/// here …`, engraving read-outs, trap sentences), the turn of the last reading, and whether the game has since
/// reported an object reaching or leaving the square, which leaves the notes stale.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Underfoot {
    pub notes: Vec<String>,
    pub turn: Option<u32>,
    pub stale: bool,
}

/// A farlook or `:` reading of a square: the game's description, and the turn, glyph and colour when it was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inspection {
    pub description: String,
    pub turn: Option<u32>,
    pub glyph: char,
    pub shade: Shade,
}

/// Up to eight squares, such as those a route can move to from one square, in the order added.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Near {
    buf: [Pos; 8],
    len: u8,
}

impl Near {
    /// The neighbours `q` of `p`, in `DIRS` order, for which `keep(key, q)` holds, `key` stepping from `p` to `q`.
    fn around(p: Pos, keep: impl Fn(u8, Pos) -> bool) -> Near {
        let mut out = Near::default();
        for (key, q) in p.neighbours() {
            if keep(key, q) {
                out.push(q);
            }
        }
        out
    }

    pub fn push(&mut self, p: Pos) {
        if (self.len as usize) < self.buf.len() {
            self.buf[self.len as usize] = p;
            self.len += 1;
        }
    }

    pub fn as_slice(&self) -> &[Pos] {
        &self.buf[..self.len as usize]
    }

    pub fn len(&self) -> usize {
        self.len as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// A route search's cost to a square: refused steps, remembered traps crossed, steps, steps into water; compared
/// in that order.
type Cost = (u16, u16, u16, u16);

/// Shortest routes from one start square, reused across searches.
#[derive(Clone)]
pub struct Paths {
    previous: Box<[Option<Pos>; MAP_SQUARES]>,
    cost: Box<[Cost; MAP_SQUARES]>,
    reached: SquareSet,
    /// Squares to expand, by cost and then the order they were queued, so equal-cost ties go first come, first
    /// served; its capacity is kept across searches.
    queue: BinaryHeap<Reverse<(Cost, u32, u16)>>,
}

impl Default for Paths {
    fn default() -> Paths {
        Paths {
            previous: Box::new([None; MAP_SQUARES]),
            cost: Box::new([(0, 0, 0, 0); MAP_SQUARES]),
            reached: SquareSet::new(),
            queue: BinaryHeap::new(),
        }
    }
}

impl Paths {
    /// Whether the last search reached `p`.
    pub fn reaches(&self, p: Pos) -> bool {
        self.reached.contains(p)
    }

    /// Refused steps on the route from the start to `p`, if reached.
    pub fn refused(&self, p: Pos) -> Option<u16> {
        let i = p.index()?;
        self.reached.contains(p).then(|| self.cost[i].0)
    }

    /// Steps from the start to `p`, if reached.
    pub fn distance(&self, p: Pos) -> Option<u32> {
        let i = p.index()?;
        self.reached.contains(p).then(|| u32::from(self.cost[i].2))
    }

    /// The route to `target`, excluding the start, written into `out`; false if not reached. Each square's cost
    /// exceeds that of the square it was reached from, so the walk back ends at the start.
    pub fn route(&self, target: Pos, out: &mut Vec<Pos>) -> bool {
        out.clear();
        if !self.reached.contains(target) {
            return false;
        }
        let mut at = target;
        while let Some(back) = at.index().and_then(|i| self.previous[i]) {
            out.push(at);
            at = back;
        }
        out.reverse();
        true
    }

    /// The reached squares, row then column.
    pub fn reached(&self) -> &SquareSet {
        &self.reached
    }
}

/// Everything remembered about one level.
#[derive(Clone)]
pub struct Level {
    /// Stable id, numbered from 1 in the order levels were first seen.
    pub id: u16,
    /// The status-line location when it was first seen, such as `Dlvl:3`.
    pub label: String,
    /// Remembered glyph and colour by square; `'\0'` where nothing is known.
    terrain: Box<[char; MAP_SQUARES]>,
    colours: Box<[Option<Base>; MAP_SQUARES]>,
    /// Squares assumed floor because the hero stood there before any glyph showed.
    pub inferred_floor: SquareSet,
    /// Squares that ever showed a glyph.
    pub seen: SquareSet,
    /// Squares the last screen of this level showed a monster on.
    monsters: SquareSet,
    /// Squares the caller told of that the screen has not shown since: what is remembered of them is what was
    /// told.
    pub told: SquareSet,
    /// Squares known only as showing an object.
    pub object_squares: SquareSet,
    /// Squares showing a `+` that may be a closed door or an object: routes neither enter nor leave them
    /// diagonally.
    pub maybe_doors: SquareSet,
    /// Open doors: `|` or `-` drawn brown or yellow.
    pub open_doors: SquareSet,
    /// Graves: `|` drawn white, which a wall is not.
    pub graves: SquareSet,
    /// Squares that show an engraving: a bright blue `` ` `` on room floor, remembered as floor `.`, or a bright
    /// blue `#` in a corridor.
    pub engravings: SquareSet,
    /// Times the hero stood on each square, counted once per turn.
    pub visits: BTreeMap<Pos, u32>,
    pub inspections: BTreeMap<Pos, Inspection>,
    /// Trap names the game gave for the hero's square (`There is a dart trap here.`).
    pub trap_kinds: BTreeMap<Pos, String>,
    /// Monster glyphs a farlook named as statues, with the colour shown.
    pub statues: BTreeMap<Pos, (char, Shade)>,
    pub underfoot: BTreeMap<Pos, Underfoot>,
    /// The last `SIGHTINGS` sea monsters seen, one per square, oldest first.
    pub sightings: Vec<Sighting>,
    /// Refused steps as (square, direction key), oldest first, and the squares they start from.
    refused: Vec<(Pos, u8)>,
    refused_from: SquareSet,
}

impl Level {
    pub fn new(id: u16, label: &str) -> Level {
        Level {
            id,
            label: label.to_owned(),
            terrain: Box::new(['\0'; MAP_SQUARES]),
            colours: Box::new([None; MAP_SQUARES]),
            inferred_floor: SquareSet::new(),
            seen: SquareSet::new(),
            monsters: SquareSet::new(),
            told: SquareSet::new(),
            object_squares: SquareSet::new(),
            maybe_doors: SquareSet::new(),
            open_doors: SquareSet::new(),
            graves: SquareSet::new(),
            engravings: SquareSet::new(),
            visits: BTreeMap::new(),
            inspections: BTreeMap::new(),
            trap_kinds: BTreeMap::new(),
            statues: BTreeMap::new(),
            underfoot: BTreeMap::new(),
            sightings: Vec::with_capacity(SIGHTINGS + 1),
            refused: Vec::with_capacity(REFUSED_STEPS + 1),
            refused_from: SquareSet::new(),
        }
    }

    pub fn terrain(&self, p: Pos) -> Option<char> {
        p.index().map(|i| self.terrain[i]).filter(|&ch| ch != '\0')
    }

    pub fn colour(&self, p: Pos) -> Option<Base> {
        p.index().and_then(|i| self.colours[i])
    }

    /// The remembered glyph at `p` unless the caller told of it: what the screen showed or the game said.
    pub fn observed(&self, p: Pos) -> Option<char> {
        self.terrain(p).filter(|_| !self.told.contains(p))
    }

    /// The remembered squares with their glyphs, row then column.
    pub fn known(&self) -> impl Iterator<Item = (Pos, char)> + '_ {
        self.terrain
            .iter()
            .enumerate()
            .filter(|&(_, &g)| g != '\0')
            .map(|(i, &g)| (Pos::from_index(i), g))
    }

    pub fn remember_terrain(&mut self, p: Pos, ch: char, colour: Option<Base>) {
        let Some(i) = p.index() else {
            return;
        };
        if colour.is_some() || self.terrain[i] != ch {
            self.colours[i] = colour;
        }
        self.terrain[i] = ch;
        self.inferred_floor.remove(p);
    }

    /// Takes in every map square of a screen in normal play: terrain, objects, doors, engravings and the hero's
    /// square. A remembered trap whose square the screen shows with other terrain is forgotten, with its name and
    /// the notes underfoot that describe it: the game draws every trap it has seen. What the caller told of a
    /// square is forgotten once the screen shows the square or the hero stands on it. A sea monster shown while
    /// the hero is neither blind nor hallucinating is a sighting.
    pub fn observe(&mut self, view: &View) {
        let blind = view.cond.contains(BLIND);
        let sighted = !blind && !view.cond.contains(HALLU);
        self.monsters.clear();
        for i in 0..MAP_SQUARES {
            let p = Pos::from_index(i);
            let cell = view.grid.cell(p);
            let ch = cell.ch;
            let colour = shade(cell.fg, cell.bold);
            // Open air draws as a cyan blank, as the Plane of Air shows it in sight and the Plane of Water inside its
            // bubbles: ground a route may cross. Any other blank is nothing seen.
            if ch == ' ' && colour.base == Base::Cyan && !blind && Some(p) != view.hero {
                self.seen.insert(p);
                self.forget_told(p);
                self.remember_square(p, '.', colour, None, false);
                continue;
            }
            if Some(p) == view.hero || ch == ' ' || is_warning(ch, colour) || ch == 'I' {
                continue;
            }
            let statue = !self.statues.is_empty() && self.statues.get(&p) == Some(&(ch, colour));
            if is_monster(ch) && !statue {
                self.monsters.insert(p);
                // A monster sensed while blind does not show its square.
                if !blind {
                    self.seen.insert(p);
                }
                if ch == ';' && sighted {
                    self.sightings.retain(|s| s.pos != p);
                    let turn = view.status.turn;
                    self.sightings.push(Sighting {
                        pos: p,
                        shade: colour,
                        turn,
                    });
                    if self.sightings.len() > SIGHTINGS {
                        self.sightings.remove(0);
                    }
                }
                continue;
            }
            self.seen.insert(p);
            let plus = (ch == '+').then(|| plus_kind(view, Some(self), p));
            // An object drawn on a told square covers what was told of it, which stands.
            let covers =
                is_item(ch) || statue || matches!(plus, Some(Plus::Object | Plus::DoorOrObject));
            if !(covers && self.told.contains(p)) {
                self.forget_told(p);
            }
            // The Rogue level draws every doorway as `+` and has no doors to close: one in a wall line is a doorway,
            // entered only straight, as an open door is.
            if view.status.rogue && plus == Some(Plus::Door) {
                self.remember_square(p, '.', colour, None, false);
                self.open_doors.insert(p);
                continue;
            }
            self.remember_square(p, ch, colour, plus, statue);
        }
        if view.status.rogue {
            self.rogue_stairs(view);
        }
        if let Some(hero) = view.hero
            && let Some(i) = hero.index()
        {
            self.seen.insert(hero);
            self.forget_told(hero);
            self.object_squares.remove(hero);
            if self.terrain[i] == '\0' {
                self.terrain[i] = '.';
                self.inferred_floor.insert(hero);
            }
        }
    }

    /// Takes in the squares the caller tells of: `told(p)` is the glyph and colour it gives for `p`, `None` where
    /// it tells nothing. A square is learned only where no terrain is remembered, under an object the screen
    /// showed too; it is decoded as `observe` decodes a square on screen, so a monster, an `I` or a warning tells
    /// nothing of its square, nor an object of one already known to hold one, and it is marked told, not seen.
    /// Returns how many squares were learned.
    pub fn learn(&mut self, told: impl Fn(Pos) -> Option<(char, Shade)>) -> u32 {
        let mut learned = 0;
        for i in 0..MAP_SQUARES {
            let p = Pos::from_index(i);
            let Some((ch, colour)) = told(p) else {
                continue;
            };
            if self.terrain[i] != '\0'
                || self.object_squares.contains(p) && (is_item(ch) || ch == '+')
                || self.told.contains(p)
                || is_monster(ch)
                || is_warning(ch, colour)
                || ch == 'I'
            {
                continue;
            }
            let plus = (ch == '+').then(|| {
                let around = |q| told(q).map(|(ch, _)| ch).or_else(|| self.terrain(q));
                plus_among(|q| around(q).unwrap_or(' '), None, p)
            });
            self.remember_square(p, ch, colour, plus, false);
            self.told.insert(p);
            learned += 1;
        }
        learned
    }

    /// Remembers what the square `p` holds from its glyph and colour, a monster's aside: an object (a `statue`,
    /// or a `+` that `plus` says may be one) or terrain, with its engraving and open door.
    fn remember_square(
        &mut self,
        p: Pos,
        ch: char,
        colour: Shade,
        plus: Option<Plus>,
        statue: bool,
    ) {
        let Some(i) = p.index() else {
            return;
        };
        mark(&mut self.maybe_doors, p, plus == Some(Plus::DoorOrObject));
        if is_item(ch) || statue || matches!(plus, Some(Plus::Object | Plus::DoorOrObject)) {
            if self.terrain[i] == '\0' {
                self.object_squares.insert(p);
            }
            return;
        }
        self.object_squares.remove(p);
        // A gray `#` drawn over remembered floor, liquid or a trap is a cloud passing over it: no corridor replaces
        // them, and the terrain under the cloud stays what it was. The Plane of Air keeps no memory of what the hero
        // saw and draws every square out of sight as a gray `#`: there one is a cloud, or air out of sight, and is
        // remembered as drawn.
        if ch == '#'
            && !self.air()
            && !matches!(colour.base, Base::Green | Base::Cyan)
            && matches!(self.terrain[i], '.' | '}' | '^')
        {
            return;
        }
        let floor = is_floor_engraving(ch, colour);
        if ch != '^' && self.terrain[i] == '^' {
            self.forget_trap(p);
        }
        self.remember_terrain(p, if floor { '.' } else { ch }, Some(colour.base));
        let engraved = floor || is_corridor_engraving(ch, colour);
        mark(&mut self.engravings, p, engraved);
        let door = matches!(ch, '|' | '-') && colour.base == Base::Brown;
        mark(&mut self.open_doors, p, door);
        mark(&mut self.graves, p, ch == '|' && colour.base == Base::White);
    }

    /// On the Rogue level, which draws both staircases as `%` and food as `:`, the one `%` on screen not yet known
    /// as a staircase is the one the level lacks once the other is known.
    fn rogue_stairs(&mut self, view: &View) {
        let (mut up, mut down) = (false, false);
        for (_, g) in self.known() {
            up |= g == '<';
            down |= g == '>';
        }
        if up == down {
            return;
        }
        let mut unknown = None;
        for i in 0..MAP_SQUARES {
            let p = Pos::from_index(i);
            if view.grid.cell(p).ch != '%'
                || Some(p) == view.hero
                || matches!(self.terrain(p), Some('<' | '>'))
            {
                continue;
            }
            if unknown.replace(p).is_some() {
                return;
            }
        }
        if let Some(p) = unknown {
            self.remember_terrain(p, if up { '>' } else { '<' }, None);
        }
    }

    /// Forgets what the caller told of `p`, if it told anything.
    fn forget_told(&mut self, p: Pos) {
        let (true, Some(i)) = (self.told.remove(p), p.index()) else {
            return;
        };
        self.terrain[i] = '\0';
        self.colours[i] = None;
        for set in [
            &mut self.object_squares,
            &mut self.maybe_doors,
            &mut self.open_doors,
            &mut self.graves,
            &mut self.engravings,
        ] {
            set.remove(p);
        }
    }

    /// Whether this is the Plane of Air, where every gray `#` is a cloud: passable, but lightning strikes from it
    /// and inside one the hero may be deafened and paralysed, so routes cross as few as they can (see `paths`).
    pub fn air(&self) -> bool {
        self.label == "Air"
    }

    /// Whether `p` is a corridor: a `#` not drawn green (tree) or cyan (sink, iron bars).
    pub fn corridor(&self, p: Pos) -> bool {
        self.terrain(p) == Some('#') && !matches!(self.colour(p), Some(Base::Green | Base::Cyan))
    }

    /// The name of the remembered feature at `p`; a liquid is named by its colour, a trap by what the game said.
    /// A `{` is a sink when drawn white, as the game draws every sink, and a fountain otherwise: NetHack 5.0 draws
    /// a fountain bright blue.
    pub fn kind(&self, p: Pos) -> Option<&str> {
        match self.terrain(p)? {
            '{' if self.colour(p) == Some(Base::White) => Some("sink"),
            '}' => Some(
                self.colour(p)
                    .and_then(liquid_name)
                    .unwrap_or("water or lava"),
            ),
            '^' => Some(self.trap_kinds.get(&p).map_or("trap", String::as_str)),
            ch => feature_name(ch),
        }
    }

    /// Merges what the game said about the hero's square, and remembers the stairs or trap it names.
    ///
    /// Engraving read-outs and other notes are kept apart: notes of either kind replace the earlier notes of that
    /// kind and leave the other kind alone, so an item message keeps the engraving text and a fresh read-out
    /// replaces a worn one. A `:` reading describes the whole square, so its caller removes the square's entry
    /// first.
    pub fn note_underfoot(&mut self, p: Pos, notes: &[String], turn: Option<u32>) {
        let has_kind = |engraving: bool| notes.iter().any(|n| is_engraving_text(n) == engraving);
        let entry = self.underfoot.entry(p).or_default();
        entry.notes.retain(|n| !has_kind(is_engraving_text(n)));
        for note in notes {
            if !entry.notes.contains(note) {
                entry.notes.push(note.clone());
            }
        }
        entry.turn = turn;
        for note in notes {
            if let Some(stairs) = stairs_here(note) {
                self.remember_terrain(p, stairs, None);
            }
            if let Some(trap) = trap_kind(note) {
                self.remember_terrain(p, '^', None);
                self.trap_kinds.insert(p, trap.to_owned());
            }
        }
    }

    /// Forgets the trap at `p`: its name and the notes underfoot that describe it.
    fn forget_trap(&mut self, p: Pos) {
        self.trap_kinds.remove(&p);
        if let Some(underfoot) = self.underfoot.get_mut(&p) {
            underfoot.notes.retain(|note| trap_kind(note).is_none());
        }
    }

    /// Keeps the step from `p` in direction `key` out of routes, forgetting the oldest beyond `REFUSED_STEPS`.
    pub fn refuse(&mut self, p: Pos, key: u8) {
        self.refused.retain(|&step| step != (p, key));
        self.refused.push((p, key));
        if self.refused.len() > REFUSED_STEPS {
            self.refused.remove(0);
        }
        self.refused_from.clear();
        for &(q, _) in &self.refused {
            self.refused_from.insert(q);
        }
    }

    /// Forgets refused steps, which may depend on the hero rather than the terrain.
    pub fn clear_refused(&mut self) {
        self.refused.clear();
        self.refused_from.clear();
    }

    /// Whether the game checks the remembered terrain at `p` before a plain move enters it: water, lava, a trap,
    /// a coloured `#` such as a gas cloud, or a gray `#` beside remembered floor. A gray cloud draws as a corridor
    /// does, and a corridor square is never beside a room's floor but through a doorway, so there it may be a cloud
    /// over lava never seen uncovered.
    pub fn guarded(&self, p: Pos) -> bool {
        match self.terrain(p) {
            Some('}' | '^') => true,
            Some('#') => !self.corridor(p) || self.beside_floor(p),
            _ => false,
        }
    }

    /// Whether a square orthogonally beside `p` is floor the screen showed, not floor assumed under the hero.
    fn beside_floor(&self, p: Pos) -> bool {
        [(-1, 0), (1, 0), (0, -1), (0, 1)]
            .into_iter()
            .filter_map(|(dy, dx)| p.step(dy, dx))
            .any(|q| self.terrain(q) == Some('.') && !self.inferred_floor.contains(q))
    }

    /// Whether `p` is remembered water: a `}` in the colour the game draws water in.
    pub fn water(&self, p: Pos) -> bool {
        self.terrain(p) == Some('}') && self.colour(p).and_then(liquid_name) == Some("water")
    }

    /// Whether `p` is remembered lava: a `}` in the colour the game draws lava in.
    pub fn lava(&self, p: Pos) -> bool {
        self.terrain(p) == Some('}') && self.colour(p).and_then(liquid_name) == Some("lava")
    }

    /// Whether a route over `ground` may step into the liquid remembered at `p`: water on a wet or lava route, lava
    /// on a lava route.
    pub fn wades(&self, ground: Ground, p: Pos) -> bool {
        match ground {
            Ground::Wet => self.water(p),
            Ground::Lava => self.water(p) || self.lava(p),
            Ground::Dry | Ground::Inland => false,
        }
    }

    /// Whether `p` is remembered as the screen showed it, terrain or an object, rather than told of or assumed.
    pub fn remembered_shown(&self, p: Pos) -> bool {
        self.seen.contains(p)
            && !self.told.contains(p)
            && !self.inferred_floor.contains(p)
            && (self.terrain(p).is_some() || self.object_squares.contains(p))
    }

    /// Whether a square beside `p` is remembered water.
    pub fn shore(&self, p: Pos) -> bool {
        p.neighbours().any(|(_, q)| self.water(q))
    }

    /// Whether a route may enter `p`: remembered ground, an open door, a grave, or a square seen only under an
    /// object.
    pub fn passable(&self, p: Pos) -> bool {
        self.terrain(p).is_some_and(|ch| PASSABLE.contains(&ch))
            || self.open_doors.contains(p)
            || self.graves.contains(p)
            || self.object_squares.contains(p)
    }

    /// Whether a corridor walk may step onto `q`: ground or a door the screen has shown, but no coloured `#`.
    fn connects(&self, q: Pos) -> bool {
        let ch = self.terrain(q);
        !self.told.contains(q)
            && (ch.is_some_and(|ch| ch == '+' || PASSABLE.contains(&ch))
                || self.open_doors.contains(q))
            && (ch != Some('#') || self.corridor(q))
    }

    /// The squares the corridor at `p` connects to, of those the screen has shown: cardinal neighbours, and
    /// diagonal ones no cardinal path joins.
    pub fn corridor_links(&self, p: Pos) -> Near {
        let joins = |q| self.corridor(p) && self.corridor(q) && linked(p, q, |r| self.connects(r));
        Near::around(p, |key, q| self.connects(q) && (cardinal(key) || joins(q)))
    }

    /// Corridor squares the screen has shown beyond `p` that are not in `covered`, cardinal ones first.
    pub fn continuations(&self, p: Pos, covered: &SquareSet) -> Near {
        let corridor = |q| self.corridor(q) && !self.told.contains(q);
        let open = |q| !covered.contains(q) && corridor(q);
        let straight = Near::around(p, |key, q| cardinal(key) && open(q));
        if !straight.is_empty() {
            return straight;
        }
        let diagonal = |q| linked(p, q, corridor);
        Near::around(p, |key, q| !cardinal(key) && open(q) && diagonal(q))
    }

    /// Fills `paths` with shortest routes from `start` over `squares` avoiding `occupied`: fewest refused steps,
    /// then fewest remembered traps (on the Plane of Air, clouds count as traps), then fewest steps, as the game's
    /// own travel prefers. A `Wet` search may also
    /// enter remembered water, a `Lava` search remembered water and lava, and of routes otherwise equal either takes
    /// the one with fewest steps into them. An `Inland` search enters no square beside remembered water.
    pub fn paths(
        &self,
        start: Pos,
        occupied: &SquareSet,
        ground: Ground,
        squares: Squares,
        paths: &mut Paths,
    ) {
        paths.reached.clear();
        paths.queue.clear();
        let Some(si) = start.index() else {
            return;
        };
        paths.previous[si] = None;
        paths.cost[si] = (0, 0, 0, 0);
        paths.reached.insert(start);
        let mut order: u32 = 0;
        paths.queue.push(Reverse(((0, 0, 0, 0), order, si as u16)));
        let wet = |q| self.wades(ground, q);
        let shore = |q| ground == Ground::Inland && self.shore(q);
        let door = |p| self.open_doors.contains(p) || self.maybe_doors.contains(p);
        while let Some(Reverse((cost, _, index))) = paths.queue.pop() {
            let index = index as usize;
            if cost != paths.cost[index] {
                continue;
            }
            let p = Pos::from_index(index);
            let (refused, traps, length, wading) = cost;
            let refusing = self.refused_from.contains(p);
            for (key, q) in p.neighbours() {
                let ch = self.terrain(q);
                let Some(qi) = q.index() else {
                    continue;
                };
                let water = wet(q);
                if (q != start && occupied.contains(q))
                    || (squares == Squares::Shown && self.told.contains(q))
                    || !(self.passable(q) || water)
                    || shore(q)
                    || (ch == Some('#') && !self.corridor(q))
                    || (!cardinal(key) && (door(p) || door(q)))
                {
                    continue;
                }
                let step = (
                    refused + u16::from(refusing && self.refused.contains(&(p, key))),
                    traps + u16::from(ch == Some('^') || ch == Some('#') && self.air()),
                    length + 1,
                    wading + u16::from(water),
                );
                if paths.reached.contains(q) && paths.cost[qi] <= step {
                    continue;
                }
                paths.cost[qi] = step;
                paths.previous[qi] = Some(p);
                paths.reached.insert(q);
                order += 1;
                paths.queue.push(Reverse((step, order, qi as u16)));
            }
        }
    }

    /// The closed door nearest `hero` on the edge of the area that routes over remembered terrain reach from
    /// `goal`, searched into `paths`: the door a square no route reaches lies behind. `None` when no closed door
    /// edges that area.
    pub fn behind(&self, goal: Pos, hero: Pos, paths: &mut Paths) -> Option<Pos> {
        self.paths(goal, &SquareSet::new(), Ground::Dry, Squares::Known, paths);
        let mut door: Option<Pos> = None;
        for p in paths.reached().iter() {
            for (key, q) in p.neighbours() {
                let nearer = door.is_none_or(|d| q.chebyshev(hero) < d.chebyshev(hero));
                if cardinal(key) && self.terrain(q) == Some('+') && nearer {
                    door = Some(q);
                }
            }
        }
        door
    }

    /// A square that never showed a glyph and that the hero never stood beside.
    ///
    /// Standing on a square shows all of its neighbours; one still blank afterwards is solid rock.
    pub fn unknown(&self, q: Pos) -> bool {
        self.unknown_in(q, false)
    }

    /// A square that showed only a monster, and shows none now: a monster sensed beyond sight, by telepathy,
    /// detection or infravision, shows where it stands but not the ground under it, and the square goes blank again
    /// once it moves on. One standing in a lit room shows the floor once it moves.
    pub fn sensed(&self, q: Pos) -> bool {
        self.seen.contains(q)
            && self.terrain(q).is_none()
            && !self.object_squares.contains(q)
            && !self.told.contains(q)
            && !self.monsters.contains(q)
    }

    /// `unknown`, counting a square that showed only a monster as unknown when `sensed` is set.
    fn unknown_in(&self, q: Pos, sensed: bool) -> bool {
        (!self.seen.contains(q) || sensed && self.sensed(q))
            && !q.neighbours().any(|(_, n)| self.visits.contains_key(&n))
    }

    /// A square the hero has not stood on with an unknown square beside it in a cardinal direction.
    ///
    /// The game digs corridors one orthogonal step at a time, so the blank square diagonally past a corridor bend
    /// that a route cut across is no way on.
    pub fn frontier(&self, p: Pos) -> bool {
        self.frontier_in(p, false)
    }

    /// `frontier`, or one beside a square that showed only a monster: the frontier `frontier_targets` falls back
    /// on.
    pub fn frontier_sensed(&self, p: Pos) -> bool {
        self.frontier_in(p, true)
    }

    fn frontier_in(&self, p: Pos, sensed: bool) -> bool {
        !self.visits.contains_key(&p)
            && p.neighbours()
                .any(|(key, q)| cardinal(key) && self.unknown_in(q, sensed))
    }

    /// The unexplored squares beside remembered ground, nearest `from` first, at most `most`, written into `out`,
    /// each with whether only a monster showed there: what an exploration that found no frontier to reach still
    /// counts as unexplored.
    pub fn unexplored(&self, from: Pos, most: usize, out: &mut Vec<(Pos, bool)>) {
        out.clear();
        for i in 0..MAP_SQUARES {
            let q = Pos::from_index(i);
            if self.unknown_in(q, true)
                && q.neighbours()
                    .any(|(key, n)| cardinal(key) && self.passable(n))
            {
                out.push((q, self.sensed(q)));
            }
        }
        out.sort_unstable_by_key(|&(q, _)| (q.chebyshev(from), q));
        out.truncate(most);
    }

    /// For each connected group of reachable frontier squares, its target and route length, nearest group first,
    /// written into `out`. A square whose only routes take a step the game refused is not reachable: the game
    /// refuses it again, as a squeeze it does not let the hero through.
    ///
    /// A group's target is its farthest square that no walked square touches, such as the far end of a corridor seen
    /// but never walked. A group the walk has already passed alongside, such as the next strip of a dark room, has
    /// only squares a walked square touches; walking along it shows one more strip. Its target is then the square
    /// that shows the most unknown squares, nearest first, which steps across the strip into the unknown.
    ///
    /// With no such group, squares that showed only a monster count as unknown: a telepathic hero sees monsters
    /// far beyond the ground it has seen, and their squares would end exploration beside ground no one looked at.
    pub fn frontier_targets(&self, paths: &Paths, out: &mut Vec<(Pos, u32)>) {
        self.frontier_groups(paths, false, out);
        if out.is_empty() {
            self.frontier_groups(paths, true, out);
        }
    }

    /// `frontier_targets` over `frontier_in` with `sensed`.
    fn frontier_groups(&self, paths: &Paths, sensed: bool, out: &mut Vec<(Pos, u32)>) {
        out.clear();
        let mut edge = SquareSet::new();
        for p in paths
            .reached()
            .iter()
            .filter(|&p| self.frontier_in(p, sensed) && paths.refused(p) == Some(0))
        {
            edge.insert(p);
        }
        // Each square enters the stack once, as it leaves `edge`.
        let mut stack = [Pos::default(); MAP_SQUARES];
        // The nearest distance of each group, by the index of its target.
        let mut nearest = [0u32; MAP_SQUARES];
        for first in edge.clone().iter() {
            if !edge.remove(first) {
                continue;
            }
            stack[0] = first;
            let mut top = 1;
            let mut near = u32::MAX;
            let mut far: Option<(u32, Pos)> = None;
            let mut beside: Option<(Reverse<usize>, u32, Pos)> = None;
            while top > 0 {
                top -= 1;
                let p = stack[top];
                let d = paths.distance(p).unwrap_or(0);
                near = near.min(d);
                if p.neighbours().any(|(_, q)| self.visits.contains_key(&q)) {
                    let shows = p
                        .neighbours()
                        .filter(|&(_, q)| self.unknown_in(q, sensed))
                        .count();
                    let here = (Reverse(shows), d, p);
                    beside = Some(beside.map_or(here, |b| b.min(here)));
                } else {
                    far = far.max(Some((d, p)));
                }
                for (_, q) in p.neighbours() {
                    if edge.remove(q) {
                        stack[top] = q;
                        top += 1;
                    }
                }
            }
            let Some((d, target)) = far.or(beside.map(|(_, d, p)| (d, p))) else {
                continue;
            };
            if let Some(i) = target.index() {
                nearest[i] = near;
            }
            out.push((target, d));
        }
        out.sort_unstable_by_key(|&(p, d)| (p.index().map_or(0, |i| nearest[i]), p, d));
    }
}

fn cardinal(key: u8) -> bool {
    matches!(key, b'h' | b'j' | b'k' | b'l')
}

/// Whether the diagonal step from `p` to `q` joins squares that no cardinal path through `connects` joins.
fn linked(p: Pos, q: Pos, connects: impl Fn(Pos) -> bool) -> bool {
    !(connects(Pos::new(p.y, q.x)) || connects(Pos::new(q.y, p.x)))
}

/// Adds `p` to `set`, or removes it.
fn mark(set: &mut SquareSet, p: Pos, on: bool) {
    if on {
        set.insert(p);
    } else {
        set.remove(p);
    }
}

/// The stairs a note says are at the hero's square: `There is a staircase down here.` gives `>`.
fn stairs_here(note: &str) -> Option<char> {
    let trimmed = note.strip_suffix('.').unwrap_or(note);
    let head = trimmed.strip_suffix("here")?;
    if head.chars().next_back().is_some_and(is_word) {
        return None;
    }
    [
        ("staircase up", '<'),
        ("staircase down", '>'),
        ("ladder up", '<'),
        ("ladder down", '>'),
    ]
    .into_iter()
    .find(|(phrase, _)| find_word(note, phrase).is_some())
    .map(|(_, stairs)| stairs)
}

/// What a `+` at `p` is, from the screen around it and the level's memory.
///
/// A door sits in a wall line, so a `+` with a wall glyph continuing its line, or remembered as a door, is a door.
/// One on remembered ground, or with floor beside it both across and along, is in no wall line: an object. The
/// screen cannot tell the rest, such as a `+` at a corridor's end whose walls have not been seen.
pub fn plus_kind(view: &View, level: Option<&Level>, p: Pos) -> Plus {
    plus_among(|q| view.ch(q), level.and_then(|l| l.terrain(p)), p)
}

/// What a `+` at `p` is, from the glyph `around` gives for each square beside it and the terrain `remembered`
/// there.
fn plus_among(around: impl Fn(Pos) -> char, remembered: Option<char>, p: Pos) -> Plus {
    let beside = |dy, dx| p.step(dy, dx).map_or(' ', &around);
    let wall_line =
        beside(0, -1) == '-' || beside(0, 1) == '-' || beside(-1, 0) == '|' || beside(1, 0) == '|';
    if wall_line || remembered == Some('+') {
        return Plus::Door;
    }
    let across = beside(-1, 0) == '.' || beside(1, 0) == '.';
    let along = beside(0, -1) == '.' || beside(0, 1) == '.';
    if remembered.is_some() || (across && along) {
        Plus::Object
    } else {
        Plus::DoorOrObject
    }
}

/// The squares a walk to a closed door ends on: its orthogonal neighbours, as doors refuse diagonal moves.
pub fn door_sides(p: Pos) -> Near {
    Near::around(p, |key, _| cardinal(key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::glyphs::conditions;
    use crate::screen::Status;
    use crate::testkit::{STATUS1, STATUS2, grid, screen};
    use crate::types::{Colour, Grid};

    /// A view of `grid` in normal play with the hero at (`y`, `x`) on turn `turn`.
    fn view_at(grid: &Grid, y: u8, x: u8, turn: u32) -> View {
        View {
            grid: grid.clone(),
            rows: std::array::from_fn(|r| {
                let mut row = String::new();
                grid.row_text(r, &mut row);
                row
            }),
            cursor: Pos::new(y, x),
            message_rows: 1,
            status: Status {
                location: Some("Dlvl:3".to_owned()),
                dlvl: Some(3),
                turn: Some(turn),
                ..Status::default()
            },
            hero: Some(Pos::new(y, x)),
            normal: true,
            ..View::default()
        }
    }

    /// Map rows from terminal row 1, as default-coloured cells.
    fn map(rows: &[&str]) -> Grid {
        grid(&screen("", rows, STATUS1, STATUS2))
    }

    fn paint(grid: &mut Grid, y: usize, x: usize, fg: Colour, bold: bool) {
        grid.cells[y][x].fg = fg;
        grid.cells[y][x].bold = bold;
    }

    /// A level that observed `grid` with the hero standing at (`y`, `x`).
    fn observed(grid: &Grid, y: u8, x: u8) -> Level {
        let mut level = Level::new(1, "Dlvl:3");
        visit(&mut level, grid, y, x, 400);
        level
    }

    /// Observes `grid` with the hero at (`y`, `x`) and counts the visit.
    fn visit(level: &mut Level, grid: &Grid, y: u8, x: u8, turn: u32) {
        level.observe(&view_at(grid, y, x, turn));
        *level.visits.entry(Pos::new(y, x)).or_default() += 1;
    }

    fn search(level: &Level, start: Pos, occupied: &[Pos]) -> Paths {
        let mut blocked = SquareSet::new();
        for &q in occupied {
            blocked.insert(q);
        }
        let mut paths = Paths::default();
        level.paths(start, &blocked, Ground::Dry, Squares::Known, &mut paths);
        paths
    }

    fn route_on(
        ground: Ground,
        level: &Level,
        start: Pos,
        target: Pos,
        occupied: &[Pos],
    ) -> Option<Vec<Pos>> {
        let mut blocked = SquareSet::new();
        for &q in occupied {
            blocked.insert(q);
        }
        let mut paths = Paths::default();
        level.paths(start, &blocked, ground, Squares::Known, &mut paths);
        let mut out = Vec::new();
        paths.route(target, &mut out).then_some(out)
    }

    fn route(level: &Level, start: Pos, target: Pos, occupied: &[Pos]) -> Option<Vec<Pos>> {
        let paths = search(level, start, occupied);
        let mut out = Vec::new();
        paths.route(target, &mut out).then_some(out)
    }

    fn at(y: u8, x: u8) -> Pos {
        Pos::new(y, x)
    }

    /// Tells `level` of the map rows `rows`, from terminal row 1 down, each square in the default colour.
    fn tell(level: &mut Level, rows: &[&str]) -> u32 {
        level.learn(|p| {
            let row = rows.get(usize::from(p.y) - 1)?;
            let ch = char::from(*row.as_bytes().get(usize::from(p.x))?);
            (ch != ' ').then_some((ch, Shade::GRAY))
        })
    }

    fn frontier(level: &Level, start: Pos) -> Vec<(Pos, u32)> {
        let paths = search(level, start, &[]);
        let mut out = Vec::new();
        level.frontier_targets(&paths, &mut out);
        out
    }

    #[test]
    fn routes_cross_told_squares_and_the_frontier_stays_where_the_screen_left_it() {
        let mut level = observed(&map(&["", "   @#"]), 2, 3);
        let shown = frontier(&level, at(2, 3));
        assert_eq!(shown, [(at(2, 4), 1)]);
        assert!(route(&level, at(2, 3), at(2, 8), &[]).is_none());
        // The hero's `@` tells nothing, and neither does a square already remembered.
        assert_eq!(tell(&mut level, &["", "   @.###>"]), 4);
        assert_eq!(level.terrain(at(2, 4)), Some('#'));
        assert_eq!(
            route(&level, at(2, 3), at(2, 8), &[]),
            Some((4..=8).map(|x| at(2, x)).collect())
        );
        assert!(level.told.contains(at(2, 8)) && !level.seen.contains(at(2, 8)));
        assert_eq!(level.observed(at(2, 8)), None);
        let mut paths = Paths::default();
        level.paths(
            at(2, 3),
            &SquareSet::new(),
            Ground::Dry,
            Squares::Shown,
            &mut paths,
        );
        let mut edges = Vec::new();
        level.frontier_targets(&paths, &mut edges);
        assert_eq!(edges, shown);
        assert!(level.continuations(at(2, 4), &SquareSet::new()).is_empty());
    }

    #[test]
    fn terrain_told_under_an_object_stands_while_the_object_covers_it() {
        // Down stairs under a plate mail seen at first sight: the screen shows only the object.
        let mut level = observed(&map(&["", "   @..["]), 2, 3);
        assert!(level.object_squares.contains(at(2, 6)) && level.terrain(at(2, 6)).is_none());
        // An object told of an object square tells nothing; its terrain does.
        assert_eq!(tell(&mut level, &["", "      )"]), 0);
        assert_eq!(tell(&mut level, &["", "      >"]), 1);
        assert_eq!(level.terrain(at(2, 6)), Some('>'));
        // The object still drawn there leaves the stairs told.
        visit(&mut level, &map(&["", "   .@.["]), 2, 4, 401);
        assert_eq!(level.terrain(at(2, 6)), Some('>'));
        assert_eq!(
            route(&level, at(2, 4), at(2, 6), &[]),
            Some(vec![at(2, 5), at(2, 6)])
        );
        // Once the screen shows the square's own terrain, that replaces what was told.
        visit(&mut level, &map(&["", "   .@.."]), 2, 4, 402);
        assert_eq!(level.terrain(at(2, 6)), Some('.'));
        assert!(!level.told.contains(at(2, 6)));
    }

    #[test]
    fn a_told_square_is_replaced_once_the_screen_shows_it() {
        let mut level = observed(&map(&["", "   @#"]), 2, 3);
        assert_eq!(tell(&mut level, &["", "     |>"]), 2);
        assert_eq!(level.terrain(at(2, 5)), Some('|'));
        visit(&mut level, &map(&["", "   #@."]), 2, 4, 401);
        assert_eq!(level.terrain(at(2, 5)), Some('.'));
        assert!(!level.told.contains(at(2, 5)) && level.seen.contains(at(2, 5)));
        assert!(level.told.contains(at(2, 6)));
        // A square told once is not told again, and one the hero stands on is as if never told.
        assert_eq!(tell(&mut level, &["", "     .."]), 0);
        visit(&mut level, &map(&["", "   #.#@"]), 2, 6, 402);
        assert!(!level.told.contains(at(2, 6)) && level.inferred_floor.contains(at(2, 6)));
    }

    #[test]
    fn a_gray_cloud_beside_floor_or_over_lava_is_guarded() {
        // A cloud drawn over a square never seen uncovered, floor north and south of it: a corridor square is never
        // beside a room's floor, so the cloud may hide lava, and a plain move lets the game check the square.
        let level = observed(&map(&["", "   ...", "   .#.", "   @.."]), 4, 3);
        assert!(level.corridor(at(3, 4)) && level.guarded(at(3, 4)));
        // Lava remembered, then a cloud over it: still lava, and guarded.
        let mut g = map(&["", "   @.}"]);
        paint(&mut g, 2, 5, Colour::Red, false);
        let mut level = observed(&g, 2, 3);
        assert!(level.lava(at(2, 5)));
        visit(&mut level, &map(&["", "   @.#"]), 2, 3, 401);
        assert!(level.lava(at(2, 5)) && level.guarded(at(2, 5)));
    }

    #[test]
    fn coloured_structures_are_not_corridor_routes() {
        for colour in [Colour::Green, Colour::Cyan] {
            let mut g = map(&["", "   @#>"]);
            paint(&mut g, 2, 4, colour, false);
            let mut level = observed(&g, 2, 3);
            assert!(!level.corridor(at(2, 4)));
            assert!(route(&level, at(2, 3), at(2, 5), &[]).is_none());
            assert!(level.guarded(at(2, 4)));
            // Out of sight, the structure is still remembered.
            visit(&mut level, &map(&["", "   @ >"]), 2, 3, 401);
            assert!(route(&level, at(2, 3), at(2, 5), &[]).is_none());
        }
        let level = observed(&map(&["", "   @#>"]), 2, 3);
        assert!(level.corridor(at(2, 4)));
        assert!(!level.guarded(at(2, 4)));
        assert_eq!(
            route(&level, at(2, 3), at(2, 5), &[]),
            Some(vec![at(2, 4), at(2, 5)])
        );
    }

    #[test]
    fn an_occupied_corridor_blocks_its_route_until_it_clears() {
        let level = observed(&map(&["", " >#####@"]), 2, 7);
        assert!(route(&level, at(2, 7), at(2, 1), &[at(2, 6)]).is_none());
        let paths = search(&level, at(2, 7), &[]);
        assert_eq!(paths.distance(at(2, 1)), Some(6));
        // The start itself never blocks.
        assert!(route(&level, at(2, 7), at(2, 1), &[at(2, 7)]).is_some());
    }

    #[test]
    fn an_occupied_square_is_routed_around() {
        let rows = [" ------- ", " |@.>..| ", " |.....| ", " ------- "];
        let level = observed(&map(&rows), 2, 2);
        let path = route(&level, at(2, 2), at(2, 4), &[at(2, 3)]).unwrap_or_default();
        assert_eq!(path.last(), Some(&at(2, 4)));
        assert!(!path.contains(&at(2, 3)));
        assert_eq!(path.len(), 2);
    }

    #[test]
    fn routes_reach_a_door_side_and_end_on_the_target() {
        let rows = [" --------- ", " |.@.....| ", " |....*..| ", " ----+---- "];
        let level = observed(&map(&rows), 2, 3);
        assert_eq!(level.terrain(at(4, 5)), Some('+'));
        assert!(!level.passable(at(4, 5)));
        let sides = door_sides(at(4, 5));
        assert_eq!(sides.as_slice(), [at(4, 4), at(5, 5), at(3, 5), at(4, 6)]);
        let path = route(&level, at(2, 3), at(3, 5), &[]).unwrap_or_default();
        assert_eq!(path.last(), Some(&at(3, 5)));
        assert_eq!(path.len(), 2);
        assert_eq!(route(&level, at(3, 4), at(3, 5), &[]), Some(vec![at(3, 5)]));
        // The object at 6,3 lies on ground a route may cross.
        assert!(level.object_squares.contains(at(3, 6)));
        assert!(route(&level, at(2, 3), at(3, 6), &[]).is_some());
    }

    #[test]
    fn frontier_ignores_squares_under_monsters_or_objects_and_visited_edges() {
        let first = map(&[" -------", " |.....|", " |.d$.@.", " -------"]);
        let mut level = observed(&first, 3, 6);
        assert!(level.seen.contains(at(3, 3)));
        assert_eq!(level.terrain(at(3, 3)), None);
        assert!(level.frontier(at(3, 7)));
        assert!(!level.frontier(at(3, 4)));
        assert_eq!(frontier(&level, at(3, 6)), [(at(3, 7), 1)]);
        // A frontier square reached only by a step the game refused, as a squeeze it does not let the hero
        // through, is no target.
        let mut refusing = observed(&map(&["", "   @#"]), 2, 3);
        assert_eq!(frontier(&refusing, at(2, 3)), [(at(2, 4), 1)]);
        refusing.refuse(at(2, 3), b'l');
        assert_eq!(frontier(&refusing, at(2, 3)), []);
        let doorway = map(&[" -------", " |.....|", " |.d$..@", " -------"]);
        visit(&mut level, &doorway, 3, 7, 401);
        visit(&mut level, &first, 3, 6, 402);
        assert!(!level.frontier(at(3, 7)));
        assert_eq!(frontier(&level, at(3, 6)), []);
    }

    #[test]
    fn a_square_only_a_monster_showed_on_falls_back_into_the_frontier() {
        // A walled passage whose ground shows to 2,6; a telepathic hero sees a monster at 2,7, past the ground it
        // has seen. While it stands there, the square is no way on.
        let mut level = observed(&map(&["  -------", "  |@...d", "  -------"]), 2, 3);
        assert!(level.seen.contains(at(2, 7)) && level.terrain(at(2, 7)).is_none());
        assert_eq!(frontier(&level, at(2, 3)), []);
        // It moves on and the screen shows the square blank again: it never showed its ground, so the passage
        // goes on there.
        level.observe(&view_at(
            &map(&["  -------", "  |@...", "  -------"]),
            2,
            3,
            401,
        ));
        assert!(level.sensed(at(2, 7)) && !level.unknown(at(2, 7)));
        assert_eq!(frontier(&level, at(2, 3)), [(at(2, 6), 3)]);
        let mut left = Vec::new();
        level.unexplored(at(2, 3), 4, &mut left);
        assert_eq!(left, [(at(2, 7), true)]);
    }

    #[test]
    fn frontier_picks_each_groups_farthest_square_nearest_group_first() {
        let level = observed(&map(&["", "   @#####"]), 2, 3);
        assert_eq!(frontier(&level, at(2, 3)), [(at(2, 8), 5)]);
        // Two ways on, each its own group: east from the hero, and west past squares already walked.
        let mut level = observed(&map(&["", "##...@######"]), 2, 5);
        level.visits.insert(at(2, 4), 1);
        level.visits.insert(at(2, 3), 1);
        let targets = frontier(&level, at(2, 5));
        assert_eq!(targets, [(at(2, 11), 6), (at(2, 0), 5)]);
        // Groups as near as each other go in square order.
        let level = observed(&map(&["", "##...@######"]), 2, 5);
        assert_eq!(frontier(&level, at(2, 5)), [(at(2, 0), 5), (at(2, 11), 6)]);
    }

    #[test]
    fn a_dark_room_strip_already_passed_alongside_is_stepped_across() {
        // The hero walked down the west column of a dark room, seeing only the squares beside it.
        let g = map(&[" ---", " |..", " |..", " |..", " |..", " ---"]);
        let mut level = Level::new(1, "Dlvl:3");
        for (turn, y) in (2..=5).enumerate() {
            visit(&mut level, &g, y, 2, 400 + turn as u32);
        }
        assert_eq!(frontier(&level, at(5, 2)), [(at(4, 3), 1)]);
    }

    #[test]
    fn a_corridor_bend_cut_across_is_no_frontier() {
        let g = map(&["", "   ###", "     #", "     #"]);
        let mut level = Level::new(1, "Dlvl:3");
        for (turn, (y, x)) in [(2, 3), (2, 4), (3, 5), (4, 5)].into_iter().enumerate() {
            visit(&mut level, &g, y, x, 400 + turn as u32);
        }
        assert!(!level.frontier(at(2, 5)));
        assert_eq!(frontier(&level, at(4, 5)), []);
        assert_eq!(level.corridor_links(at(2, 3)).len(), 1);
        assert_eq!(level.corridor_links(at(4, 5)).len(), 1);
    }

    #[test]
    fn routes_never_cross_water_or_lava() {
        let mut g = map(&["", "   @}>"]);
        paint(&mut g, 2, 4, Colour::Blue, false);
        let level = observed(&g, 2, 3);
        assert_eq!(level.kind(at(2, 4)), Some("water"));
        assert!(level.guarded(at(2, 4)));
        assert!(!level.passable(at(2, 4)));
        assert!(route(&level, at(2, 3), at(2, 5), &[]).is_none());
        paint(&mut g, 2, 4, Colour::Red, false);
        assert_eq!(observed(&g, 2, 3).kind(at(2, 4)), Some("lava"));
        paint(&mut g, 2, 4, Colour::Green, false);
        assert_eq!(observed(&g, 2, 3).kind(at(2, 4)), Some("water or lava"));
    }

    #[test]
    fn a_white_brace_is_a_sink_and_a_bright_blue_one_a_fountain() {
        // NetHack 5.0's tty draws a sink in white, bold on the default colour with 8 colours or SGR 97 with 16, and
        // a fountain in bright blue (defsym.h).
        let mut g = map(&["", "   @{{{"]);
        paint(&mut g, 2, 4, Colour::Default, true);
        paint(&mut g, 2, 5, Colour::BrightWhite, false);
        paint(&mut g, 2, 6, Colour::Blue, true);
        let level = observed(&g, 2, 3);
        assert_eq!(level.kind(at(2, 4)), Some("sink"));
        assert_eq!(level.kind(at(2, 5)), Some("sink"));
        assert_eq!(level.kind(at(2, 6)), Some("fountain"));
    }

    #[test]
    fn wet_routes_cross_remembered_water_but_never_lava() {
        let mut g = map(&["", "   @}}>"]);
        for x in [4, 5] {
            paint(&mut g, 2, x, Colour::Blue, false);
        }
        let level = observed(&g, 2, 3);
        assert!(level.water(at(2, 4)) && level.water(at(2, 5)));
        assert!(route(&level, at(2, 3), at(2, 6), &[]).is_none());
        assert_eq!(
            route_on(Ground::Wet, &level, at(2, 3), at(2, 6), &[]),
            Some(vec![at(2, 4), at(2, 5), at(2, 6)])
        );
        // A monster in the water still blocks the route.
        assert!(route_on(Ground::Wet, &level, at(2, 3), at(2, 6), &[at(2, 5)]).is_none());
        // Bright blue is water too.
        paint(&mut g, 2, 5, Colour::BrightBlue, false);
        assert!(observed(&g, 2, 3).water(at(2, 5)));
        for colour in [Colour::Red, Colour::Green] {
            paint(&mut g, 2, 5, colour, false);
            let level = observed(&g, 2, 3);
            assert!(!level.water(at(2, 5)));
            assert!(route_on(Ground::Wet, &level, at(2, 3), at(2, 6), &[]).is_none());
        }
    }

    #[test]
    fn lava_routes_cross_remembered_lava_and_water() {
        let mut g = map(&["", "   @}}}>"]);
        paint(&mut g, 2, 4, Colour::Red, false);
        paint(&mut g, 2, 5, Colour::Blue, false);
        paint(&mut g, 2, 6, Colour::Red, false);
        let level = observed(&g, 2, 3);
        assert!(level.lava(at(2, 4)) && level.water(at(2, 5)) && !level.lava(at(2, 5)));
        assert!(route_on(Ground::Wet, &level, at(2, 3), at(2, 7), &[]).is_none());
        assert_eq!(
            route_on(Ground::Lava, &level, at(2, 3), at(2, 7), &[]),
            Some(vec![at(2, 4), at(2, 5), at(2, 6), at(2, 7)])
        );
        // A `}` of neither colour is neither.
        paint(&mut g, 2, 5, Colour::Green, false);
        assert!(route_on(Ground::Lava, &observed(&g, 2, 3), at(2, 3), at(2, 7), &[]).is_none());
    }

    #[test]
    fn inland_routes_keep_off_every_square_beside_water() {
        let rows = [
            " -------- ",
            " |@.....| ",
            " |..}...| ",
            " |......| ",
            " |.....>| ",
            " -------- ",
        ];
        let mut g = map(&rows);
        paint(&mut g, 3, 4, Colour::Blue, false);
        let level = observed(&g, 2, 2);
        assert!(level.shore(at(2, 3)) && level.shore(at(4, 5)) && !level.shore(at(5, 3)));
        let dry = route(&level, at(2, 2), at(5, 7), &[]).unwrap_or_default();
        assert_eq!(dry.len(), 5);
        assert!(dry.iter().any(|&p| level.shore(p)), "{dry:?}");
        let inland = route_on(Ground::Inland, &level, at(2, 2), at(5, 7), &[]).unwrap_or_default();
        assert_eq!(inland.len(), 7);
        assert!(!inland.iter().any(|&p| level.shore(p)), "{inland:?}");
        // A hero beside water may step away from it, but no inland route ends beside it.
        assert!(route_on(Ground::Inland, &level, at(2, 3), at(5, 7), &[]).is_some());
        assert!(route_on(Ground::Inland, &level, at(2, 2), at(2, 5), &[]).is_none());
        // Lava is no shore.
        paint(&mut g, 3, 4, Colour::Red, false);
        let level = observed(&g, 2, 2);
        let inland = route_on(Ground::Inland, &level, at(2, 2), at(5, 7), &[]).unwrap_or_default();
        assert_eq!(inland.len(), 5);
    }

    #[test]
    fn sea_monsters_shown_are_remembered_one_per_square_newest_last() {
        let mut level = Level::new(1, "Dlvl:3");
        let mut seen = |x: u8, turn: u32, cond: &str| {
            let mut g = map(&[" -------------- ", " |@...........| ", " -------------- "]);
            g.cells[2][usize::from(x)].ch = ';';
            paint(&mut g, 2, usize::from(x), Colour::Blue, false);
            let mut view = view_at(&g, 2, 2, turn);
            view.cond = conditions(cond);
            level.observe(&view);
            level
                .sightings
                .iter()
                .map(|s| (s.pos.x, s.turn))
                .collect::<Vec<_>>()
        };
        assert_eq!(seen(5, 400, ""), [(5, Some(400))]);
        assert_eq!(seen(6, 401, ""), [(5, Some(400)), (6, Some(401))]);
        assert_eq!(seen(5, 402, ""), [(6, Some(401)), (5, Some(402))]);
        // Hallucination and blindness show no sighting.
        assert_eq!(seen(7, 403, "Hallu").len(), 2);
        assert_eq!(seen(7, 404, "Blind").len(), 2);
        for x in 7..=12 {
            seen(x, 400 + u32::from(x), "");
        }
        let kept: Vec<u8> = level.sightings.iter().map(|s| s.pos.x).collect();
        assert_eq!(kept, [7, 8, 9, 10, 11, 12]);
        assert_eq!(level.sightings[0].shade, shade(Colour::Blue, false));
    }

    #[test]
    fn wet_routes_take_water_only_where_it_shortens_the_route() {
        let rows = [" ------- ", " |@.}.>| ", " |.....| ", " ------- "];
        let mut g = map(&rows);
        paint(&mut g, 2, 4, Colour::Blue, false);
        let level = observed(&g, 2, 2);
        // A dry route as short as the one through the water is taken instead.
        let path = route_on(Ground::Wet, &level, at(2, 2), at(2, 6), &[]).unwrap_or_default();
        assert_eq!(path.len(), 4);
        assert!(!path.iter().any(|&p| level.water(p)), "{path:?}");
        // Water across the room: the route crosses it once, where it is shortest.
        let rows = [" ------- ", " |@.}.>| ", " |..}..| ", " ------- "];
        let mut g = map(&rows);
        paint(&mut g, 2, 4, Colour::Blue, false);
        paint(&mut g, 3, 4, Colour::Blue, false);
        let level = observed(&g, 2, 2);
        assert!(route(&level, at(2, 2), at(2, 6), &[]).is_none());
        let path = route_on(Ground::Wet, &level, at(2, 2), at(2, 6), &[]).unwrap_or_default();
        assert_eq!(path, [at(2, 3), at(2, 4), at(2, 5), at(2, 6)]);
    }

    #[test]
    fn the_rogue_level_draws_its_doorways_and_staircases_in_its_own_symbols() {
        let rows = ["  |....|", "  |@...+##%", "  |....|"];
        let rogue = |level: &mut Level| {
            let mut view = view_at(&map(&rows), 2, 3, 400);
            view.status.rogue = true;
            level.observe(&view);
        };
        // Elsewhere a `+` in a wall line is a closed door no route passes.
        assert!(route(&observed(&map(&rows), 2, 3), at(2, 3), at(2, 9), &[]).is_none());
        // On the Rogue level it is a doorway, entered only straight.
        let mut level = Level::new(1, "Dlvl:18");
        rogue(&mut level);
        assert_eq!(level.terrain(at(2, 7)), Some('.'));
        let path = route(&level, at(2, 3), at(2, 9), &[]).unwrap_or_default();
        assert!(path.contains(&at(2, 7)) && path.last() == Some(&at(2, 9)));
        let from_below = route(&level, at(3, 6), at(2, 8), &[]).unwrap_or_default();
        assert_eq!(from_below.first(), Some(&at(2, 6)));
        // Both staircases draw as `%`: with the up stairs known, the other is the down stairs.
        assert_eq!(level.terrain(at(2, 10)), None);
        level.remember_terrain(at(2, 3), '<', None);
        rogue(&mut level);
        assert_eq!(level.terrain(at(2, 10)), Some('>'));
        // With neither known, a `%` stays what it shows.
        let mut level = Level::new(1, "Dlvl:18");
        rogue(&mut level);
        assert_eq!(level.terrain(at(2, 10)), None);
    }

    #[test]
    fn routes_cross_a_known_trap_only_without_another_route() {
        let level = observed(&map(&["", "   @#^#>"]), 2, 3);
        assert_eq!(
            route(&level, at(2, 3), at(2, 7), &[]),
            Some(vec![at(2, 4), at(2, 5), at(2, 6), at(2, 7)])
        );
        assert!(level.guarded(at(2, 5)) && level.kind(at(2, 5)) == Some("trap"));
        let rows = [" ------- ", " |@.^.>| ", " |.....| ", " ------- "];
        let level = observed(&map(&rows), 2, 2);
        let path = route(&level, at(2, 2), at(2, 6), &[]).unwrap_or_default();
        assert!(!path.contains(&at(2, 4)));
        assert_eq!(path.len(), 4);
    }

    #[test]
    fn routes_cross_squares_seen_only_under_objects() {
        let level = observed(&map(&["", "   @#$#>"]), 2, 3);
        assert!(level.object_squares.contains(at(2, 5)));
        assert_eq!(
            route(&level, at(2, 3), at(2, 7), &[]),
            Some(vec![at(2, 4), at(2, 5), at(2, 6), at(2, 7)])
        );
    }

    #[test]
    fn diagonal_corridor_steps_connect_unless_a_cardinal_path_joins_them() {
        let level = observed(&map(&["", "   @#", "     #", "      ##"]), 2, 3);
        assert_eq!(
            level.corridor_links(at(2, 4)).as_slice(),
            [at(2, 3), at(3, 5)]
        );
        assert_eq!(
            level.corridor_links(at(3, 5)).as_slice(),
            [at(2, 4), at(4, 6)]
        );
        assert_eq!(level.corridor_links(at(4, 7)).as_slice(), [at(4, 6)]);
        let bend = observed(&map(&["", "   @##", "     ##"]), 2, 3);
        assert_eq!(
            bend.corridor_links(at(2, 5)).as_slice(),
            [at(2, 4), at(3, 5)]
        );
        assert_eq!(bend.corridor_links(at(3, 6)).as_slice(), [at(3, 5)]);
        let mut covered = SquareSet::new();
        covered.insert(at(2, 4));
        assert_eq!(
            bend.continuations(at(2, 5), &covered).as_slice(),
            [at(3, 5)]
        );
        let diagonal = observed(&map(&["", "   @#", "     #"]), 2, 3);
        let mut covered = SquareSet::new();
        covered.insert(at(2, 3));
        assert_eq!(
            diagonal.continuations(at(2, 4), &covered).as_slice(),
            [at(3, 5)]
        );
    }

    #[test]
    fn mapped_corridors_have_endpoints_and_junctions() {
        let level = observed(
            &map(&["", "   @############", "         #", "         #"]),
            2,
            3,
        );
        assert_eq!(level.corridor_links(at(2, 9)).len(), 3);
        assert_eq!(level.corridor_links(at(2, 15)).len(), 1);
        assert_eq!(level.corridor_links(at(4, 9)).len(), 1);
        assert_eq!(level.corridor_links(at(2, 12)).len(), 2);
    }

    #[test]
    fn a_plus_is_a_door_in_a_wall_line_an_object_on_floor_or_undecided() {
        let rows = [" ---+--- ", " |.@.+.| ", " |.....| ", " ------- "];
        let level = observed(&map(&rows), 2, 3);
        assert_eq!(level.terrain(at(1, 4)), Some('+'));
        assert_eq!(level.terrain(at(2, 5)), None);
        assert!(level.object_squares.contains(at(2, 5)));
        assert!(!level.maybe_doors.contains(at(2, 5)));
        let rows = [" -----", " |...|", " |.@.+", " |...|  +", " -----"];
        let level = observed(&map(&rows), 3, 3);
        assert_eq!(level.terrain(at(3, 5)), Some('+'));
        assert!(level.maybe_doors.contains(at(4, 8)));
        assert!(level.object_squares.contains(at(4, 8)));
        let paths = search(&level, at(3, 3), &[]);
        assert_eq!(paths.distance(at(3, 4)), Some(1));
        assert!(!paths.reaches(at(4, 8)));
    }

    #[test]
    fn a_white_bar_is_a_grave_routes_cross_and_a_gray_one_a_wall() {
        let rows = [" -------", " |..|..|", " |..|..|", " |..|..|", " -------"];
        let mut g = map(&rows);
        paint(&mut g, 3, 4, Colour::White, true);
        let level = observed(&g, 2, 2);
        assert!(level.graves.contains(at(3, 4)));
        assert!(level.passable(at(3, 4)));
        assert!(!level.passable(at(2, 4)));
        assert_eq!(
            route(&level, at(3, 3), at(3, 5), &[]),
            Some(vec![at(3, 4), at(3, 5)])
        );
    }

    #[test]
    fn doors_are_neither_entered_nor_left_diagonally() {
        let rows = [" ----- ", " |...| ", " |...| ", " --|-- ", "   .   "];
        let mut g = map(&rows);
        paint(&mut g, 4, 3, Colour::Brown, false);
        let level = observed(&g, 2, 2);
        assert!(level.open_doors.contains(at(4, 3)));
        assert!(level.passable(at(4, 3)));
        assert_eq!(
            route(&level, at(2, 2), at(5, 3), &[]),
            Some(vec![at(3, 3), at(4, 3), at(5, 3)])
        );
        // From the corner square the door is only a diagonal away: the route steps beside it first.
        assert_eq!(
            route(&level, at(3, 2), at(4, 3), &[]),
            Some(vec![at(3, 3), at(4, 3)])
        );
    }

    #[test]
    fn a_bright_blue_backtick_is_engraved_floor_and_any_other_is_a_boulder() {
        let mut g = map(&["", "   @.`.>"]);
        paint(&mut g, 2, 5, Colour::Blue, true);
        let mut level = observed(&g, 2, 3);
        assert_eq!(level.terrain(at(2, 5)), Some('.'));
        assert!(level.engravings.contains(at(2, 5)));
        assert!(level.passable(at(2, 5)));
        assert!(!level.object_squares.contains(at(2, 5)));
        assert_eq!(
            route(&level, at(2, 3), at(2, 7), &[]).map(|r| r.len()),
            Some(4)
        );
        // Seen again without the engraving, the square stays floor and loses the flag.
        visit(&mut level, &map(&["", "   @...>"]), 2, 3, 401);
        assert!(!level.engravings.contains(at(2, 5)));
        assert_eq!(level.terrain(at(2, 5)), Some('.'));

        for (fg, bold) in [
            (Colour::Default, false),
            (Colour::Blue, false),
            (Colour::White, true),
        ] {
            let mut g = map(&["", "   @.`.>"]);
            paint(&mut g, 2, 5, fg, bold);
            let level = observed(&g, 2, 3);
            assert_eq!(level.terrain(at(2, 5)), Some('`'));
            assert!(!level.engravings.contains(at(2, 5)));
            assert!(!level.passable(at(2, 5)));
            assert!(route(&level, at(2, 3), at(2, 7), &[]).is_none());
        }
    }

    #[test]
    fn a_white_zero_is_a_warning_and_any_other_a_boulder() {
        let mut g = map(&["", "   @.0.>"]);
        paint(&mut g, 2, 5, Colour::Default, true);
        let level = observed(&g, 2, 3);
        assert_eq!(level.terrain(at(2, 5)), None);
        assert!(!level.object_squares.contains(at(2, 5)));

        let mut g = map(&["", "   @...>"]);
        let mut level = observed(&g, 2, 3);
        g.cells[2][5].ch = '0';
        paint(&mut g, 2, 5, Colour::White, false);
        visit(&mut level, &g, 2, 3, 401);
        assert_eq!(level.terrain(at(2, 5)), Some('.'));
        assert_eq!(
            route(&level, at(2, 3), at(2, 7), &[]).map(|r| r.len()),
            Some(4)
        );

        let level = observed(&map(&["", "   @.0.>"]), 2, 3);
        assert_eq!(level.terrain(at(2, 5)), Some('0'));
        assert!(route(&level, at(2, 3), at(2, 7), &[]).is_none());
    }

    #[test]
    fn a_bright_blue_corridor_square_is_an_engraved_corridor() {
        let mut g = map(&["", "   @###>"]);
        paint(&mut g, 2, 5, Colour::BrightBlue, false);
        let level = observed(&g, 2, 3);
        assert!(level.corridor(at(2, 5)));
        assert!(level.engravings.contains(at(2, 5)));
        assert!(!level.guarded(at(2, 5)));
        assert!(route(&level, at(2, 3), at(2, 7), &[]).is_some());
    }

    #[test]
    fn the_heros_square_is_inferred_floor_until_a_glyph_shows() {
        let mut level = observed(&map(&["", "   @"]), 2, 3);
        assert_eq!(level.terrain(at(2, 3)), Some('.'));
        assert!(level.inferred_floor.contains(at(2, 3)));
        visit(&mut level, &map(&["", "   .@"]), 2, 4, 401);
        assert!(!level.inferred_floor.contains(at(2, 3)));
        assert!(level.inferred_floor.contains(at(2, 4)));
    }

    #[test]
    fn a_blind_hero_does_not_see_the_square_of_a_sensed_monster() {
        let g = map(&["", "   @.  d"]);
        let mut view = view_at(&g, 2, 3, 400);
        view.cond = crate::glyphs::conditions("Blind");
        let mut level = Level::new(1, "Dlvl:3");
        level.observe(&view);
        assert!(!level.seen.contains(at(2, 7)));
        let level = observed(&g, 2, 3);
        assert!(level.seen.contains(at(2, 7)));
        assert_eq!(level.terrain(at(2, 7)), None);
    }

    #[test]
    fn a_statue_is_an_object_on_its_square() {
        let g = map(&[" ------- ", " |.@.d.| ", " ------- "]);
        let mut level = observed(&g, 2, 3);
        assert!(!level.object_squares.contains(at(2, 5)));
        level.statues.insert(at(2, 5), ('d', Shade::GRAY));
        visit(&mut level, &g, 2, 3, 401);
        assert!(level.object_squares.contains(at(2, 5)));
        assert!(level.passable(at(2, 5)));
    }

    #[test]
    fn features_are_named() {
        let level = observed(&map(&[" -------- ", " |.@_^.>| ", " -------- "]), 2, 3);
        assert_eq!(level.kind(at(2, 4)), Some("altar"));
        assert_eq!(level.kind(at(2, 5)), Some("trap"));
        assert_eq!(level.kind(at(2, 7)), Some("down stairs"));
        assert_eq!(level.kind(at(2, 6)), None);
        let known: Vec<(Pos, char)> = level.known().filter(|&(p, _)| p.y == 2).collect();
        assert_eq!(known.first(), Some(&(at(2, 1), '|')));
        assert_eq!(known.len(), 8);
    }

    #[test]
    fn underfoot_notes_name_stairs_and_traps() {
        let mut level = observed(&map(&[" ------- ", " |.@...| ", " ------- "]), 2, 3);
        let notes = ["There is a staircase down here.", "You see here a dagger."].map(String::from);
        level.note_underfoot(at(2, 3), &notes, Some(401));
        assert_eq!(level.terrain(at(2, 3)), Some('>'));
        assert!(!level.inferred_floor.contains(at(2, 3)));
        assert_eq!(level.underfoot[&at(2, 3)].notes, notes);
        let trap = ["There is a dart trap here.".to_owned()];
        level.note_underfoot(at(2, 4), &trap, Some(402));
        assert_eq!(level.terrain(at(2, 4)), Some('^'));
        assert_eq!(level.kind(at(2, 4)), Some("dart trap"));
        let event = ["A little dart shoots out at you!".to_owned()];
        level.note_underfoot(at(2, 5), &event, Some(403));
        assert_eq!(level.terrain(at(2, 5)), Some('.'));
        level.note_underfoot(at(2, 5), &["There is a ladder up here".to_owned()], None);
        assert_eq!(level.terrain(at(2, 5)), Some('<'));
        level.note_underfoot(
            at(2, 2),
            &["The staircase down here is narrow".to_owned()],
            None,
        );
        assert_eq!(level.terrain(at(2, 2)), Some('.'));
    }

    #[test]
    fn a_trap_drawn_after_the_hero_steps_off_is_remembered_and_forgotten_once_shown_plain() {
        let rows = |hero: u8, trap: char| {
            let mut row: Vec<char> = " |.....| ".chars().collect();
            row[4] = trap;
            row[hero as usize] = '@';
            [
                " ------- ".to_owned(),
                row.into_iter().collect(),
                " ------- ".to_owned(),
            ]
        };
        let shown = |hero: u8, trap: char| {
            let rows = rows(hero, trap);
            let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
            map(&rows)
        };
        // The hero stood on 4,2 and stepped off; the game now draws the trap there.
        let mut level = observed(&shown(4, '.'), 2, 4);
        assert_eq!(level.terrain(at(2, 4)), Some('.'));
        visit(&mut level, &shown(5, '^'), 2, 5, 401);
        assert_eq!(level.terrain(at(2, 4)), Some('^'));
        assert_eq!(level.kind(at(2, 4)), Some("trap"));
        // Described underfoot, it is named; shown plain from beside it, it is gone with its name and its note.
        let described = [
            "There is a rust trap here.".to_owned(),
            "You see here a dagger.".to_owned(),
        ];
        level.note_underfoot(at(2, 4), &described, Some(402));
        assert_eq!(level.kind(at(2, 4)), Some("rust trap"));
        visit(&mut level, &shown(5, '.'), 2, 5, 403);
        assert_eq!(level.terrain(at(2, 4)), Some('.'));
        assert!(level.trap_kinds.is_empty());
        assert_eq!(level.underfoot[&at(2, 4)].notes, ["You see here a dagger."]);
        // A trap under the hero stays while the hero hides it, and under a monster or an object too.
        level.note_underfoot(at(2, 4), &described[..1], Some(404));
        visit(&mut level, &shown(4, '.'), 2, 4, 405);
        visit(&mut level, &shown(5, 'd'), 2, 5, 406);
        visit(&mut level, &shown(5, ')'), 2, 5, 407);
        assert_eq!(level.kind(at(2, 4)), Some("rust trap"));
    }

    #[test]
    fn underfoot_notes_merge_engraving_text_with_other_notes() {
        let mut level = Level::new(1, "Dlvl:3");
        let p = at(2, 3);
        let read = [
            "Something is written here in the dust.",
            "You read: \"Elbereth\".",
        ]
        .map(String::from);
        level.note_underfoot(p, &read, Some(400));
        level.note_underfoot(p, &["You see here a dagger.".to_owned()], Some(401));
        assert_eq!(
            level.underfoot[&p].notes,
            [read[0].as_str(), read[1].as_str(), "You see here a dagger."]
        );
        assert_eq!(level.underfoot[&p].turn, Some(401));
        let worn = [
            "Something is written here in the dust.",
            "You read: \"Elb?reth\".",
        ]
        .map(String::from);
        level.note_underfoot(p, &worn, Some(405));
        assert_eq!(
            level.underfoot[&p].notes,
            ["You see here a dagger.", worn[0].as_str(), worn[1].as_str()]
        );
        level.note_underfoot(p, &["You see here 2 apples.".to_owned()], Some(406));
        assert_eq!(
            level.underfoot[&p].notes,
            [worn[0].as_str(), worn[1].as_str(), "You see here 2 apples."]
        );
    }

    #[test]
    fn refused_steps_are_bounded_and_routed_around() {
        let mut level = Level::new(1, "Dlvl:3");
        for x in 0..70 {
            level.refuse(at(2, x), b'l');
        }
        assert_eq!(level.refused.len(), REFUSED_STEPS);
        assert!(!level.refused.contains(&(at(2, 0), b'l')));
        assert!(level.refused.contains(&(at(2, 69), b'l')));
        level.refuse(at(2, 10), b'l');
        assert_eq!(level.refused.last(), Some(&(at(2, 10), b'l')));
        assert_eq!(level.refused.len(), REFUSED_STEPS);
        level.clear_refused();
        assert!(level.refused.is_empty());

        let rows = [" ------ ", " |@..>| ", " |....| ", " ------ "];
        let mut level = observed(&map(&rows), 2, 2);
        level.refuse(at(2, 2), b'l');
        let path = route(&level, at(2, 2), at(2, 5), &[]).unwrap_or_default();
        assert_eq!(path.first(), Some(&at(3, 3)));
        assert_eq!(path.last(), Some(&at(2, 5)));
        // A refused step is still taken when no route avoids it.
        let mut corridor = observed(&map(&["", "   @##>"]), 2, 3);
        corridor.refuse(at(2, 4), b'l');
        assert_eq!(
            route(&corridor, at(2, 3), at(2, 6), &[]).map(|r| r.len()),
            Some(3)
        );
    }

    #[test]
    fn remembered_terrain_keeps_its_colour_only_while_the_glyph_stays() {
        let mut level = Level::new(1, "Dlvl:3");
        let p = at(2, 3);
        level.remember_terrain(p, '#', Some(Base::Green));
        level.remember_terrain(p, '#', None);
        assert_eq!(level.colour(p), Some(Base::Green));
        level.remember_terrain(p, '.', None);
        assert_eq!(level.colour(p), None);
        level.remember_terrain(Pos::new(0, 3), '#', None);
        assert_eq!(level.terrain(Pos::new(0, 3)), None);
    }

    #[test]
    fn paths_are_reused_and_report_distances() {
        let level = observed(&map(&["", "   @#####"]), 2, 3);
        let mut paths = Paths::default();
        level.paths(
            at(2, 3),
            &SquareSet::new(),
            Ground::Dry,
            Squares::Known,
            &mut paths,
        );
        assert_eq!(paths.distance(at(2, 8)), Some(5));
        assert_eq!(paths.distance(at(2, 3)), Some(0));
        let mut out = vec![at(9, 9)];
        assert!(paths.route(at(2, 3), &mut out));
        assert!(out.is_empty());
        level.paths(
            at(2, 8),
            &SquareSet::new(),
            Ground::Dry,
            Squares::Known,
            &mut paths,
        );
        assert_eq!(paths.distance(at(2, 3)), Some(5));
        assert!(!paths.reaches(at(3, 3)));
        assert!(!paths.route(at(3, 3), &mut out));
        assert_eq!(paths.distance(at(3, 3)), None);
        assert_eq!(paths.reached().iter().count(), 6);
    }
}
