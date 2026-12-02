//! The rows a `for` over a big model makes are the ones its list has reached (`docs/design-rows-made.md`).
//!
//! `model said max 160` with a `for m in said` that draws a chat: every row was read and kept,
//! 160 of them, while a chat shows forty. A scene read from a file now makes the first
//! `FIRST` rows of such a `for` (a model of more than `CUT_ABOVE` records), and says so in
//! `Scene::rows`. When the list goes past what was made (its `count`), the render asks for the
//! scene to be read again with more rows (`from_file::grow_rows`), and it is put in place as a
//! saved scene is: what has a name (properties, facts, texts, zones) carries on. Rows made are
//! never let go: a list that was long once is ready to be long again.
//!
//! A scene made with fewer rows is the same scene while its lists do not go past them: a row
//! past `count` is not there (`show`, its zones and its rules asleep), so it was only memory.
//! `PLEAMAR_ROWS=all` makes every row, as before (the same compiled scene: what
//! `examples/scene-fingerprint.rs` compares); `PLEAMAR_ROWS=N` makes N at first.
//!
//! A list inside a record (`list opts max 12` in `model said max 160`) is the same, once per
//! record: a `for o in m.opts` makes the first `INNER_FIRST` rows of it in every record, when
//! the model holds more than `CUT_ABOVE` records of that list (160 × 12). Its rows are asked
//! for by the list in every record (`said.*.opts`), not record by record: a record's rows are
//! read once or twice and stamped onto the others (`stamp`), so every record makes as many.
//! When one record's list goes past them, every record's grows (`grown_inner`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Mutex;

/// Rows made at first, of a `for` over a model of more than `CUT_ABOVE` records.
pub const FIRST: usize = 48;
/// A model of this many records or fewer always has all its rows made: it is not worth a second reading.
pub const CUT_ABOVE: usize = 64;
/// Rows made at first of a list inside a record, in every record (when the model holds more than
/// `CUT_ABOVE` records of it): most records' lists are empty or short.
pub const INNER_FIRST: usize = 4;

/// What a reading of a scene may make, while it is read on this thread.
struct Limits {
    first: usize,
    /// Rows already asked for, by model (the most its list reached).
    wanted: HashMap<String, usize>,
}

thread_local! {
    static LIMITS: RefCell<Option<Limits>> = const { RefCell::new(None) };
    /// Whether a `for` of this reading made fewer rows than its model holds.
    static CUT: Cell<bool> = const { Cell::new(false) };
}

/// The rows asked for so far, by the scene's path: a scene read again (saved, or grown) makes
/// as many as the last one, so a list does not lose its rows with a save.
static WANTED: Mutex<Option<HashMap<String, HashMap<String, usize>>>> = Mutex::new(None);

/// `PLEAMAR_ROWS`: `all`, every row (None); a number, as many at first; otherwise `FIRST`.
fn first() -> Option<usize> {
    match std::env::var("PLEAMAR_ROWS") {
        Ok(v) if v.trim() == "all" => None,
        Ok(v) => Some(v.trim().parse::<usize>().ok().filter(|n| *n > 0).unwrap_or(FIRST)),
        Err(_) => Some(FIRST),
    }
}

/// Reads with rows made as they are needed: `read` is a reading of the scene at `path`.
/// The second value says whether some `for` made fewer rows than its model holds.
pub fn reading<T>(path: &str, read: impl FnOnce() -> T) -> (T, bool) {
    let Some(first) = first() else { return (read(), false) };
    let wanted = WANTED.lock().unwrap().as_ref().and_then(|w| w.get(path)).cloned().unwrap_or_default();
    if wanted.contains_key(ALL) {
        return (read(), false);
    }
    LIMITS.with(|l| *l.borrow_mut() = Some(Limits { first, wanted }));
    CUT.with(|c| c.set(false));
    let r = read();
    LIMITS.with(|l| *l.borrow_mut() = None);
    (r, CUT.with(Cell::get))
}

/// The rows asked for so far of model `model` of the scene at `path` (0: none).
pub fn wanted(path: &str, model: &str) -> usize {
    WANTED.lock().unwrap().as_ref().and_then(|w| w.get(path)).and_then(|w| w.get(model).or_else(|| w.get(ALL))).copied().unwrap_or(0)
}

/// The scene at `path` reads only with all its rows (something names a row past the first
/// ones): from now on, its readings make them all.
pub fn all(path: &str) {
    want(path, ALL, usize::MAX);
}

/// The name under which `all` is kept: no model is called so.
const ALL: &str = "*";

/// Asks for at least `rows` of model `model` in the next readings of the scene at `path`.
pub fn want(path: &str, model: &str, rows: usize) {
    let mut w = WANTED.lock().unwrap();
    let e = w.get_or_insert_with(HashMap::new).entry(path.to_owned()).or_default().entry(model.to_owned()).or_insert(0);
    *e = (*e).max(rows);
}

/// How many rows a `for` over `model`, of `capacity` records, makes in this reading.
pub(crate) fn rows_for(model: &str, capacity: usize) -> usize {
    if capacity <= CUT_ABOVE {
        return capacity;
    }
    let made = LIMITS.with(|l| l.borrow().as_ref().map(|l| capacity.min(l.first.max(l.wanted.get(model).copied().unwrap_or(0)))));
    match made {
        Some(n) if n < capacity => {
            CUT.with(|c| c.set(true));
            n
        }
        _ => capacity,
    }
}

/// How many rows a `for` over a list inside a record makes in this reading: `shape` is that
/// list in every record (`said.*.opts`, see `shape`), `capacity` its `max`, and `across` how
/// many records of it the model holds (160 × 12).
pub(crate) fn inner_rows_for(shape: &str, capacity: usize, across: usize) -> usize {
    if across <= CUT_ABOVE || capacity <= INNER_FIRST {
        return capacity;
    }
    let made = LIMITS.with(|l| l.borrow().as_ref().map(|l| capacity.min(INNER_FIRST.max(l.wanted.get(shape).copied().unwrap_or(0)))));
    match made {
        Some(n) if n < capacity => {
            CUT.with(|c| c.set(true));
            n
        }
        _ => capacity,
    }
}

/// A list inside a record, named for every record: `said.3.opts` is `said.*.opts`, and
/// `menu.2.children.0.children` is `menu.*.children.*.children`. None: a model's own list.
pub fn shape(list: &str) -> Option<String> {
    let parts: Vec<&str> = list.split('.').map(|p| if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) { "*" } else { p }).collect();
    parts.contains(&"*").then(|| parts.join("."))
}

/// How many rows to make when a list of `count` records outgrew `made`: room to grow
/// (twice, or sixteen more), never more than the model holds.
pub fn grown(made: usize, count: usize, capacity: usize) -> usize {
    (made * 2).max(count + 16).min(capacity)
}

/// The same for a list inside a record, whose `max` is small: twice, or as many as it has.
pub fn grown_inner(made: usize, count: usize, capacity: usize) -> usize {
    (made * 2).max(count).min(capacity)
}

#[cfg(test)]
mod tests {
    #[test]
    fn rows_grow_with_room_and_never_past_the_model() {
        assert_eq!(super::grown(48, 49, 160), 96);
        assert_eq!(super::grown(96, 150, 160), 160);
        assert_eq!(super::grown(48, 120, 600), 136);
    }

    #[test]
    fn a_list_in_a_record_is_named_for_every_record_and_grows_to_what_it_has() {
        assert_eq!(super::shape("said.3.opts").as_deref(), Some("said.*.opts"));
        assert_eq!(super::shape("menu.2.children.10.children").as_deref(), Some("menu.*.children.*.children"));
        assert_eq!(super::shape("said"), None);
        assert_eq!(super::grown_inner(4, 5, 12), 8);
        assert_eq!(super::grown_inner(4, 11, 12), 11);
        assert_eq!(super::grown_inner(8, 9, 12), 12);
        // Read with no limits (not from a file): every row.
        assert_eq!(super::inner_rows_for("said.*.opts", 12, 160 * 12), 12);
    }
}
