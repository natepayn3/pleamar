//! A `for`'s rows read once, and the rest stamped.
//!
//! A `for` over a model of `max 160` draws its body 160 times, and the compiler read it
//! 160 times: in a chat whose row carries cards, pieces and faces, that was most of
//! reading the scene (ola: 1.1 million instructions, 11–35 s). But every row is read the
//! same way: what changes from one to the next is only which row it is —its record
//! (`said.5.text` → `said.6.text`), its mark (`bub#m5` → `bub#m6`)— and where the lists
//! were when it started (its properties, instructions and copies counted from there).
//!
//! So a child of a row is read for real twice, and the second reading is checked against
//! the first one carried to its row: if the first, carried, gives exactly the second —
//! every instruction, property, rule, zone, name and scope, compared as printed—, the
//! rest of the rows are that second one carried to theirs, without reading them. If
//! anything differs, or the child does something carrying does not know how to carry
//! (a page, a hint, an error, a write to a scope outside the row), the rows are read
//! as always. What comes out is the same scene either way: carried is the same as read.
//!
//! Only names carry a row: a number written in the scene is never changed. That is why
//! a `for` without `key` whose body reads its `index` is always read (folding `index < 3`
//! makes rows that are not alike).

use super::*;

// ── what a row writes, noted ──────────────────────────────────────

/// A key of the compiler's maps, as noted: a name, or nothing (a key that is not one stops
/// stamping, if written while a row is read).
pub(super) trait Journaled {
    fn key(&self) -> Option<String>;
}

impl Journaled for String {
    fn key(&self) -> Option<String> {
        Some(self.clone())
    }
}
impl Journaled for str {
    fn key(&self) -> Option<String> {
        Some(self.to_owned())
    }
}
macro_rules! not_journaled {
    ($($t:ty),*) => {$(
        impl Journaled for $t {
            fn key(&self) -> Option<String> {
                None
            }
        }
    )*};
}
not_journaled!(usize, u64, u32, *const Node, (*const Node, Option<usize>, i64));

/// `let_props`: written by `let_prop`, which notes what was pushed.
pub(super) const LET_PROPS: u8 = 31;

/// What one row being read has written so far. Rows inside rows: one frame each, and a
/// write is noted in every frame open.
struct Frame {
    /// The scopes it was read under, by address: written, the row's own is noted (from
    /// `row_before`); any other stops it.
    base: Vec<*const Scope>,
    row: usize,
    /// Which row.
    of: RowOf,
    row_before: Option<Scope>,
    writes: Vec<(u8, String)>,
    let_props: Vec<(Expr, PropId)>,
    counters: Vec<(String, usize)>,
    refused: Option<String>,
}

thread_local! {
    static FRAMES: std::cell::RefCell<Vec<Frame>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Takes the frame a row's reading pushed out again, however the reading ends (a panic in the
/// compiler included): a frame left behind would note the next scene's writes.
struct FramePushed(bool);

impl FramePushed {
    fn pop(mut self) -> Frame {
        self.0 = false;
        FRAMES.with(|f| f.borrow_mut().pop()).expect("the frame pushed")
    }
}

impl Drop for FramePushed {
    fn drop(&mut self) {
        if self.0 {
            let _ = FRAMES.try_with(|f| f.borrow_mut().pop());
        }
    }
}

fn each_frame(f: impl FnMut(&mut Frame)) {
    FRAMES.with(|frames| frames.borrow_mut().iter_mut().for_each(f));
}

pub(super) fn wrote<K: Journaled + ?Sized>(m: u8, k: &K) {
    if m == LET_PROPS {
        return;
    }
    FRAMES.with(|frames| {
        let mut frames = frames.borrow_mut();
        if frames.is_empty() {
            return;
        }
        let key = k.key();
        for f in frames.iter_mut() {
            match &key {
                Some(s) => f.writes.push((m, s.clone())),
                None => {
                    f.refused.get_or_insert_with(|| format!("it writes the compiler's map {m} by a key that is not a name"));
                }
            }
        }
    });
}

/// A big `let` computed once, noted (`computed_once`).
pub(super) fn let_prop(e: &Expr, p: PropId) {
    each_frame(|f| f.let_props.push((e.clone(), p)));
}

/// A name made with the copies counter (`counted`): carried, its number is shifted.
pub(super) fn counted(prefix: &str, n: usize) {
    each_frame(|f| f.counters.push((prefix.to_owned(), n)));
}

/// A name read from a scope's own expressions: a row without `key` whose `index` is read is a
/// number in it, which carrying does not change (`show: r.index < 3` folds differently in each row).
pub(super) fn read_from(s: &Scope, n: &str) {
    let Some(var) = n.strip_suffix(".index") else { return };
    if !s.exprs.get(n).is_some_and(|e| e.constant().is_some()) {
        return;
    }
    // Only the row being read: a row's own rows (`for o in m.opts`) are numbered the same in every one.
    each_frame(|f| {
        let ours = match &s.row_of {
            Some(r) => r.site == f.of.site && r.k == f.of.k,
            // A record passed to a component (`Card(m)`): its `.index` is its number.
            None => s.alias.get(var).is_some_and(|t| *t == format!("{}.{}", f.of.model, f.of.k)),
        };
        if ours {
            f.refused.get_or_insert_with(|| "its row's `index` is read, and it is a number".to_owned());
        }
    });
}

/// Something carrying cannot do: the rows being read are read, all of them.
pub(super) fn refuse(why: &str) {
    each_frame(|f| {
        f.refused.get_or_insert_with(|| why.to_owned());
    });
}

/// A scope about to be written (`scope_mut_at`).
pub(super) fn touch_scope(s: &Rc<Scope>) {
    let p = Rc::as_ptr(s);
    each_frame(|f| {
        if let Some(i) = f.base.iter().position(|b| *b == p) {
            if i == f.row {
                if f.row_before.is_none() {
                    f.row_before = Some((**s).clone());
                }
            } else {
                f.refused.get_or_insert_with(|| "it writes a scope outside its row".to_owned());
            }
        }
    });
}

// ── which row ───────────────────────────────────────────────────

/// The scope of a `for`'s row: which `for` (by its node), which row, its record's name
/// and its model's.
#[derive(Clone, Debug)]
pub(super) struct RowOf {
    pub site: usize,
    pub k: usize,
    pub var: String,
    pub model: String,
    pub keyed: bool,
    /// Without `key`: the fact its presence reads (`model.count > k + 0.5`).
    pub count: Option<FactId>,
    /// Where the rows start (`for r in rows from first`): without `key`, `r.index` is it plus `k`.
    pub from: Expr,
}

// ── a row read ──────────────────────────────────────────────────

/// How long the lists a row writes were (where it started, or ended).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Starts {
    instrs: usize,
    props: usize,
    behaviors: usize,
    zblocks: usize,
    facts: usize,
    texts: usize,
    images: usize,
    prop_aliases: usize,
    types: usize,
    candidates: usize,
    rules: usize,
    scrolls: usize,
    zone_springs: usize,
    copies: usize,
    next_zparent: u32,
    /// Everything else, which a row being carried must leave as it was.
    others: Vec<usize>,
}

/// What a row reads besides its record: it has to be the same for the rows carried as for
/// the one they are carried from.
#[derive(Clone, Debug)]
pub(super) struct Inputs {
    base: Vec<usize>,
    row: usize,
    flags: String,
    /// The transforms it is drawn under (compared as trees: printed, they were most of the time).
    under: Vec<Transform>,
    /// The measure a text child is given, made just before it (`·measure`): carried, the other row's.
    measure: Option<(PropId, PropId)>,
}

impl PartialEq for Inputs {
    /// The same scopes around the row (each row's own is its own), and the same state.
    fn eq(&self, o: &Inputs) -> bool {
        self.row == o.row
            && self.flags == o.flags
            && self.under.len() == o.under.len()
            && self.under.iter().zip(&o.under).all(|(a, b)| same_transform(a, b))
            && self.base.len() == o.base.len()
            && self.base.iter().zip(&o.base).enumerate().all(|(i, (a, b))| i == self.row || a == b)
    }
}

/// What reading a child of a row did.
pub(super) struct Unit<'a> {
    row: RowOf,
    /// Its row's scope as it was when it started (with what the row's earlier children wrote).
    row_scope: Rc<Scope>,
    inputs: Inputs,
    at: Starts,
    end: Starts,
    instrs: Vec<Instr>,
    props: Vec<(&'static str, f32, Spring)>,
    behaviors: Vec<Behavior>,
    zblocks: Vec<crate::scene::ZBlock>,
    facts: Vec<(&'static str, f32)>,
    texts: Vec<(&'static str, String)>,
    images: Vec<(ImageSource, (u32, u32))>,
    prop_aliases: Vec<(&'static str, PropId)>,
    types: Vec<(String, FactType)>,
    candidates: Vec<Candidate>,
    rules: Vec<(&'a Node, Vec<Rc<Scope>>)>,
    scrolls: Vec<Scroll>,
    zone_springs: Vec<(String, PropId, PropId)>,
    maps: Vec<(u8, String, MapVal)>,
    let_props: Vec<(Expr, PropId)>,
    /// The names made with the copies counter while it was read: their prefix and number.
    counters: Vec<(String, usize)>,
    /// The row's scope, written: what was added or changed in it.
    row_writes: Option<ScopeWrites>,
    after: After,
}

pub(super) type Scroll = (String, PropId, Expr, Expr, Spring, FactId, Option<FactId>, bool);

/// The compiler's state as a row's child leaves it, which carrying sets as it was.
#[derive(Clone, Debug)]
struct After {
    last_size: Option<(Expr, Expr)>,
    last_alpha: Expr,
    resolved_name: Option<(usize, usize, String)>,
    noting: Option<(usize, usize)>,
    peeked: (usize, usize),
    named: (usize, usize),
    current_class: String,
    in_slot: bool,
    declaring_zone: bool,
}

/// A value of one of the compiler's maps, as a row left it.
#[derive(Clone, Debug)]
pub(super) enum MapVal {
    Gone,
    Member,
    Prop(PropId),
    Fact(FactId),
    Signal(SignalId),
    Text(TextId),
    Image(ImageId),
    Measure(PropId, PropId),
    Gesture(GestureId),
    Expr(Expr),
    Line(usize),
    Color(Color),
    Spring(Spring),
    Site((usize, usize)),
    ImageSite(((usize, usize), ImageId)),
    Name(String),
    Number(f32),
    Shader(u32),
}

#[derive(Clone, Debug, Default)]
struct ScopeWrites {
    exprs: Vec<(String, Expr)>,
    colors: Vec<(String, Color)>,
    strings: Vec<(String, String)>,
    contents: Vec<(String, Content)>,
    alias: Vec<(String, String)>,
    with_parts: Vec<String>,
    springs: Vec<(String, Spring)>,
    color_alpha: Vec<(String, Expr)>,
    loose: Vec<(String, usize)>,
}

/// What `for` each child of a row has learned: the last time it was read, and, once two
/// readings carry one onto the other, the one the rest are carried from.
#[derive(Default)]
pub(super) struct Stamps<'a> {
    learned: HashMap<(usize, usize), Learning<'a>>,
    /// Names to ids, for what a row reads from outside it under its own names: kept up to
    /// date as the lists grow.
    names: Names,
    /// The images' names by their id (the compiler's map the other way).
    image_names: HashMap<u32, String>,
    pub stamped: usize,
    pub read: usize,
    /// Seconds spent carrying, putting in, comparing and reading rows (`PLEAMAR_STAMP_LOG`).
    pub times: [f64; 4],
}

#[derive(Default)]
struct Learning<'a> {
    last: Option<Unit<'a>>,
    template: Option<Unit<'a>>,
    /// The template's nodes carrying leaves the same in every row: not walked again.
    unchanged: HashSet<usize>,
    refused: Option<String>,
    misses: usize,
}

#[derive(Default)]
struct Names {
    props: (usize, HashMap<usize, u32>),
    facts: (usize, HashMap<usize, u32>),
    texts: (usize, HashMap<usize, u32>),
}

/// The names not indexed yet, from where it was left (each list only grows while a scene is read).
fn index_names<T>(seen: &mut (usize, HashMap<usize, u32>), list: &[T], name: impl Fn(&T) -> &'static str) {
    for (k, item) in list.iter().enumerate().skip(seen.0) {
        seen.1.entry(name_key(name(item))).or_insert(k as u32);
    }
    seen.0 = seen.0.max(list.len());
}

fn name_key(n: &'static str) -> usize {
    n.as_ptr() as usize ^ (n.len() << 48)
}

thread_local! {
    /// Said by a test: stamping on or off on this thread, whatever `PLEAMAR_STAMP` says.
    static FORCED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// `PLEAMAR_STAMP=0` reads every row (to compare, or if stamping were ever wrong).
fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    FORCED.with(std::cell::Cell::get).unwrap_or_else(|| *ON.get_or_init(|| std::env::var("PLEAMAR_STAMP").map_or(true, |v| v != "0")))
}

fn telling() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("PLEAMAR_STAMP_LOG").is_some())
}

impl<'a> Compiler<'a> {
    /// The row of the innermost scope, if it is a `for`'s row and the child is read right in it.
    fn row_here(&self) -> Option<RowOf> {
        self.scopes.last().and_then(|s| s.row_of.clone())
    }

    fn starts(&self) -> Starts {
        let Scene {
            brought, scenes, libraries, props, instrs, behaviors, prop_aliases, zones, sources, zblocks, hints, zone_springs, nest: _, texts, images, fonts, facts,
            signals, layers, gestures, pose, postures, rules, surfaces, attachments, shaders, blur: _, blur_values, lens_image: _, lens_image_while: _, lens_every: _,
            lens_hold_while: _, keyboard_while: _, permissions: _, popups, models, types, locale: _, translations, text_versions, plugins, services, spans, copy_rules,
            pages, twin_of, wants_cursor: _, shader_clock: _, clock: _, rows: _,
        } = &self.e;
        let others = vec![
            brought.len(), scenes.len(), libraries.len(), zones.len(), sources.len(), hints.len(), zone_springs.len(), fonts.len(), signals.len(), layers.len(),
            gestures.len(), pose.len(), postures.len(), rules.len(), surfaces.len(), attachments.len(), shaders.len(), blur_values.len(), popups.len(),
            models.len(), translations.len(), text_versions.len(), plugins.len(), services.len(), spans.len(), copy_rules.len(), pages.len(), twin_of.len(),
            self.pending_surfaces.len(), self.pending_levels.len(), self.pending_reserves.len(), self.pending_zooms.len(), self.pending_margins.len(),
            self.pending_keyboards.len(), self.pending_rates.len(), self.pending_anchors.len(), self.pending_screens.len(), self.hint_at.len(),
            self.errors.len(), self.declared.len(), self.used.borrow().len(), self.open_pages.len(), self.page_defs.len(), self.translations.len(),
            self.instance_children.len(), self.groups.len(), self.zparents.len(), self.under.len(), self.scopes.len(), self.unrequested.borrow().len(),
            self.hiding_noted.borrow().len(), self.extra_noted.borrow().len(), self.twice_noted.borrow().len(),
            self.untranslated.borrow().iter().map(|s| s.len()).sum(), self.scene_let_lines.borrow().len(), self.page_reach.borrow().len(),
            LEFTOVER.with(|l| l.borrow().len()), LEFTOVER_SAID.with(|l| l.borrow().len()), self.generated.len(),
        ];
        Starts {
            instrs: instrs.len(),
            props: props.len(),
            behaviors: behaviors.len(),
            zblocks: zblocks.len(),
            facts: facts.len(),
            texts: texts.len(),
            images: images.len(),
            prop_aliases: prop_aliases.len(),
            types: types.len(),
            candidates: self.candidates.len(),
            rules: self.rules.len(),
            scrolls: self.scrolls.len(),
            zone_springs: self.zone_springs.len(),
            copies: self.copies,
            next_zparent: self.next_zparent,
            others,
        }
    }

    fn inputs(&self, row: usize) -> Inputs {
        let Compiler {
            e: _, auto_window, group_depth, hint_names: _, hint_at: _, type_index: _, generated: _, scrolls: _, row_scrolls: _, pending_surfaces: _,
            hover_mentions: _, declaring_zone, last_alpha: _, color_alpha: _, zone_springs: _, zone_springs_named: _, pending_levels: _, pending_reserves: _,
            pending_zooms: _, pending_margins: _, pending_keyboards: _, pending_rates: _, pending_anchors: _, pending_screens: _, files: _, strict_files: _,
            libraries: _, brought_scenes: _, event_fields: _, dirs: _, boundary_of: _, permissions_of: _, pass, next_origin, values: _, ambiguous: _,
            instance_children: _, from_library: _, unrequested: _, unwatched, hiding_noted: _, extra_noted: _, in_letters, in_cursor, translations: _,
            untranslated: _, props: _, facts: _, signals: _, texts: _, images: _, figures: _, shaders: _, models: _, measurements: _, gestures: _, zones: _,
            lets: _, let_lines: _, scene_let_lines: _, twice_noted: _, loose_lets: _, groups: _, colors: _, springs: _, candidates: _, zparents, next_zparent: _,
            zblock, rules: _, errors: _, declared: _, noting: _, scratch: _, resolved_name: _, symbols, used: _, current_class, scopes, components: _, copies: _,
            let_props: _, copy_props: _, later_copy, twins: _, bound: _, bound_twins: _, effects_depth, in_slot, last_size, imposed_measure, pending_keyboard: _, prop_sites: _, under,
            image_sites: _, arrays: _, elements: _, hoisted: _, in_hoisted, hoisting, top: _, rows: _, inner_cut: _, fold_scope, turns: _, folds: _, page_defs: _,
            page_of_file: _, page_names: _, page_parts: _, page_reach: _, open_pages: _, stamps: _,
        } = self;
        let flags = format!(
            "{:?}",
            (
                (auto_window.is_some(), group_depth, declaring_zone, pass, next_origin.to_bits(), unwatched.get(), in_letters.get(), in_cursor.get()),
                (zparents.last(), zblock, symbols, current_class, later_copy, effects_depth, in_slot, last_size.is_some(), imposed_measure.is_some()),
                (in_hoisted, hoisting, fold_scope),
            )
        );
        Inputs { base: scopes.iter().map(|s| Rc::as_ptr(s) as usize).collect(), row, flags, under: under.clone(), measure: *imposed_measure }
    }

    /// A child of a stack read where it may be a `for`'s row: carried from a row already
    /// read when it can be, read (and learned from) when not.
    pub(super) fn row_statement(&mut self, child: &'a Node, clips: &mut usize) -> R<()> {
        let Some(row) = self.row_here().filter(|_| enabled() && !self.symbols) else {
            return self.statement(child, clips);
        };
        // Inside a row being read (to learn from it), its own children are read: learning them
        // too cost more than it saved, as they are read only in the rows learned from.
        if FRAMES.with(|f| !f.borrow().is_empty()) {
            return self.statement(child, clips);
        }
        let key = (child as *const Node as usize, row.site);
        let at_row = self.scopes.len() - 1;
        let inputs = self.inputs(at_row);
        // Carried, if there is one to carry from.
        let carry = self.stamps.learned.get(&key).and_then(|l| l.template.as_ref()).filter(|t| t.row.k < row.k && t.inputs == inputs).is_some();
        if carry {
            let l = self.stamps.learned.get_mut(&key).unwrap();
            let template = l.template.take().unwrap();
            let mut unchanged = std::mem::take(&mut l.unchanged);
            let t0 = crate::clock::now();
            let carried = self.carry_with(&template, &row, None, &mut unchanged);
            self.stamps.times[0] += (crate::clock::now() - t0).as_secs_f64();
            let l = self.stamps.learned.get_mut(&key).unwrap();
            l.template = Some(template);
            l.unchanged = unchanged;
            match carried {
                Ok(unit) => {
                    let t0 = crate::clock::now();
                    self.apply(unit);
                    self.stamps.times[1] += (crate::clock::now() - t0).as_secs_f64();
                    self.stamps.stamped += 1;
                    return Ok(());
                }
                Err(why) => {
                    if telling() {
                        eprintln!("stamp · {}:{} row {}: carrying failed ({why}); read from here on", child.line, child.col, row.k);
                    }
                    let l = self.stamps.learned.get_mut(&key).unwrap();
                    l.template = None;
                    l.refused = Some(why);
                }
            }
        }
        let learning = self.stamps.learned.get(&key).is_none_or(|l| l.refused.is_none());
        if !learning {
            return self.statement(child, clips);
        }
        // Read, noting everything it writes.
        let at = self.starts();
        let row_scope = self.scopes[at_row].clone();
        FRAMES.with(|f| {
            f.borrow_mut().push(Frame { base: inputs.base.iter().map(|p| *p as *const Scope).collect(), row: at_row, of: row.clone(), row_before: None, writes: Vec::new(), let_props: Vec::new(), counters: Vec::new(), refused: None })
        });
        let pushed = FramePushed(true);
        let t0 = crate::clock::now();
        let result = self.statement(child, clips);
        self.stamps.times[3] += (crate::clock::now() - t0).as_secs_f64();
        let frame = pushed.pop();
        self.stamps.read += 1;
        let refused = match (&result, frame.refused) {
            (Err(_), _) => Some("it has an error".to_owned()),
            (_, Some(why)) => Some(why),
            _ => None,
        };
        let errors = result.is_err();
        let unit = match refused {
            Some(why) => Err(why),
            None => self.unit(row.clone(), row_scope, inputs, at, frame.writes, frame.let_props, frame.counters, frame.row_before, at_row),
        };
        let unit = match unit {
            Ok(u) => u,
            Err(why) => {
                // The first row may do what the others do not (a text seen for the first time):
                // a second row that does it too, or an error, and the rows are read as always.
                let l = self.stamps.learned.entry(key).or_default();
                l.last = None;
                l.misses += 1;
                let last_chance = errors || l.misses >= 2;
                if telling() {
                    eprintln!("stamp · {}:{} row {}: {} as always: {why}", child.line, child.col, row.k, if last_chance { "read from here on" } else { "this one read" });
                }
                if last_chance {
                    l.refused = Some(why);
                }
                return result;
            }
        };
        // Does the last reading, carried to this row, give this one?
        let last = self.stamps.learned.entry(key).or_default().last.take();
        if let Some(last) = last.filter(|l| l.row.k + 1 == row.k && l.inputs == unit.inputs) {
            let t0 = crate::clock::now();
            let carried = self.carry(&last, &row, Some((unit.at.clone(), unit.inputs.measure, unit.row_scope.clone())));
            let verdict = carried.map(|c| {
                if self.canon_hash(&c) == self.canon_hash(&unit) {
                    (String::new(), String::new())
                } else if telling() {
                    (self.canon(&c), self.canon(&unit))
                } else {
                    (String::new(), "≠".to_owned())
                }
            });
            self.stamps.times[2] += (crate::clock::now() - t0).as_secs_f64();
            match verdict {
                Ok((a, b)) if a == b => {
                    if telling() {
                        eprintln!("stamp · {}:{} row {}: rows alike: the rest are carried", child.line, child.col, row.k);
                    }
                    let l = self.stamps.learned.get_mut(&key).unwrap();
                    l.template = Some(unit);
                    return result;
                }
                other => {
                    let l = self.stamps.learned.get_mut(&key).unwrap();
                    l.misses += 1;
                    if telling() {
                        let why = match &other {
                            Err(e) => e.clone(),
                            Ok((a, b)) => {
                                let at = a.bytes().zip(b.bytes()).position(|(x, y)| x != y).unwrap_or(a.len().min(b.len()));
                                let from = at.saturating_sub(160);
                                format!("carried ≠ read at {at}:\n  carried: …{}…\n  read:    …{}…", &a[from..(at + 160).min(a.len())], &b[from..(at + 160).min(b.len())])
                            }
                        };
                        eprintln!("stamp · {}:{} row {}: rows not alike ({why})", child.line, child.col, row.k);
                    }
                    if l.misses >= 2 {
                        l.refused = Some("rows not alike".to_owned());
                        return result;
                    }
                }
            }
        }
        self.stamps.learned.get_mut(&key).unwrap().last = Some(unit);
        result
    }

    /// What reading it did, from what was noted.
    #[allow(clippy::too_many_arguments)]
    fn unit(&self, row: RowOf, row_scope: Rc<Scope>, inputs: Inputs, at: Starts, writes: Vec<(u8, String)>, let_props: Vec<(Expr, PropId)>, counters: Vec<(String, usize)>, row_before: Option<Scope>, at_row: usize) -> Result<Unit<'a>, String> {
        let end = self.starts();
        if end.others != at.others {
            let which: Vec<usize> = at.others.iter().zip(&end.others).enumerate().filter(|(_, (a, b))| a != b).map(|(k, _)| k).collect();
            return Err(format!("it writes something carrying does not know ({which:?})"));
        }
        if self.scopes.len() != at_row + 1 {
            return Err("its scopes are not as they were".to_owned());
        }
        let mut maps: Vec<(u8, String, MapVal)> = Vec::new();
        let mut seen = HashSet::default();
        for (m, key) in writes {
            if !seen.insert((m, key.clone())) {
                continue;
            }
            let v = self.map_value(m, &key)?;
            maps.push((m, key, v));
        }
        let row_writes = match row_before {
            Some(before) => Some(scope_writes(&before, &self.scopes[at_row])?),
            None => None,
        };
        let e = &self.e;
        Ok(Unit {
            row,
            row_scope,
            inputs,
            instrs: e.instrs[at.instrs..].to_vec(),
            props: e.props[at.props..].to_vec(),
            behaviors: e.behaviors[at.behaviors..].to_vec(),
            zblocks: e.zblocks[at.zblocks..].to_vec(),
            facts: e.facts[at.facts..].to_vec(),
            texts: e.texts[at.texts..].to_vec(),
            images: e.images[at.images..].to_vec(),
            prop_aliases: e.prop_aliases[at.prop_aliases..].to_vec(),
            types: e.types[at.types..].to_vec(),
            candidates: self.candidates[at.candidates..].to_vec(),
            rules: self.rules[at.rules..].to_vec(),
            scrolls: self.scrolls[at.scrolls..].to_vec(),
            zone_springs: self.zone_springs[at.zone_springs..].to_vec(),
            maps,
            let_props,
            counters,
            row_writes,
            after: After {
                last_size: self.last_size.clone(),
                last_alpha: self.last_alpha.borrow().clone(),
                resolved_name: self.resolved_name.borrow().clone(),
                noting: self.noting.get(),
                peeked: PEEKED.with(|p| p.get()),
                named: NAMED.with(|p| p.get()),
                current_class: self.current_class.clone(),
                in_slot: self.in_slot,
                declaring_zone: self.declaring_zone,
            },
            at,
            end,
        })
    }

    fn map_value(&self, m: u8, key: &str) -> Result<MapVal, String> {
        let gone = MapVal::Gone;
        Ok(match m {
            1 => self.props.get(key).map_or(gone, |v| MapVal::Prop(*v)),
            2 => self.facts.get(key).map_or(gone, |v| MapVal::Fact(*v)),
            3 => self.signals.get(key).map_or(gone, |v| MapVal::Signal(*v)),
            4 => self.texts.get(key).map_or(gone, |v| MapVal::Text(*v)),
            5 => self.images.get(key).map_or(gone, |v| MapVal::Image(*v)),
            7 => self.shaders.get(key).map_or(gone, |v| MapVal::Shader(*v)),
            9 => self.measurements.get(key).map_or(gone, |v| MapVal::Measure(v.0, v.1)),
            10 => self.gestures.get(key).map_or(gone, |v| MapVal::Gesture(*v)),
            12 => self.lets.get(key).map_or(gone, |v| MapVal::Expr(v.clone())),
            13 => self.let_lines.get(key).map_or(gone, |v| MapVal::Line(*v)),
            14 => self.loose_lets.get(key).map_or(gone, |v| MapVal::Line(*v)),
            15 => self.colors.get(key).map_or(gone, |v| MapVal::Color(v.clone())),
            16 => self.springs.get(key).map_or(gone, |v| MapVal::Spring(*v)),
            18 => self.twins.get(key).map_or(gone, |v| MapVal::Prop(*v)),
            19 => self.prop_sites.get(key).map_or(gone, |v| MapVal::Site(*v)),
            20 => self.image_sites.get(key).map_or(gone, |v| MapVal::ImageSite(*v)),
            21 => self.arrays.get(key).map_or(gone, |v| MapVal::Site(*v)),
            22 => self.elements.get(key).map_or(gone, |v| MapVal::Name(v.clone())),
            23 => self.folds.get(key).map_or(gone, |v| MapVal::Name(v.clone())),
            25 => self.values.get(key).map_or(gone, |v| MapVal::Number(*v)),
            27 => self.color_alpha.get(key).map_or(gone, |v| MapVal::Expr(v.clone())),
            40 => member(self.hint_names.contains(key)),
            41 => member(self.row_scrolls.contains(key)),
            42 => member(self.hover_mentions.contains(key)),
            43 => member(self.zone_springs_named.contains(key)),
            44 => member(self.ambiguous.contains(key)),
            45 => member(self.from_library.contains(key)),
            48 => member(self.rows.contains(key)),
            _ => return Err(format!("it writes the compiler's map {m}, which carrying does not know")),
        })
    }

    fn write_map(&mut self, m: u8, key: String, v: MapVal) {
        macro_rules! put {
            ($map:ident, $p:pat => $v:expr) => {
                match v {
                    MapVal::Gone => {
                        self.$map.remove(key.as_str());
                    }
                    $p => {
                        self.$map.insert(key, $v);
                    }
                    _ => unreachable!("a value of another map"),
                }
            };
        }
        macro_rules! set {
            ($set:ident) => {
                if matches!(v, MapVal::Member) {
                    self.$set.insert(key);
                }
            };
        }
        match m {
            1 => put!(props, MapVal::Prop(p) => p),
            2 => put!(facts, MapVal::Fact(p) => p),
            3 => put!(signals, MapVal::Signal(p) => p),
            4 => put!(texts, MapVal::Text(p) => p),
            5 => put!(images, MapVal::Image(p) => p),
            7 => put!(shaders, MapVal::Shader(p) => p),
            9 => put!(measurements, MapVal::Measure(a, b) => (a, b)),
            10 => put!(gestures, MapVal::Gesture(p) => p),
            12 => put!(lets, MapVal::Expr(p) => p),
            13 => put!(let_lines, MapVal::Line(p) => p),
            14 => put!(loose_lets, MapVal::Line(p) => p),
            15 => put!(colors, MapVal::Color(p) => p),
            16 => put!(springs, MapVal::Spring(p) => p),
            18 => put!(twins, MapVal::Prop(p) => p),
            19 => put!(prop_sites, MapVal::Site(p) => p),
            20 => put!(image_sites, MapVal::ImageSite(p) => p),
            21 => put!(arrays, MapVal::Site(p) => p),
            22 => put!(elements, MapVal::Name(p) => p),
            23 => put!(folds, MapVal::Name(p) => p),
            25 => put!(values, MapVal::Number(p) => p),
            27 => put!(color_alpha, MapVal::Expr(p) => p),
            40 => set!(hint_names),
            41 => set!(row_scrolls),
            42 => set!(hover_mentions),
            43 => set!(zone_springs_named),
            44 => set!(ambiguous),
            45 => set!(from_library),
            48 => set!(rows),
            _ => unreachable!("`map_value` knows only these"),
        }
    }

    /// A row read, carried to another row: what reading that one would have done.
    fn carry(&mut self, u: &Unit<'a>, to: &RowOf, dst: Option<(Starts, Option<(PropId, PropId)>, Rc<Scope>)>) -> Result<Unit<'a>, String> {
        self.carry_with(u, to, dst, &mut HashSet::default())
    }

    fn carry_with(&mut self, u: &Unit<'a>, to: &RowOf, dst: Option<(Starts, Option<(PropId, PropId)>, Rc<Scope>)>, unchanged: &mut HashSet<usize>) -> Result<Unit<'a>, String> {
        {
            let Stamps { names, .. } = &mut self.stamps;
            index_names(&mut names.props, &self.e.props, |p| p.0);
            index_names(&mut names.facts, &self.e.facts, |p| p.0);
            index_names(&mut names.texts, &self.e.texts, |p| p.0);
        }
        if self.stamps.image_names.len() != self.images.len() {
            self.stamps.image_names = self.images.iter().map(|(n, i)| (i.0, n.clone())).collect();
        }
        let (dst, measure, row_now) = match dst {
            Some(d) => d,
            None => (self.starts(), self.imposed_measure, self.scopes.last().expect("a row's scope").clone()),
        };
        if u.inputs.measure.is_some() != measure.is_some() {
            return Err("a text's measure in one row and not in the other".to_owned());
        }
        let mut r = Reloc::new(self, u, to, dst, measure, row_now);
        r.unchanged = std::mem::take(unchanged);
        let unit = r.unit(u);
        *unchanged = std::mem::take(&mut r.unchanged);
        match r.failed {
            Some(why) => Err(why),
            None => Ok(unit),
        }
    }

    /// A row carried, put in: as if it had been read.
    fn apply(&mut self, u: Unit<'a>) {
        let Unit { instrs, props, behaviors, zblocks, facts, texts, images, prop_aliases, types, candidates, rules, scrolls, zone_springs, maps, let_props, counters, row_writes, after, at, end, .. } = u;
        // A row around this one, being read, notes the names this one made as its own.
        for (prefix, n) in counters {
            counted(&prefix, n);
        }
        debug_assert_eq!(self.starts(), at);
        // Written through the compiler's maps and scopes, so that a row around this one, being
        // read, notes them as its own.
        self.e.instrs.extend(instrs);
        self.e.props.extend(props);
        self.e.behaviors.extend(behaviors);
        self.e.zblocks.extend(zblocks);
        self.e.facts.extend(facts);
        self.e.texts.extend(texts);
        self.e.images.extend(images);
        self.e.prop_aliases.extend(prop_aliases);
        self.e.types.extend(types);
        self.candidates.extend(candidates);
        self.rules.extend(rules);
        self.scrolls.extend(scrolls);
        self.zone_springs.extend(zone_springs);
        for (m, key, v) in maps {
            self.write_map(m, key, v);
        }
        for (e, p) in let_props {
            self.note_let_prop(e, p);
        }
        if let Some(w) = row_writes {
            let k = self.scopes.len() - 1;
            write_scope(self.scope_mut_at(k), w);
        }
        self.copies = end.copies;
        self.next_zparent = end.next_zparent;
        let After { last_size, last_alpha, resolved_name, noting, peeked, named, current_class, in_slot, declaring_zone } = after;
        self.last_size = last_size;
        *self.last_alpha.borrow_mut() = last_alpha;
        *self.resolved_name.borrow_mut() = resolved_name;
        self.noting.set(noting);
        PEEKED.with(|p| p.set(peeked));
        NAMED.with(|p| p.set(named));
        self.current_class = current_class;
        self.in_slot = in_slot;
        self.declaring_zone = declaring_zone;
        debug_assert_eq!(self.starts(), end);
    }

    /// Printed, for comparing a row carried with one read: everything it did, each scope
    /// with its names in order, the scopes it was read under by their place.
    fn canon(&self, u: &Unit<'a>) -> String {
        let mut s = String::new();
        self.canon_into(u, &mut s);
        s
    }

    /// The same, hashed as it is printed (a big row printed is megabytes).
    fn canon_hash(&self, u: &Unit<'a>) -> u64 {
        let mut h = HashSink(std::collections::hash_map::DefaultHasher::new());
        self.canon_into(u, &mut h);
        std::hash::Hasher::finish(&h.0)
    }

    fn canon_into(&self, u: &Unit<'a>, s: &mut impl std::fmt::Write) {
        let base = &u.inputs.base;
        let _ = write!(
            s,
            "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|",
            u.instrs, u.props, u.behaviors, u.zblocks, u.facts, u.texts, u.images, u.prop_aliases, u.types, u.candidates, u.scrolls, u.zone_springs, u.maps, u.let_props, (&u.after, &u.counters)
        );
        let _ = write!(s, "{:?}|{:?}|", (&u.at, &u.end), u.row_writes.as_ref().map(canon_writes));
        let mut seen: HashMap<usize, usize> = HashMap::default();
        for (n, chain) in &u.rules {
            let _ = write!(s, "rule {:p}:", *n);
            for sc in chain {
                let p = Rc::as_ptr(sc) as usize;
                match base.iter().position(|b| *b == p).filter(|i| *i != u.inputs.row) {
                    Some(i) => {
                        let _ = write!(s, " base{i}");
                    }
                    None => {
                        let next = seen.len();
                        let k = *seen.entry(p).or_insert(next);
                        let _ = write!(s, " [{k}:{}]", canon_scope(sc));
                    }
                }
            }
            let _ = s.write_char('\n');
        }
    }

    /// A big `let` computed once, kept to be found again (`computed_once`).
    pub(super) fn note_let_prop(&mut self, e: Expr, p: PropId) {
        let key = {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            e.same_hash(&mut h);
            std::hash::Hasher::finish(&h)
        };
        let_prop(&e, p);
        self.let_props.entry(key).or_default().push((e, p));
    }
}

/// A name carried to another row: its mark (`marks[0]` → `marks[2]`), its record (`marks[1]` →
/// `marks[3]`), and the names the counter made while it was read (`counters`, by the whole name),
/// their number shifted from where the counter started (`from`) to where it is now (`to`).
fn carry_name<S: std::hash::BuildHasher>(s: &str, marks: &[String; 4], counters: &std::collections::HashMap<String, (String, usize), S>, from: usize, to: usize) -> String {
    let [mark, record, to_mark, to_record] = marks;
    if !s.contains(['#', '\u{b7}']) && !s.contains(record.as_str()) {
        return s.to_owned();
    }
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len() + 2);
    let mut i = 0;
    let digit_at = |i: usize| b.get(i).is_some_and(u8::is_ascii_digit);
    while i < b.len() {
        // A name the counter made, the longest that starts here: its prefix carried, its number shifted.
        if !counters.is_empty() && (b[i] == b'#' || s[i..].starts_with('\u{b7}')) {
            let mut found = None;
            let mut e = i + 1;
            while e < b.len() && e <= i + 160 {
                if b[e].is_ascii_digit() && !digit_at(e + 1) {
                    if let Some(c) = counters.get(&s[i..e + 1]) {
                        found = Some((e + 1, c));
                    }
                }
                e += 1;
            }
            if let Some((e, (prefix, n))) = found {
                out.push_str(&carry_name(prefix, marks, counters, from, to));
                let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{}", n - from + to));
                i = e;
                continue;
            }
        }
        if s[i..].starts_with(mark.as_str()) && !digit_at(i + mark.len()) {
            out.push_str(to_mark);
            i += mark.len();
            continue;
        }
        if s[i..].starts_with(record.as_str())
            && !digit_at(i + record.len())
            && (i == 0 || !matches!(b[i - 1], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'.'))
        {
            out.push_str(to_record);
            i += record.len();
            continue;
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

struct HashSink(std::collections::hash_map::DefaultHasher);

impl std::fmt::Write for HashSink {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        std::hash::Hasher::write(&mut self.0, s.as_bytes());
        Ok(())
    }
}

fn same_transform(a: &Transform, b: &Transform) -> bool {
    let p = |x: &Point, y: &Point| x.0.same(&y.0) && x.1.same(&y.1);
    p(&a.pivot, &b.pivot) && a.rotate.same(&b.rotate) && p(&a.scale, &b.scale) && p(&a.translate, &b.translate)
}

fn member(b: bool) -> MapVal {
    if b { MapVal::Member } else { MapVal::Gone }
}

/// What was added to or changed in a scope.
fn scope_writes(before: &Scope, after: &Scope) -> Result<ScopeWrites, String> {
    fn diff<V: Clone>(a: &HashMap<String, V>, b: &HashMap<String, V>, same: impl Fn(&V, &V) -> bool) -> Result<Vec<(String, V)>, String> {
        if a.keys().any(|k| !b.contains_key(k)) {
            return Err("a name taken out of its row's scope".to_owned());
        }
        let mut out: Vec<(String, V)> = b.iter().filter(|(k, v)| a.get(*k).is_none_or(|w| !same(w, v))).map(|(k, v)| (k.clone(), v.clone())).collect();
        out.sort_by(|x, y| x.0.cmp(&y.0));
        Ok(out)
    }
    let dbg = |a: &dyn std::fmt::Debug, b: &dyn std::fmt::Debug| format!("{a:?}") == format!("{b:?}");
    if before.suffix != after.suffix || before.let_mark != after.let_mark || before.row != after.row || before.strict != after.strict || before.folds != after.folds || before.library != after.library {
        return Err("its row's scope changed what it is".to_owned());
    }
    if format!("{:?}", before.visible) != format!("{:?}", after.visible) || format!("{:?}", before.instance) != format!("{:?}", after.instance) {
        return Err("its row's scope changed what it is".to_owned());
    }
    if before.outer_scope.is_some() || after.outer_scope.is_some() {
        return Err("a row's scope with an outer one".to_owned());
    }
    let mut with_parts: Vec<String> = after.with_parts.iter().filter(|k| !before.with_parts.contains(*k)).cloned().collect();
    if before.with_parts.iter().any(|k| !after.with_parts.contains(k)) {
        return Err("a name taken out of its row's scope".to_owned());
    }
    with_parts.sort();
    Ok(ScopeWrites {
        exprs: diff(&before.exprs, &after.exprs, |a, b| a.same(b))?,
        colors: diff(&before.colors, &after.colors, |a, b| a.iter().zip(b).all(|(x, y)| x.same(y)))?,
        strings: diff(&before.strings, &after.strings, |a, b| a == b)?,
        contents: diff(&before.contents, &after.contents, |a, b| dbg(a, b))?,
        alias: diff(&before.alias, &after.alias, |a, b| a == b)?,
        with_parts,
        springs: diff(&before.springs, &after.springs, |a, b| dbg(a, b))?,
        color_alpha: diff(&before.color_alpha, &after.color_alpha, |a, b| a.same(b))?,
        loose: diff(&before.loose, &after.loose, |a, b| a == b)?,
    })
}

fn write_scope(s: &mut Scope, w: ScopeWrites) {
    for (k, v) in w.exprs {
        s.exprs.insert(k, v);
    }
    for (k, v) in w.colors {
        s.colors.insert(k, v);
    }
    for (k, v) in w.strings {
        s.strings.insert(k, v);
    }
    for (k, v) in w.contents {
        s.contents.insert(k, v);
    }
    for (k, v) in w.alias {
        s.alias.insert(k, v);
    }
    for k in w.with_parts {
        s.with_parts.insert(k);
    }
    for (k, v) in w.springs {
        s.springs.insert(k, v);
    }
    for (k, v) in w.color_alpha {
        s.color_alpha.insert(k, v);
    }
    for (k, v) in w.loose {
        s.loose.insert(k, v);
    }
}

fn canon_writes(w: &ScopeWrites) -> String {
    format!("{w:?}")
}

/// A scope printed with its names in order (its maps' own order is the hasher's).
fn canon_scope(s: &Scope) -> String {
    fn sorted<V: std::fmt::Debug>(m: &HashMap<String, V>) -> String {
        let mut v: Vec<(&String, &V)> = m.iter().collect();
        v.sort_by(|a, b| a.0.cmp(b.0));
        format!("{v:?}")
    }
    let mut parts: Vec<&String> = s.with_parts.iter().collect();
    parts.sort();
    let outer = s.outer_scope.as_ref().map(|o| o.iter().map(|x| canon_scope(x)).collect::<Vec<_>>());
    format!(
        "{}{}{}{}{}{:?}{:?}{:?}{:?}{}{:?}{:?}{:?}{:?}{}{}{:?}{:?}",
        sorted(&s.exprs), sorted(&s.colors), sorted(&s.strings), sorted(&s.contents), sorted(&s.alias), s.let_mark, parts, s.suffix, s.visible, s.row,
        s.instance, sorted(&s.springs), outer, s.library, s.strict, sorted(&s.color_alpha), sorted(&s.loose), (s.folds, &s.row_of),
    )
}

// ── carrying ────────────────────────────────────────────────────

/// What carries a row's reading to another row.
struct Reloc<'c, 'a> {
    c: &'c Compiler<'a>,
    from: RowOf,
    to: RowOf,
    src: Starts,
    src_end: Starts,
    dst: Starts,
    base: Vec<usize>,
    row_at: usize,
    /// The measure given to it, and the one given to the row it is carried to.
    measure: Option<((PropId, PropId), (PropId, PropId))>,
    /// Its row's scope when it started, and the other row's now.
    row_then: Rc<Scope>,
    row_now: Rc<Scope>,
    kids: HashMap<usize, Kid>,
    scopes: HashMap<usize, Rc<Scope>>,
    /// The names it made with the copies counter: each one's prefix, by the whole name.
    counters: HashMap<String, (String, usize)>,
    /// The row's mark and record, in this row and in the other: `#m5`, `said.5`.
    marks: [String; 4],
    /// Nodes that carry to themselves (they read nothing of the row): the same in any row.
    unchanged: HashSet<usize>,
    /// Ids from before it, already carried (by kind: property, fact, text).
    carried: [HashMap<u32, u32>; 3],
    failed: Option<String>,
}

impl<'c, 'a> Reloc<'c, 'a> {
    fn new(c: &'c Compiler<'a>, u: &Unit<'a>, to: &RowOf, dst: Starts, measure: Option<(PropId, PropId)>, row_now: Rc<Scope>) -> Self {
        Reloc {
            c,
            from: u.row.clone(),
            to: to.clone(),
            src: u.at.clone(),
            src_end: u.end.clone(),
            dst,
            base: u.inputs.base.clone(),
            row_at: u.inputs.row,
            measure: u.inputs.measure.zip(measure),
            row_then: u.row_scope.clone(),
            row_now,
            kids: HashMap::default(),
            scopes: HashMap::default(),
            counters: u.counters.iter().map(|(p, n)| (format!("{p}{n}"), (p.clone(), *n))).collect(),
            unchanged: HashSet::default(),
            carried: Default::default(),
            marks: [format!("#{}{}", u.row.var, u.row.k), format!("{}.{}", u.row.model, u.row.k), format!("#{}{}", to.var, to.k), format!("{}.{}", to.model, to.k)],
            failed: None,
        }
    }

    fn fail(&mut self, why: String) {
        self.failed.get_or_insert(why);
    }

    // Names. Only three things in a name carry a row: its mark (`#m5`), its record
    // (`said.5`), and the numbers the copies counter gave while it was read (`·placed1234`,
    // `#Chip77`), which are shifted to where the counter is now.

    fn name(&self, s: &str) -> String {
        carry_name(s, &self.marks, &self.counters, self.src.copies, self.dst.copies)
    }

    fn sname(&self, s: &'static str) -> &'static str {
        let n = self.name(s);
        if n == s { s } else { intern(&n) }
    }

    fn string(&self, s: &str) -> String {
        self.name(s)
    }

    // Ids: made while it was read, shifted to where the list is now; from before, found by
    // their name carried (the record's facts, the row's earlier properties), or the same.

    fn prop(&mut self, x: PropId) -> PropId {
        if let Some(y) = self.carried[0].get(&x.0) {
            return PropId(*y);
        }
        let y = self.prop_slow(x);
        self.carried[0].insert(x.0, y.0);
        y
    }

    fn prop_slow(&mut self, p: PropId) -> PropId {
        if let Some(((a, b), (x, y))) = self.measure {
            if p == a {
                return x;
            }
            if p == b {
                return y;
            }
        }
        let c = self.c;
        let list: &[(&'static str, f32, Spring)] = &c.e.props;
        let x = p.0 as usize;
        if x >= self.src.props && x < self.src_end.props {
            return PropId((x - self.src.props + self.dst.props) as u32);
        }
        let Some(n) = list.get(x).map(|p| p.0) else { return p };
        let carried = self.name(n);
        if carried == n {
            return p;
        }
        // By the compiler's own map first (a name may be in the list twice: the map says which one it is).
        if let Some(y) = c.props.get(&carried) {
            return *y;
        }
        match c.stamps.names.props.1.get(&name_key(intern(&carried))) {
            Some(y) => PropId(*y),
            None => {
                self.fail(format!("no property '{carried}' for '{n}'"));
                p
            }
        }
    }

    fn fact(&mut self, x: FactId) -> FactId {
        if let Some(y) = self.carried[1].get(&x.0) {
            return FactId(*y);
        }
        let y = self.fact_slow(x);
        self.carried[1].insert(x.0, y.0);
        y
    }

    fn fact_slow(&mut self, f: FactId) -> FactId {
        let c = self.c;
        let x = f.0 as usize;
        if x >= self.src.facts && x < self.src_end.facts {
            return FactId((x - self.src.facts + self.dst.facts) as u32);
        }
        let Some(n) = c.e.facts.get(x).map(|p| p.0) else { return f };
        let carried = self.name(n);
        if carried == n {
            return f;
        }
        // By the compiler's own map first (a name may be in the list twice: the map says which one it is).
        if let Some(y) = c.facts.get(&carried) {
            return *y;
        }
        match c.stamps.names.facts.1.get(&name_key(intern(&carried))) {
            Some(y) => FactId(*y),
            None => {
                self.fail(format!("no fact '{carried}' for '{n}'"));
                f
            }
        }
    }

    fn text(&mut self, x: TextId) -> TextId {
        if let Some(y) = self.carried[2].get(&x.0) {
            return TextId(*y);
        }
        let y = self.text_slow(x);
        self.carried[2].insert(x.0, y.0);
        y
    }

    fn text_slow(&mut self, t: TextId) -> TextId {
        let c = self.c;
        let x = t.0 as usize;
        if x >= self.src.texts && x < self.src_end.texts {
            return TextId((x - self.src.texts + self.dst.texts) as u32);
        }
        let Some(n) = c.e.texts.get(x).map(|p| p.0) else { return t };
        let carried = self.name(n);
        if carried == n {
            return t;
        }
        // By the compiler's own map first (a name may be in the list twice: the map says which one it is).
        if let Some(y) = c.texts.get(&carried) {
            return *y;
        }
        match c.stamps.names.texts.1.get(&name_key(intern(&carried))) {
            Some(y) => TextId(*y),
            None => {
                self.fail(format!("no text '{carried}' for '{n}'"));
                t
            }
        }
    }

    fn image(&mut self, i: ImageId) -> ImageId {
        let x = i.0 as usize;
        if x >= self.src.images && x < self.src_end.images {
            return ImageId((x - self.src.images + self.dst.images) as u32);
        }
        // An image from before: by its name, carried (a row's own picture was declared before it).
        let c = self.c;
        let Some(n) = c.stamps.image_names.get(&i.0) else { return i };
        let carried = self.name(n);
        if carried == *n {
            return i;
        }
        match c.images.get(&carried) {
            Some(y) => *y,
            None => {
                self.fail(format!("no image '{carried}' for '{n}'"));
                i
            }
        }
    }

    fn instr(&self, k: usize) -> usize {
        if k >= self.src.instrs && k <= self.src_end.instrs { k - self.src.instrs + self.dst.instrs } else { k }
    }

    fn instrs(&self, r: &std::ops::Range<usize>) -> std::ops::Range<usize> {
        self.instr(r.start)..self.instr(r.end)
    }

    fn zblock(&self, z: u32) -> u32 {
        let x = z as usize;
        if x >= self.src.zblocks && x < self.src_end.zblocks { (x - self.src.zblocks + self.dst.zblocks) as u32 } else { z }
    }

    fn zparent(&self, z: u32) -> u32 {
        if z >= self.src.next_zparent && z < self.src_end.next_zparent { z - self.src.next_zparent + self.dst.next_zparent } else { z }
    }

    // Expressions: rebuilt only where something in them changes, and each node once.

    fn expr(&mut self, e: &Expr) -> Expr {
        use Expr::*;
        // Without `key`, a row is there while `count > k + 0.5`: the one number a row carries.
        if let (Some(count), Gt(a, b)) = (self.from.count, e) {
            let reads_count = matches!(&*a.get(), H(h) if *h == count);
            if reads_count && b.constant() == Some(self.from.k as f32 + 0.5) {
                return H(count).gt(K(self.to.k as f32 + 0.5));
            }
        }
        match e {
            K(_) | Letter(_) | Payload => e.clone(),
            P(p) => P(self.prop(*p)),
            Vel(p) => Vel(self.prop(*p)),
            H(h) => H(self.fact(*h)),
            Add(a, b) => Add(self.kid(a), self.kid(b)),
            Sub(a, b) => Sub(self.kid(a), self.kid(b)),
            Mul(a, b) => Mul(self.kid(a), self.kid(b)),
            Div(a, b) => Div(self.kid(a), self.kid(b)),
            Min(a, b) => Min(self.kid(a), self.kid(b)),
            Max(a, b) => Max(self.kid(a), self.kid(b)),
            Abs(a) => Abs(self.kid(a)),
            Floor(a) => Floor(self.kid(a)),
            Sin(a) => Sin(self.kid(a)),
            Cos(a) => Cos(self.kid(a)),
            Ceil(a) => Ceil(self.kid(a)),
            Smoothstep(x, y, a) => Smoothstep(*x, *y, self.kid(a)),
            Mix(a, b, t) => Mix(self.kid(a), self.kid(b), self.kid(t)),
            Gt(a, b) => Gt(self.kid(a), self.kid(b)),
            And(a, b) => And(self.kid(a), self.kid(b)),
            Or(a, b) => Or(self.kid(a), self.kid(b)),
            Not(a) => Not(self.kid(a)),
            Un(f, a) => Un(*f, self.kid(a)),
            Bin(f, a, b) => Bin(*f, self.kid(a), self.kid(b)),
            Pick(i, o) => Pick(self.kid(i), o.iter().map(|x| self.expr(x)).collect()),
        }
    }

    fn kid(&mut self, k: &Kid) -> Kid {
        match k.get() {
            KidRef::Leaf(e) => match e {
                Expr::K(_) | Expr::Letter(_) | Expr::Payload => k.clone(),
                other => Kid::new(self.expr(&other)),
            },
            KidRef::Tree(e) => {
                let at = e as *const Expr as usize;
                if self.unchanged.contains(&at) {
                    return k.clone();
                }
                if let Some(done) = self.kids.get(&at) {
                    return done.clone();
                }
                let new = Kid::new(self.expr(e));
                // Made again the same, it is the same node (shared by its shape): it reads nothing of the row.
                if matches!(new.get(), KidRef::Tree(n) if std::ptr::eq(n, e)) {
                    self.unchanged.insert(at);
                } else {
                    self.kids.insert(at, new.clone());
                }
                new
            }
        }
    }

    fn exprs(&mut self, v: &[Expr]) -> Vec<Expr> {
        v.iter().map(|e| self.expr(e)).collect()
    }

    fn point(&mut self, p: &Point) -> Point {
        (self.expr(&p.0), self.expr(&p.1))
    }

    fn color(&mut self, c: &Color) -> Color {
        [self.expr(&c[0]), self.expr(&c[1]), self.expr(&c[2])]
    }

    fn opt(&mut self, e: &Option<Expr>) -> Option<Expr> {
        e.as_ref().map(|e| self.expr(e))
    }

    fn opt_color(&mut self, c: &Option<Color>) -> Option<Color> {
        c.as_ref().map(|c| self.color(c))
    }

    fn shape(&mut self, s: &Shape) -> Shape {
        match s {
            Shape::Ellipse { center, radius, scale } => Shape::Ellipse { center: self.point(center), radius: self.expr(radius), scale: self.point(scale) },
            Shape::Rect { center, half_size, radius } => Shape::Rect { center: self.point(center), half_size: self.point(half_size), radius: self.expr(radius) },
            Shape::Arc { center, radius, opening, thickness } => Shape::Arc { center: self.point(center), radius: self.expr(radius), opening: self.expr(opening), thickness: self.expr(thickness) },
            Shape::Segment { from, to, thickness } => Shape::Segment { from: self.point(from), to: self.point(to), thickness: self.expr(thickness) },
            Shape::Rotated(s, a) => Shape::Rotated(Box::new(self.shape(s)), self.expr(a)),
            Shape::Stroke(s, w) => Shape::Stroke(Box::new(self.shape(s)), self.expr(w)),
            Shape::Path { origin, steps, closed, starts_on_first } => Shape::Path { origin: self.point(origin), steps: steps.iter().map(|x| self.step(x)).collect(), closed: *closed, starts_on_first: *starts_on_first },
        }
    }

    fn step(&mut self, s: &PathStep) -> PathStep {
        match s {
            PathStep::Line(p) => PathStep::Line(self.point(p)),
            PathStep::Curve { via, to } => PathStep::Curve { via: self.point(via), to: self.point(to) },
            PathStep::Only { when, step } => PathStep::Only { when: self.expr(when), step: Box::new(self.step(step)) },
        }
    }

    fn transform(&mut self, t: &Transform) -> Transform {
        Transform { pivot: self.point(&t.pivot), rotate: self.expr(&t.rotate), scale: self.point(&t.scale), translate: self.point(&t.translate) }
    }

    fn shadow(&mut self, s: &Shadow) -> Shadow {
        Shadow { offset: self.point(&s.offset), blur: self.expr(&s.blur), alpha: self.expr(&s.alpha), color: self.opt_color(&s.color) }
    }

    fn glass(&mut self, g: &Glass) -> Glass {
        Glass {
            amount: self.expr(&g.amount),
            lens: self.expr(&g.lens),
            shine: g.shine.as_ref().map(|(a, b)| (self.expr(a), self.expr(b))),
            refraction: self.expr(&g.refraction),
            dispersion: self.expr(&g.dispersion),
            dome: self.expr(&g.dome),
            ripple: self.expr(&g.ripple),
            frost: self.expr(&g.frost),
            smoke: self.expr(&g.smoke),
            milk: self.expr(&g.milk),
            tint: self.expr(&g.tint),
            vivid: self.expr(&g.vivid),
            mirror: self.expr(&g.mirror),
            highlight: self.expr(&g.highlight),
        }
    }

    fn paint(&mut self, p: &Paint) -> Paint {
        match p {
            Paint::Color(c) => Paint::Color(self.color(c)),
            Paint::Gradient { radial, from, to, stops } => Paint::Gradient {
                radial: *radial,
                from: self.point(from),
                to: self.point(to),
                stops: stops.iter().map(|(e, c)| (self.expr(e), self.color(c))).collect(),
            },
        }
    }

    fn content(&mut self, c: &Content) -> Content {
        match c {
            Content::Literal(s) => Content::Literal(s.clone()),
            Content::Number(e, d, s) => Content::Number(self.expr(e), *d, s.clone()),
            Content::Live(t) => Content::Live(self.text(*t)),
            Content::Template(p) => Content::Template(self.pieces(p)),
            Content::Translated { locale, versions } => Content::Translated { locale: self.fact(*locale), versions: versions.iter().map(|v| self.content(v)).collect() },
            Content::Pick(e, v) => Content::Pick(self.expr(e), v.iter().map(|x| self.content(x)).collect()),
        }
    }

    fn pieces(&mut self, p: &[Piece]) -> Vec<Piece> {
        p.iter()
            .map(|x| match x {
                Piece::Literal(s) => Piece::Literal(s.clone()),
                Piece::Live(t, c) => Piece::Live(self.text(*t), *c),
                Piece::Number(e, d) => Piece::Number(self.expr(e), *d),
                Piece::TimeSpan(e) => Piece::TimeSpan(self.expr(e)),
                Piece::Name(e, n) => Piece::Name(self.expr(e), n.clone()),
                Piece::Optional(i) => Piece::Optional(self.pieces(i)),
                Piece::Span(i) => Piece::Span(self.pieces(i)),
                Piece::Empty => Piece::Empty,
                Piece::Pick(e, ids, c) => Piece::Pick(self.expr(e), ids.iter().map(|t| self.text(*t)).collect(), *c),
            })
            .collect()
    }

    fn style(&mut self, s: &Style) -> Style {
        Style {
            family: s.family,
            px: s.px,
            weight: s.weight,
            color: self.color(&s.color),
            line_height: s.line_height,
            align: s.align,
            max_lines: s.max_lines,
            markdown: s.markdown,
            tight: s.tight,
            size: self.opt(&s.size),
            weight_of: self.opt(&s.weight_of),
            lines_of: self.opt(&s.lines_of),
            family_from: s.family_from.map(|t| self.text(t)),
            marks: s.marks.iter().map(|m| TextMark { from: self.expr(&m.from), to: self.expr(&m.to), color: self.opt_color(&m.color), look: m.look }).collect(),
            markdown_colors: s.markdown_colors.as_ref().map(|c| {
                let mut out: [Option<Color>; 5] = Default::default();
                for (k, x) in c.iter().enumerate() {
                    out[k] = self.opt_color(x);
                }
                Box::new(out)
            }),
            images: s.images,
            code_block: s.code_block.as_ref().map(|c| Box::new(self.color(c))),
            paragraph: s.paragraph,
            list_indent: s.list_indent,
        }
    }

    fn image_source(&mut self, s: &ImageSource) -> ImageSource {
        match s {
            ImageSource::Live(t) => ImageSource::Live(self.text(*t)),
            other => other.clone(),
        }
    }

    fn instruction(&mut self, i: &Instr) -> Instr {
        match i {
            Instr::Group { shadow } => Instr::Group { shadow: shadow.as_ref().map(|s| self.shadow(s)) },
            Instr::Shape { shape, fusion } => Instr::Shape { shape: self.shape(shape), fusion: self.expr(fusion) },
            Instr::Fill { paint, alpha, rim, light, border, glass_spec } => Instr::Fill {
                paint: Box::new(self.paint(paint)),
                alpha: self.expr(alpha),
                rim: self.expr(rim),
                light: light.as_ref().map(|l| Box::new(Light { amount: l.amount, from_y: self.expr(&l.from_y), height: l.height })),
                border: border.as_ref().map(|b| Box::new((self.expr(&b.0), self.color(&b.1), self.expr(&b.2)))),
                glass_spec: glass_spec.as_ref().map(|g| Box::new(self.glass(g))),
            },
            Instr::Clip(c) => Instr::Clip(c.as_ref().map(|(s, f)| (self.shape(s), *f))),
            Instr::Transform(t) => Instr::Transform(t.as_ref().map(|t| self.transform(t))),
            Instr::Opacity(o) => Instr::Opacity(self.opt(o)),
            Instr::Particles(p) => Instr::Particles(Box::new(Particles {
                at: self.point(&p.at),
                area: self.point(&p.area),
                count: p.count,
                life: (self.expr(&p.life.0), self.expr(&p.life.1)),
                speed: (self.expr(&p.speed.0), self.expr(&p.speed.1)),
                direction: self.expr(&p.direction),
                spread: self.expr(&p.spread),
                gravity: self.point(&p.gravity),
                drag: self.expr(&p.drag),
                size: (self.expr(&p.size.0), self.expr(&p.size.1)),
                colors: (self.color(&p.colors.0), self.color(&p.colors.1)),
                opacity: (self.expr(&p.opacity.0), self.expr(&p.opacity.1)),
                shape: p.shape,
                emit: self.expr(&p.emit),
                burst: p.burst,
                alpha: self.expr(&p.alpha),
            })),
            Instr::TextFx(f) => Instr::TextFx(Box::new(TextFx {
                gradient: f.gradient.as_ref().map(|g| self.paint(g)),
                outline: f.outline.as_ref().map(|(e, c)| (self.expr(e), self.color(c))),
                shadow: f.shadow.as_ref().map(|s| self.shadow(s)),
                letter_move: f.letter_move.as_ref().map(|p| self.point(p)),
                letter_opacity: self.opt(&f.letter_opacity),
                letter_scale: self.opt(&f.letter_scale),
            })),
            Instr::Selectable(c) => Instr::Selectable(self.color(c)),
            Instr::Effect(x) => Instr::Effect(Box::new(Effects {
                alpha: self.expr(&x.alpha),
                blur: self.opt(&x.blur),
                glow: x.glow.as_ref().map(|(a, b, c)| (self.expr(a), self.expr(b), self.opt_color(c))),
                saturation: self.opt(&x.saturation),
                brightness: self.opt(&x.brightness),
                contrast: self.opt(&x.contrast),
                hue: self.opt(&x.hue),
                mask: x.mask.as_ref().map(|m| match m {
                    Mask::Linear(a, b) => Mask::Linear(self.point(a), self.point(b)),
                    Mask::Radial(a, b, c) => Mask::Radial(self.point(a), self.expr(b), self.expr(c)),
                }),
                mode: x.mode,
                shader: x.shader.as_ref().map(|s| GroupShader { shader: s.shader, values: self.exprs(&s.values), time: self.opt(&s.time), on: self.opt(&s.on) }),
            })),
            Instr::Fade(e) => Instr::Fade(self.expr(e)),
            Instr::Solid { shape, color, alpha, glass_spec } => Instr::Solid {
                shape: self.shape(shape),
                color: Box::new(self.color(color)),
                alpha: self.expr(alpha),
                glass_spec: glass_spec.as_ref().map(|g| Box::new(self.glass(g))),
            },
            Instr::Shader { shader, target, corner, alpha, values, colors, time, pointer, behind } => Instr::Shader {
                shader: *shader,
                target: Box::new((self.expr(&target.0), self.expr(&target.1), self.expr(&target.2), self.expr(&target.3))),
                corner: self.expr(corner),
                alpha: self.expr(alpha),
                values: self.exprs(values),
                colors: colors.iter().map(|c| self.color(c)).collect(),
                time: self.opt(time),
                pointer: pointer.as_ref().map(|p| Box::new(self.point(p))),
                behind: *behind,
            },
            Instr::Text { content, at, anchor, width, style, alpha, measure } => Instr::Text {
                content: self.content(content),
                at: self.point(at),
                anchor: *anchor,
                width: self.opt(width),
                style: Box::new(self.style(style)),
                alpha: self.expr(alpha),
                measure: measure.map(|(a, b)| (self.prop(a), self.prop(b))),
            },
            Instr::Field { text, zone, at, width, style, alpha, placeholder, selection, secret, passive, lines, height, send, mentions, paste_to_logic } => Instr::Field {
                text: self.text(*text),
                zone: self.sname(zone),
                at: Box::new(self.point(at)),
                width: self.expr(width),
                style: Box::new(self.style(style)),
                alpha: self.expr(alpha),
                placeholder: Box::new(self.content(placeholder)),
                selection: Box::new(self.color(selection)),
                secret: *secret,
                passive: *passive,
                lines: *lines,
                height: self.opt(height),
                send: self.expr(send),
                mentions: mentions.as_ref().map(|m| Box::new((self.color(&m.0), self.opt_color(&m.1)))),
                paste_to_logic: *paste_to_logic,
            },
            Instr::Image { image, target, alpha, tint, cell, fit } => Instr::Image {
                image: self.image(*image),
                target: Box::new((self.expr(&target.0), self.expr(&target.1), self.expr(&target.2), self.expr(&target.3))),
                alpha: self.expr(alpha),
                tint: tint.as_ref().map(|c| Box::new(self.color(c))),
                cell: cell.as_ref().map(|c| Box::new((self.expr(&c.0), self.expr(&c.1), self.expr(&c.2)))),
                fit: *fit,
            },
            Instr::Window { .. } => {
                self.fail("a window in a row".to_owned());
                i.clone()
            }
            Instr::Terminal(_) => {
                self.fail("a terminal in a row".to_owned());
                i.clone()
            }
        }
    }

    fn behavior(&mut self, b: &Behavior) -> Behavior {
        match b {
            Behavior::Blink { prop, every, duration } => Behavior::Blink { prop: self.prop(*prop), every: *every, duration: *duration },
            Behavior::Wave { prop, frequency, amplitude } => Behavior::Wave { prop: self.prop(*prop), frequency: *frequency, amplitude: self.expr(amplitude) },
            Behavior::Follow { prop, to } => Behavior::Follow { prop: self.prop(*prop), to: self.expr(to) },
            Behavior::Bind { prop, to } => Behavior::Bind { prop: self.prop(*prop), to: self.expr(to) },
            Behavior::Sort { keys, ord, pos } => Behavior::Sort {
                keys: keys.iter().map(|k| self.exprs(k)).collect(),
                ord: ord.iter().map(|p| self.prop(*p)).collect(),
                pos: pos.iter().map(|p| self.prop(*p)).collect(),
            },
            Behavior::Places { places, lengths, start, at } => Behavior::Places {
                places: self.exprs(places),
                lengths: self.exprs(lengths),
                start: self.expr(start),
                at: at.iter().map(|p| self.prop(*p)).collect(),
            },
            Behavior::Keep { scroll, starts, lengths, until, pinned } => Behavior::Keep {
                scroll: self.prop(*scroll),
                starts: self.exprs(starts),
                lengths: self.exprs(lengths),
                until: self.expr(until),
                pinned: pinned.map(|f| self.fact(f)),
            },
            Behavior::Stick { scroll, until, pinned, shown } => Behavior::Stick { scroll: self.prop(*scroll), until: self.expr(until), pinned: self.fact(*pinned), shown: self.expr(shown) },
            Behavior::Advance { prop, per_second } => Behavior::Advance { prop: self.prop(*prop), per_second: self.expr(per_second) },
            Behavior::Gaze { x, y, center, reach, distance, rest } => Behavior::Gaze {
                x: self.prop(*x),
                y: self.prop(*y),
                center: self.point(center),
                reach: *reach,
                distance: *distance,
                rest: self.point(rest),
            },
        }
    }

    fn told(&mut self, t: &Told) -> Told {
        Told {
            role: t.role,
            value: t.value.as_ref().map(|v| match v {
                Said::Text(c) => Said::Text(self.content(c)),
                Said::Number(e) => Said::Number(self.expr(e)),
            }),
            checked: self.opt(&t.checked),
            selected: self.opt(&t.selected),
        }
    }

    fn candidate(&mut self, k: &Candidate) -> Candidate {
        Candidate {
            name: self.string(&k.name),
            line: k.line,
            at: self.instr(k.at),
            zblock: k.zblock.map(|z| self.zblock(z)),
            shape: self.shape(&k.shape),
            active: self.opt(&k.active),
            visible: self.opt(&k.visible),
            under: k.under.iter().map(|t| self.transform(t)).collect(),
            forced: k.forced,
            cursor: k.cursor,
            cursor_when: self.opt(&k.cursor_when),
            carries: k.carries.as_ref().map(|c| self.content(c)),
            carry_icon: k.carry_icon.as_ref().map(|c| self.content(c)),
            label: k.label.as_ref().map(|c| self.content(c)),
            reach: k.reach,
            within: k.within.as_ref().map(|w| self.string(w)),
            told: k.told.as_ref().map(|t| Box::new(self.told(t))),
            handle: k.handle.as_ref().map(|h| Box::new(crate::scene::Handle { window: self.expr(&h.window), edges: h.edges })),
            yields: self.opt(&k.yields),
        }
    }

    fn scope_rc(&mut self, s: &Rc<Scope>) -> Rc<Scope> {
        let p = Rc::as_ptr(s) as usize;
        if let Some(i) = self.base.iter().position(|b| *b == p) {
            if i != self.row_at {
                return s.clone();
            }
        }
        if let Some(done) = self.scopes.get(&p) {
            return done.clone();
        }
        let new = if Rc::ptr_eq(s, &self.row_then) {
            // The row's scope as it was: the other row's, as it is.
            self.row_now.clone()
        } else if s.row_of.as_ref().is_some_and(|r| r.site == self.from.site && r.k == self.from.k) {
            // The row's scope with what this child wrote in it: the other row's, with that carried.
            match scope_writes(&self.row_then, s) {
                Ok(w) => {
                    let w = self.writes(&w);
                    let mut now = (*self.row_now).clone();
                    write_scope(&mut now, w);
                    Rc::new(now)
                }
                Err(why) => {
                    self.fail(why);
                    s.clone()
                }
            }
        } else {
            Rc::new(self.scope(s))
        };
        self.scopes.insert(p, new.clone());
        new
    }

    fn writes(&mut self, w: &ScopeWrites) -> ScopeWrites {
        ScopeWrites {
            exprs: w.exprs.iter().map(|(k, v)| (self.name(k), self.expr(v))).collect(),
            colors: w.colors.iter().map(|(k, v)| (self.name(k), self.color(v))).collect(),
            strings: w.strings.iter().map(|(k, v)| (self.name(k), v.clone())).collect(),
            contents: w.contents.iter().map(|(k, v)| (self.name(k), self.content(v))).collect(),
            alias: w.alias.iter().map(|(k, v)| (self.name(k), self.name(v))).collect(),
            with_parts: w.with_parts.iter().map(|k| self.name(k)).collect(),
            springs: w.springs.iter().map(|(k, v)| (self.name(k), *v)).collect(),
            color_alpha: w.color_alpha.iter().map(|(k, v)| (self.name(k), self.expr(v))).collect(),
            loose: w.loose.iter().map(|(k, v)| (self.name(k), *v)).collect(),
        }
    }

    fn scope(&mut self, s: &Scope) -> Scope {
        fn keys<V>(r: &mut Reloc, m: &HashMap<String, V>, mut f: impl FnMut(&mut Reloc, &V) -> V) -> HashMap<String, V> {
            m.iter().map(|(k, v)| (r.name(k), f(r, v))).collect()
        }
        let mut exprs = keys(self, &s.exprs, |r, e| r.expr(e));
        // Without `key`, the row's `index` is a number: the other row's (as `for_iteration` makes it).
        if let Some(r) = &s.row_of
            && r.site == self.from.site
            && r.k == self.from.k
            && !r.keyed
        {
            let index = format!("{}.index", r.var);
            if exprs.contains_key(&index) {
                exprs.insert(index, r.from.clone() + Expr::K(self.to.k as f32));
            }
        }
        // A record passed to a component (`Card(m)`): its `.index` is the record's number, read
        // from its name (`said.5` → 5).
        let record = format!("{}.{}", self.from.model, self.from.k);
        for (p, target) in &s.alias {
            let index = format!("{p}.index");
            if *target == record && s.exprs.get(&index).is_some_and(|e| e.constant() == Some(self.from.k as f32)) {
                exprs.insert(self.name(&index), Expr::K(self.to.k as f32));
            }
        }
        Scope {
            exprs,
            colors: keys(self, &s.colors, |r, c| r.color(c)),
            strings: keys(self, &s.strings, |_, v| v.clone()),
            contents: keys(self, &s.contents, |r, c| r.content(c)),
            alias: keys(self, &s.alias, |r, v| r.name(v)),
            let_mark: self.name(&s.let_mark),
            with_parts: s.with_parts.iter().map(|k| self.name(k)).collect(),
            suffix: self.name(&s.suffix),
            visible: self.opt(&s.visible),
            row: s.row,
            instance: s.instance.clone(),
            springs: s.springs.clone(),
            outer_scope: s.outer_scope.as_ref().map(|o| o.iter().map(|x| self.scope_rc(x)).collect()),
            library: s.library,
            strict: s.strict,
            color_alpha: keys(self, &s.color_alpha, |r, e| r.expr(e)),
            loose: keys(self, &s.loose, |_, v| *v),
            folds: s.folds,
            row_of: s.row_of.as_ref().map(|r| {
                let mut r = r.clone();
                if r.site == self.from.site && r.k == self.from.k {
                    r.k = self.to.k;
                }
                // A row of a list inside the record (`for a in m.pics`): that list is the other record's.
                r.model = self.name(&r.model);
                r.count = r.count.map(|f| self.fact(f));
                r.from = self.expr(&r.from);
                r
            }),
        }
    }

    fn map_val(&mut self, v: &MapVal) -> MapVal {
        match v {
            MapVal::Gone => MapVal::Gone,
            MapVal::Member => MapVal::Member,
            MapVal::Prop(p) => MapVal::Prop(self.prop(*p)),
            MapVal::Fact(f) => MapVal::Fact(self.fact(*f)),
            MapVal::Signal(s) => MapVal::Signal(*s),
            MapVal::Text(t) => MapVal::Text(self.text(*t)),
            MapVal::Image(i) => MapVal::Image(self.image(*i)),
            MapVal::Measure(a, b) => MapVal::Measure(self.prop(*a), self.prop(*b)),
            MapVal::Gesture(g) => MapVal::Gesture(*g),
            MapVal::Expr(e) => MapVal::Expr(self.expr(e)),
            MapVal::Line(l) => MapVal::Line(*l),
            MapVal::Color(c) => MapVal::Color(self.color(c)),
            MapVal::Spring(s) => MapVal::Spring(*s),
            MapVal::Site(s) => MapVal::Site(*s),
            MapVal::ImageSite((s, i)) => MapVal::ImageSite((*s, self.image(*i))),
            MapVal::Name(n) => MapVal::Name(self.name(n)),
            MapVal::Number(n) => MapVal::Number(*n),
            MapVal::Shader(s) => MapVal::Shader(*s),
        }
    }

    fn unit(&mut self, u: &Unit<'a>) -> Unit<'a> {
        let instrs = u.instrs.iter().map(|i| self.instruction(i)).collect();
        let props = u.props.iter().map(|(n, v, s)| (self.sname(n), *v, *s)).collect();
        let behaviors = u.behaviors.iter().map(|b| self.behavior(b)).collect();
        let zblocks = u.zblocks.iter().map(|z| crate::scene::ZBlock { range: self.instrs(&z.range), z: self.expr(&z.z), parent: self.zparent(z.parent) }).collect();
        let facts = u.facts.iter().map(|(n, v)| (self.sname(n), *v)).collect();
        let texts = u.texts.iter().map(|(n, v)| (self.sname(n), v.clone())).collect();
        let images = u.images.iter().map(|(s, d)| (self.image_source(s), *d)).collect();
        let prop_aliases = u.prop_aliases.iter().map(|(n, p)| (self.sname(n), self.prop(*p))).collect();
        let types = u.types.iter().map(|(n, t)| (self.name(n), t.clone())).collect();
        let candidates = u.candidates.iter().map(|k| self.candidate(k)).collect();
        let rules = u.rules.iter().map(|(n, chain)| (*n, chain.iter().map(|s| self.scope_rc(s)).collect())).collect();
        let scrolls = u
            .scrolls
            .iter()
            .map(|(n, p, a, b, s, f, g, i)| (self.name(n), self.prop(*p), self.expr(a), self.expr(b), *s, self.fact(*f), g.map(|g| self.fact(g)), *i))
            .collect();
        let zone_springs = u.zone_springs.iter().map(|(n, a, b)| (self.name(n), self.prop(*a), self.prop(*b))).collect();
        let maps = u.maps.iter().map(|(m, k, v)| (*m, self.name(k), self.map_val(v))).collect();
        let let_props = u.let_props.iter().map(|(e, p)| (self.expr(e), self.prop(*p))).collect();
        let counters = u.counters.iter().map(|(p, n)| (self.name(p), n - self.src.copies + self.dst.copies)).collect();
        let row_writes = u.row_writes.as_ref().map(|w| self.writes(w));
        let a = &u.after;
        let after = After {
            last_size: a.last_size.as_ref().map(|(x, y)| (self.expr(x), self.expr(y))),
            last_alpha: self.expr(&a.last_alpha),
            resolved_name: a.resolved_name.as_ref().map(|(x, y, n)| (*x, *y, self.name(n))),
            noting: a.noting,
            peeked: a.peeked,
            named: a.named,
            current_class: a.current_class.clone(),
            in_slot: a.in_slot,
            declaring_zone: a.declaring_zone,
        };
        let shift = |src: usize, end: usize, dst: usize| dst + (end - src);
        let end = Starts {
            instrs: shift(u.at.instrs, u.end.instrs, self.dst.instrs),
            props: shift(u.at.props, u.end.props, self.dst.props),
            behaviors: shift(u.at.behaviors, u.end.behaviors, self.dst.behaviors),
            zblocks: shift(u.at.zblocks, u.end.zblocks, self.dst.zblocks),
            facts: shift(u.at.facts, u.end.facts, self.dst.facts),
            texts: shift(u.at.texts, u.end.texts, self.dst.texts),
            images: shift(u.at.images, u.end.images, self.dst.images),
            prop_aliases: shift(u.at.prop_aliases, u.end.prop_aliases, self.dst.prop_aliases),
            types: shift(u.at.types, u.end.types, self.dst.types),
            candidates: shift(u.at.candidates, u.end.candidates, self.dst.candidates),
            rules: shift(u.at.rules, u.end.rules, self.dst.rules),
            scrolls: shift(u.at.scrolls, u.end.scrolls, self.dst.scrolls),
            zone_springs: shift(u.at.zone_springs, u.end.zone_springs, self.dst.zone_springs),
            copies: shift(u.at.copies, u.end.copies, self.dst.copies),
            next_zparent: self.dst.next_zparent + (u.end.next_zparent - u.at.next_zparent),
            others: self.dst.others.clone(),
        };
        Unit {
            row: self.to.clone(),
            row_scope: self.row_now.clone(),
            inputs: Inputs { base: u.inputs.base.clone(), row: u.inputs.row, flags: u.inputs.flags.clone(), under: u.inputs.under.clone(), measure: self.measure.map(|m| m.1) },
            at: self.dst.clone(),
            end,
            instrs,
            props,
            behaviors,
            zblocks,
            facts,
            texts,
            images,
            prop_aliases,
            types,
            candidates,
            rules,
            scrolls,
            zone_springs,
            maps,
            let_props,
            counters,
            row_writes,
            after,
        }
    }
}

#[cfg(test)]
mod tests {
    /// Everything the compiler makes of a scene, printed.
    fn printed(path: &str, stamping: bool) -> String {
        super::FORCED.with(|f| f.set(Some(stamping)));
        let r = crate::scenes::from_file::read(path);
        super::FORCED.with(|f| f.set(None));
        match r {
            Err(e) => format!("error: {e}"),
            Ok(s) => format!(
                "{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}",
                s.props, s.instrs, s.behaviors, s.prop_aliases, s.zones, s.zblocks, s.zone_springs, s.texts, s.facts, s.rules, s.models, s.types,
                s.spans, s.copy_rules, s.pages, s.twin_of, s.images
            ),
        }
    }

    /// A `for`'s rows stamped are the rows read: the same scene, to the last name and number,
    /// for the scenes whose lists stamping carries (and the one whose rows it must not).
    #[test]
    fn stamped_rows_are_the_rows_read() {
        let root = env!("CARGO_MANIFEST_DIR");
        for scene in ["stamp-chat", "stamp-grid", "stamp-index", "list-key", "list-mixed", "model-and-for", "list-keep", "z-in-for", "zone-in-repeat-in-for", "list-of-a-thousand", "two-keyed-fors"] {
            let path = format!("{root}/tests/{scene}.plm");
            let read = printed(&path, false);
            let stamped = printed(&path, true);
            assert!(!read.starts_with("error"), "{scene}: {read}");
            if read != stamped {
                let at = read.bytes().zip(stamped.bytes()).position(|(a, b)| a != b).unwrap_or(0);
                let from = at.saturating_sub(120);
                panic!("{scene}: stamped ≠ read at {at}:\n read:    …{}…\n stamped: …{}…", &read[from..(at + 120).min(read.len())], &stamped[from..(at + 120).min(stamped.len())]);
            }
        }
    }

    /// Carrying a name to another row: its mark, its record and the counter's numbers, nothing else.
    #[test]
    fn names_carried() {
        let from = super::RowOf { site: 1, k: 5, var: "m".into(), model: "said".into(), keyed: true, count: None, from: crate::scene::Expr::K(0.0) };
        let to = super::RowOf { k: 12, ..from.clone() };
        let shift = |s: &str, counters: &[(&str, usize)]| {
            let marks = [format!("#m{}", from.k), format!("said.{}", from.k), format!("#m{}", to.k), format!("said.{}", to.k)];
            let table: std::collections::HashMap<String, (String, usize)> = counters.iter().map(|(p, n)| (format!("{p}{n}"), ((*p).to_owned(), *n))).collect();
            super::carry_name(s, &marks, &table, 100, 300)
        };
        assert_eq!(shift("bub#m5", &[]), "bub#m12");
        assert_eq!(shift("bub#m51", &[]), "bub#m51", "another row's mark");
        assert_eq!(shift("said.5.text", &[]), "said.12.text");
        assert_eq!(shift("said.5", &[]), "said.12");
        assert_eq!(shift("said.55.text", &[]), "said.55.text");
        assert_eq!(shift("unsaid.5", &[]), "unsaid.5");
        assert_eq!(shift("said.5.pics.5.name", &[]), "said.12.pics.5.name");
        assert_eq!(shift("cell.5", &[]), "cell.5");
        assert_eq!(shift("\u{b7}placed123", &[("\u{b7}placed", 123)]), "\u{b7}placed323");
        assert_eq!(shift("\u{b7}placed123", &[]), "\u{b7}placed123", "a number the counter did not give while it was read");
        assert_eq!(shift("hit#m5#Chip104.hover", &[("#Chip", 104)]), "hit#m12#Chip304.hover");
        assert_eq!(shift("\u{b7}rb#m5104", &[("\u{b7}rb#m5", 104)]), "\u{b7}rb#m12304");
    }
}
