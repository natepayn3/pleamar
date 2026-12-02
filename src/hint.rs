//! Walking a panel by its letters: the engine behind the `hints` element.
//!
//! What it does, and what it does not. It does not draw and it does not look at
//! coordinates of its own: the zones it offers are the ones whose instruction
//! falls in the stretch of the group the element is written in —the same rule
//! the render uses to hide a group's zones—, and their boxes come from the same
//! memo the mouse uses. It does not press either: it says which zone was asked
//! for, and the render presses it as a hand would, through `Acting`.
//!
//! Why a zone and not a name: a name is the same on every copy of a monitor
//! (`z_a#screen0`, `z_a#screen1`), and the press by name takes the first one
//! that is on screen. A zone index is one zone, on one copy, with no question.

use crate::agent::{Role, role_of};
use crate::scene::Scene;
use std::time::Instant;

/// What the walking says about a key it was given.
pub enum Answer {
    /// Not ours: it goes on to the terminal, the field, the rules.
    Pass,
    /// Ours, and it is not a chord yet.
    Taken,
    /// Ours, and the walking is over.
    Cancel,
    /// Ours, and this zone is what was asked for.
    Pick(usize),
}

/// The walking, as the render keeps it between frames.
#[derive(Default)]
pub struct Walking {
    /// Which `hints` element is on, if any.
    hint: Option<usize>,
    /// What has been typed of a chord.
    typed: String,
    /// When the half-typed prefix is forgotten. `None` while nothing is typed:
    /// the walking itself has no clock, it ends on a chord or on Escape.
    until: Option<Instant>,
    /// How long a half-typed chord waits for its next key.
    wait: std::time::Duration,
    /// The zones it offers, in the order it offers them.
    zones: Vec<usize>,
    /// One chord per zone, the same order.
    chords: Vec<String>,
    /// The name of each zone it offers, in the same order. A zone index is
    /// only an index: if the scene is read again while the walking is on, that
    /// number points at a different zone —a calendar row, a thumbnail— and the
    /// press would land somewhere nobody asked for. The name is checked first.
    ids: Vec<&'static str>,
    /// Each zone's box, as it was when the walking started, in the logical
    /// pixels of its own surface (not of the scene's plane: each monitor's copy
    /// sits somewhere else on it).
    boxes: Vec<[f32; 4]>,
    /// Where each label goes, already kept apart from the others: the engine is the
    /// only one that sees every box at once, so it is the one that can promise that
    /// two labels never land on the same spot.
    spots: Vec<[f32; 2]>,
    /// The element that has just stopped, so the render can take its rows down.
    stopped: Option<usize>,
    /// Whether the keyboard the render holds exclusively was borrowed for this walking, to be
    /// given back when it ends (`give_back`).
    lent: bool,
}

impl Walking {
    pub fn on(&self) -> bool {
        self.hint.is_some()
    }

    /// The channels it offers, in order: what a person reads over the panel.
    pub fn chords(&self) -> &[String] {
        &self.chords
    }

    /// The zones, in the same order.
    pub fn zones(&self) -> &[usize] {
        &self.zones
    }

    /// Starts walking `scene.hints[h]`, over the zones that are alive now.
    ///
    /// `live` and `bounds` are the render's own memo: the same answer the mouse
    /// gets, so a hint is never offered over something a hand could not press.
    /// It answers how many zones it found; with none it does not start.
    pub fn start(&mut self, scene: &Scene, h: usize, live: &[bool], bounds: &[Option<[f32; 4]>], cut: &[Option<[f32; 4]>], shown: &[[f32; 4]], limit: usize) -> usize {
        //  An element the scene does not have (it was read again, and has fewer): nothing to walk.
        let Some(hint) = scene.hints.get(h) else {
            self.forget();
            return 0;
        };
        let mut zones: Vec<usize> = (0..scene.zones.len())
            .filter(|k| hint.instrs.contains(&scene.zones[*k].at))
            .filter(|k| live.get(*k).copied().unwrap_or(false))
            .filter(|k| bounds.get(*k).copied().flatten().is_some())
            //  A zone the scene clips away is alive but cannot be reached: what it marks is not
            //  drawn (a page scrolled, a whole section gone). Its badge would sit over something
            //  else, so it is not offered. `cut` is the rect each instruction is clipped to, and
            //  the middle of the zone is what has to fall inside it.
            .filter(|k| in_sight(cut, scene.zones[*k].at, bounds[*k].unwrap_or([0.0; 4])))
            .filter(|k| {
                let z = &scene.zones[*k];
                let word = role_word(role_of(scene, *k, z));
                //  A copy per monitor aliases every zone (`away_z#screen0`), and `except:` is
                //  written with the name the scene uses: compare without the monitor's tail.
                let base = z.id.split("#screen").next().unwrap_or(z.id);
                hint.roles.contains(&word) && !hint.except.iter().any(|e| e.as_str() == base)
            })
            .collect();
        if zones.is_empty() {
            //  This copy has nothing to offer. A walking that is on belongs to another copy: the
            //  render tries every copy of a `screens: each` surface before choosing one, and a
            //  copy that cannot be walked must not end the one that can, nor take its rows down
            //  in the same frame (#178). Only the element that was walking ends for want of zones.
            if self.hint.is_some_and(|w| w != h) {
                return 0;
            }
            self.stop();
            return 0;
        }
        order(&mut zones, bounds);
        room_for(&mut zones, limit);
        let chords = assign(&hint.keys, zones.len());
        let n = zones.len();
        // The boxes come in the plane's coordinates; each surface has its own
        // piece of that plane (`origin`), and what the scene draws with is the
        // surface's. `describe` does the same subtraction to answer.
        let origin = zones
            .first()
            .and_then(|k| bounds.get(*k).copied().flatten())
            .and_then(|b| {
                let (cx, cy) = ((b[0] + b[2]) * 0.5, (b[1] + b[3]) * 0.5);
                shown.iter().find(|s| cx >= s[0] && cx <= s[2] && cy >= s[1] && cy <= s[3]).map(|s| (s[0], s[1]))
            })
            .unwrap_or((0.0, 0.0));
        let boxes: Vec<[f32; 4]> = zones
            .iter()
            .filter_map(|k| bounds.get(*k).copied().flatten())
            .map(|b| [b[0] - origin.0, b[1] - origin.1, b[2] - origin.0, b[3] - origin.1])
            .collect();
        let ids: Vec<&'static str> = zones.iter().map(|k| scene.zones[*k].id).collect();
        if chords.len() < zones.len() {
            eprintln!(
                "hints · {} zones, the letters make {}: write more `keys:`",
                zones.len(),
                chords.len()
            );
            zones.truncate(chords.len());
        }
        let boxes: Vec<[f32; 4]> = boxes.into_iter().take(zones.len()).collect();
        let ids = ids.into_iter().take(zones.len()).collect();
        self.spots = label_spots(&boxes);
        self.hint = Some(h);
        self.typed.clear();
        self.zones = zones;
        self.chords = chords;
        self.boxes = boxes;
        self.ids = ids;
        self.wait = hint.wait;
        // It waits for a person, not for a clock: the badges stay until a chord
        // is typed or Escape. `wait` only times a half-typed prefix.
        self.until = None;
        n
    }

    /// Takes one key. `typed` is what the key produced, when it produced anything.
    pub fn answer(&mut self, scene: &Scene, name: &str, typed: Option<&str>, mods: crate::scene::Mods) -> Answer {
        if self.hint.is_none() {
            return Answer::Pass;
        }
        // A shortcut is never a letter: Ctrl+C, Alt+Tab and the like go on to
        // whoever wants them, as they would with the walking off.
        if mods.ctrl || mods.alt || mods.logo {
            return Answer::Pass;
        }
        match name {
            "Escape" => {
                self.stop();
                return Answer::Cancel;
            }
            "BackSpace" | "Backspace" => {
                if self.typed.pop().is_none() {
                    self.stop();
                    return Answer::Cancel;
                }
                self.touch();
                return Answer::Taken;
            }
            _ => {}
        }
        let Some(text) = typed else { return Answer::Pass };
        let mut it = text.chars();
        let (Some(ch), None) = (it.next(), it.next()) else { return Answer::Pass };
        let ch = ch.to_ascii_lowercase();
        if !ch.is_ascii_alphanumeric() {
            return Answer::Pass;
        }
        self.typed.push(ch);
        self.touch();
        if let Some(i) = self.chords.iter().position(|c| *c == self.typed) {
            let zone = self.zones[i];
            // The scene may have been read again under the walking: the number
            // would then be another zone, and the press would land on it. The
            // name says whether this is still the one it offered.
            let same = scene.zones.get(zone).is_some_and(|z| z.id == self.ids[i]);
            self.stop();
            if !same {
                eprintln!("hints · the scene was read again while walking: not pressing");
                return Answer::Cancel;
            }
            return Answer::Pick(zone);
        }
        if self.chords.iter().any(|c| c.starts_with(self.typed.as_str())) {
            return Answer::Taken;
        }
        // Nothing starts with that: the chord is not one of ours. It starts
        // again from nothing rather than ending, as Vimium does.
        self.typed.clear();
        Answer::Taken
    }

    /// Whether a half-typed chord has waited long enough for its next key.
    ///
    /// The walking does not end here: the prefix is forgotten and the whole set
    /// of badges lights again, as if nothing had been typed.
    pub fn expired(&self) -> bool {
        self.until.is_some_and(|u| Instant::now() >= u)
    }

    /// When a half-typed chord is to be forgotten, if one is: the render has to wake up then,
    /// or a scene that does not move kept it until something else woke it.
    pub fn deadline(&self) -> Option<Instant> {
        self.hint.and(self.until)
    }

    /// Forgets a half-typed chord, and nothing else: the badges stay.
    pub fn forget_prefix(&mut self) {
        self.typed.clear();
        self.until = None;
    }

    /// Ends the walking, whatever was typed.
    pub fn stop(&mut self) {
        if self.hint.is_some() {
            self.stopped = self.hint;
        }
        self.hint = None;
        self.typed.clear();
        self.zones.clear();
        self.chords.clear();
        self.boxes.clear();
        self.ids.clear();
        self.until = None;
    }

    /// Ends the walking with nothing left to take down: the scene it walked is gone (read
    /// again), and its rows went with it. Unlike `stop`, it leaves no element for the render
    /// to unpublish —that number would be the new scene's, another element or none—.
    pub fn forget(&mut self) {
        self.stop();
        self.stopped = None;
    }

    /// The keyboard was borrowed for this walking: it is given back when the walking ends.
    pub fn lend(&mut self) {
        self.lent = true;
    }

    /// Whether a keyboard borrowed for the walking is to be given back now: once, as soon as
    /// the walking is over, however it ended.
    pub fn give_back(&mut self) -> bool {
        if self.lent && self.hint.is_none() {
            self.lent = false;
            return true;
        }
        false
    }

    fn touch(&mut self) {
        self.until = Some(Instant::now() + self.wait);
    }

    /// The element that has just stopped, once.
    pub fn take_stopped(&mut self) -> Option<usize> {
        self.stopped.take()
    }
}

impl Walking {
    /// Which `hints` element is being walked.
    pub fn current(&self) -> Option<usize> {
        self.hint
    }

    /// What the badge of row `i` says, and whether it still answers.
    ///
    /// What is left to type, not the whole chord: with `ab` typed `a`, the one
    /// that answers writes `b`. That is what makes a second letter readable
    /// without counting letters in your head.
    pub fn shown(&self, i: usize) -> (String, f32) {
        let Some(chord) = self.chords.get(i) else { return (String::new(), 0.0) };
        match chord.strip_prefix(self.typed.as_str()) {
            Some(rest) => (rest.to_owned(), 1.0),
            None => (chord.clone(), 0.0),
        }
    }

    /// The box the walking saw for row `i`.
    /// Where its label goes, in the surface's own pixels: the middle of where it is drawn.
    pub fn spot_of(&self, i: usize) -> Option<[f32; 2]> {
        self.spots.get(i).copied()
    }

    pub fn box_of(&self, i: usize) -> Option<[f32; 4]> {
        self.boxes.get(i).copied()
    }
}

/// Whether what a zone marks is drawn: the middle of its box has to fall inside
/// the rect its instruction is clipped to, when it is clipped at all. A page that
/// scrolled takes a whole section out of its `clip`; those zones stay alive, but
/// nothing of them is seen, so the walking does not offer them.
fn in_sight(cut: &[Option<[f32; 4]>], at: usize, b: [f32; 4]) -> bool {
    match cut.get(at) {
        Some(Some(r)) => {
            let (cx, cy) = ((b[0] + b[2]) * 0.5, (b[1] + b[3]) * 0.5);
            cx >= r[0] && cx <= r[2] && cy >= r[1] && cy <= r[3]
        }
        _ => true,
    }
}

/// Where each label goes, kept apart from the ones before it.
///
/// The scene paints them, but only the engine has every box of the offer at once: this
/// is the one place where "would these two labels sit on top of each other?" can be
/// asked and answered. The sizes are the scene's own for a label of two letters in a
/// row of a panel (about 16.9 by 13 of its units), and the places it tries are the ones
/// it used to write itself: under the bar, at the side of a card, at the top right of a
/// row, above anything else. The first free one wins; with none free, it is pushed down.
fn label_spots(boxes: &[[f32; 4]]) -> Vec<[f32; 2]> {
    //  `g`: the air between a label and its control. It is what the scene's thread spans
    //  when the label sits beside or under its zone, so it has to be wide enough to read.
    let (bw, bh, g) = (16.9, 13.0, 2.5);
    let mut out: Vec<[f32; 2]> = Vec::with_capacity(boxes.len());
    let free = |out: &Vec<[f32; 2]>, p: [f32; 2]| {
        out.iter().all(|q| (q[0] - p[0]).abs() >= bw * 0.92 || (q[1] - p[1]).abs() >= bh * 0.96)
    };
    for b in boxes {
        let (x, y) = (b[0], b[1]);
        let (w, h) = (b[2] - b[0], b[3] - b[1]);
        let wide = w > bw * 2.6;
        let big = h > 5.0 * bh && w > 4.0 * bw;
        let mut tries: Vec<[f32; 2]> = Vec::with_capacity(6);
        if y < 0.0 {
            tries.push([x + w * 0.5, y + h + bh * 0.5 + g]);
        } else if big {
            tries.push([x + bw * 0.5 + g, y + h * 0.5]);
        } else if wide {
            //  Down the middle of its row: a menu row is taller than the pill, and
            //  against its top edge it read as hanging off its button.
            tries.push([x + w - bw * 0.3, y + h * 0.5]);
        } else if y - bh > 0.0 {
            tries.push([x + w * 0.5, y - bh * 0.5 - g * 0.5]);
        } else {
            tries.push([x + w * 0.5, y + h + bh * 0.5 + g]);
        }
        for t in [
            [x + w - bw * 0.3, y + g],
            [x + w * 0.5, y + h + bh * 0.5 + g],
            [x + w * 0.5, y - bh * 0.5 - g * 0.5],
            [x + bw * 0.5 + g, y + h - bh * 0.5 - g],
            [x - bw * 0.5 - g, y + h * 0.5],
        ] {
            tries.push(t);
        }
        let mut spot = *tries.last().unwrap();
        for t in &tries {
            if free(&out, *t) {
                spot = *t;
                break;
            }
        }
        let mut k = 0;
        while !free(&out, spot) && k < 10 {
            spot[1] += bh * 1.05;
            k += 1;
        }
        out.push(spot);
    }
    out
}

/// Fills the rows the scene draws: one per chord offered, with the zone's box and the spot of its label.
///
/// Nothing is drawn here. The scene reads `walk.0.key`, `walk.0.x` … and paints
/// them with its own shapes and its own springs, which is the whole point.
pub fn publish(scene: &Scene, h: usize, walking: &Walking, texts: &mut [String], facts: &mut [f32]) {
    let Some(model) = scene.hints.get(h).and_then(|h| h.model.as_ref()) else { return };
    let n = walking.zones().len().min(model.rows.len());
    for i in 0..n {
        let Some(row) = model.rows.get(i) else { break };
        let k = walking.zones()[i];
        let Some(b) = walking.box_of(i) else { continue };
        let (said, lit) = walking.shown(i);
        if let Some(slot) = texts.get_mut(row.key.0 as usize) {
            *slot = said;
        }
        let mut put = |id: crate::scene::FactId, v: f32| {
            if let Some(slot) = facts.get_mut(id.0 as usize) {
                *slot = v;
            }
        };
        let sp = walking.spot_of(i).unwrap_or([b[0], b[1]]);
        put(row.x, sp[0]);
        put(row.y, sp[1]);
        put(row.zx, b[0]);
        put(row.zy, b[1]);
        put(row.w, b[2] - b[0]);
        put(row.h, b[3] - b[1]);
        put(row.lit, lit);
        if let Some(slot) = texts.get_mut(row.target.0 as usize) {
            *slot = scene.zones.get(k).map(|z| z.id.split("#screen").next().unwrap_or(z.id)).unwrap_or("").to_owned();
        }
    }
    if let Some(slot) = facts.get_mut(model.count.0 as usize) {
        *slot = n as f32;
    }
}

/// Takes the rows down: a count of 0 is a list the scene draws nothing of.
pub fn unpublish(scene: &Scene, h: usize, facts: &mut [f32]) {
    if let Some(model) = scene.hints.get(h).and_then(|h| h.model.as_ref())
        && let Some(slot) = facts.get_mut(model.count.0 as usize)
    {
        *slot = 0.0;
    }
}

/// The word a role is known by, which is what `roles:` names.
pub fn role_word(r: Role) -> &'static str {
    match r {
        Role::Button => "button",
        Role::Toggle => "toggle",
        Role::Tab => "tab",
        Role::Link => "link",
        Role::Item => "item",
        Role::Slider => "slider",
        Role::Field => "field",
        Role::List => "list",
        Role::Region => "region",
        Role::Window => "window",
        Role::Text => "text",
    }
}

fn centre(b: [f32; 4]) -> (f32, f32) {
    ((b[0] + b[2]) * 0.5, (b[1] + b[3]) * 0.5)
}

/// Reading order: rows top to bottom, and left to right within a row.
///
/// It reads the boxes the render worked out, never the order the zones were
/// declared in, so the chords land where the eye goes and do not depend on
/// anything accidental inside `Scene::zones`.
fn order(zones: &mut [usize], bounds: &[Option<[f32; 4]>]) {
    let boxed = |k: usize| bounds.get(k).copied().flatten();
    let mut heights: Vec<f32> = zones.iter().filter_map(|k| boxed(*k).map(|b| b[3] - b[1])).collect();
    heights.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    // Three quarters of a usual height: two zones of the same row are nearer
    // than that, and two rows further apart.
    let step = (heights.get(heights.len() / 2).copied().unwrap_or(24.0) * 0.75).max(1.0);

    zones.sort_by(|a, b| {
        let (ax, ay) = boxed(*a).map_or((0.0, 0.0), centre);
        let (bx, by) = boxed(*b).map_or((0.0, 0.0), centre);
        ay.partial_cmp(&by).unwrap_or(std::cmp::Ordering::Equal).then(ax.partial_cmp(&bx).unwrap_or(std::cmp::Ordering::Equal))
    });

    let mut rows: Vec<Vec<usize>> = Vec::new();
    for &k in zones.iter() {
        let y = boxed(k).map_or(0.0, |b| centre(b).1);
        let new_row = match rows.last() {
            Some(row) => {
                let first = boxed(row[0]).map_or(0.0, |b| centre(b).1);
                (y - first).abs() > step
            }
            None => true,
        };
        if new_row {
            rows.push(vec![k]);
        } else if let Some(row) = rows.last_mut() {
            row.push(k);
        }
    }
    let mut flat: Vec<usize> = Vec::with_capacity(zones.len());
    for mut row in rows {
        row.sort_by(|a, b| {
            let (ax, ay) = boxed(*a).map_or((0.0, 0.0), centre);
            let (bx, by) = boxed(*b).map_or((0.0, 0.0), centre);
            ax.partial_cmp(&bx).unwrap_or(std::cmp::Ordering::Equal).then(ay.partial_cmp(&by).unwrap_or(std::cmp::Ordering::Equal))
        });
        flat.extend(row);
    }
    zones.copy_from_slice(&flat);
}

/// One chord per zone, all of the same length.
///
/// One letter while they fit, two when they do not, three when two are not
/// enough, and so on — and then every one of them is that length, never a mix.
/// That is what makes typing a first letter mean something: it narrows the
/// panel instead of firing the first row. A mix would have a single letter
/// already complete a chord, and a person could not tell from the badge
/// whether they were done.
///
/// No chord repeats a letter back to back (`aa`, `ss`): a key held down
/// repeats itself, and that repeat would fire a chord nobody asked for. Two
/// different letters apart are fine (`aba`), so the room grows
/// `k`, `k·(k-1)`, `k·(k-1)²` … which is 9, 72, 576, 4608 for the home row.
fn assign(keys: &[char], n: usize) -> Vec<String> {
    if n == 0 || keys.is_empty() {
        return Vec::new();
    }
    let k = keys.len();
    debug_assert!(k >= 2, "`keys:` needs at least two letters to walk with");
    let k_alt = k.saturating_sub(1).max(1);
    let mut len = 1usize;
    let mut room = k;
    while room < n {
        let next = room.saturating_mul(k_alt);
        // Two letters and no repeats back to back leaves no room to grow
        // (`ab`, `ba`, and nothing else): asking for more is not a reason to
        // spin. It offers what it has, and the caller says it ran short.
        if next <= room {
            break;
        }
        room = next;
        len += 1;
    }
    let mut out: Vec<String> = Vec::with_capacity(n);
    let mut buf = String::with_capacity(len);
    walk(keys, len, None, &mut buf, &mut out, n);
    out
}

fn walk(keys: &[char], len: usize, prev: Option<usize>, buf: &mut String, out: &mut Vec<String>, n: usize) {
    if out.len() == n {
        return;
    }
    if buf.chars().count() == len {
        out.push(buf.clone());
        return;
    }
    for (i, c) in keys.iter().enumerate() {
        if prev == Some(i) {
            continue;
        }
        buf.push(*c);
        walk(keys, len, Some(i), buf, out, n);
        buf.pop();
        if out.len() == n {
            return;
        }
    }
}

/// Only what there is room to show: a chord nobody can see is a trap.
///
/// Room is the model's rows, and the scene says how many it wants with `max:`.
/// Past it, the extra zones are left out on purpose — and said out loud, so a
/// panel that outgrew its `max` is not a silent cap.
fn room_for(zones: &mut Vec<usize>, limit: usize) -> usize {
    let limit = limit.max(1);
    if zones.len() > limit {
        eprintln!("hints · {} zones, room for {limit}: write a bigger `max:` in the element", zones.len());
        zones.truncate(limit);
    }
    zones.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    #[test]
    fn a_zone_the_clip_leaves_out_is_not_in_sight() {
        // A page scrolled: its section is alive but outside the `clip` of the page.
        let cut = vec![None, Some([0.0, 100.0, 400.0, 500.0])];
        assert!(in_sight(&cut, 0, [10.0, 20.0, 90.0, 80.0]), "with no clip, it is all in sight");
        assert!(in_sight(&cut, 1, [10.0, 120.0, 90.0, 180.0]), "inside the clip");
        assert!(!in_sight(&cut, 1, [10.0, 20.0, 90.0, 80.0]), "above it: out of sight");
        assert!(!in_sight(&cut, 1, [10.0, 600.0, 90.0, 660.0]), "below it: out of sight");
        assert!(in_sight(&cut, 7, [10.0, 20.0, 90.0, 80.0]), "no instruction, nothing clips");
    }

    #[test]
    fn a_copy_with_nothing_to_offer_does_not_end_the_one_that_has_something() {
        // pleamar#178: two copies (a `screens: each` surface), tried in turn by the render. The
        // first has a zone, the second none (its monitor shows nothing there).
        let dir = std::env::temp_dir().join(format!("pleamar-hint-178-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("copies.plm");
        std::fs::write(
            &path,
            "scene Copies {\n    surface { size: 400, 200 }\n    group {\n        zone box a { from: 0, 0; size: 50, 50; cursor: pointer; label: \"A\" }\n        box { from: 0, 0; size: 50, 50; color: #ffffff }\n        hints one { max: 8 }\n    }\n    group {\n        zone box b { from: 100, 0; size: 50, 50; cursor: pointer; label: \"B\" }\n        box { from: 100, 0; size: 50, 50; color: #ffffff }\n        hints two { max: 8 }\n    }\n}\n",
        )
        .unwrap();
        let (scene, _) = crate::language::read_file(path.to_str().unwrap()).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((scene.hints.len(), scene.zones.len()), (2, 2));
        let bounds = vec![Some([0.0, 0.0, 50.0, 50.0]), Some([100.0, 0.0, 150.0, 50.0])];
        let cut = vec![None; scene.instrs.len()];
        let shown = [[0.0, 0.0, 400.0, 200.0]];
        let only_a = [true, false];
        let mut w = Walking::default();
        assert_eq!(w.start(&scene, 0, &only_a, &bounds, &cut, &shown, 8), 1);
        assert_eq!(w.start(&scene, 1, &only_a, &bounds, &cut, &shown, 8), 0, "the second copy offers nothing");
        assert!(w.on() && w.current() == Some(0), "and the first one is still walked");
        assert_eq!(w.take_stopped(), None, "with nothing of it to take down");
        // The element that is walked, with its own zones gone, does end.
        assert_eq!(w.start(&scene, 0, &[false, false], &bounds, &cut, &shown, 8), 0);
        assert!(!w.on());
        assert_eq!(w.take_stopped(), Some(0));
    }

    #[test]
    fn a_zone_counts_for_the_group_it_is_written_in_whatever_is_painted_next() {
        // pleamar#181: a zone paints nothing and stands at the place of the instruction after
        // it. `late` ends the group (nothing of it painted after), so it stood just past the
        // group and was not offered; `before`, written just before the group, stood at its
        // first place and was. `after` is the parent's too.
        let dir = std::env::temp_dir().join(format!("pleamar-hint-181-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let read = |name: &str, except: &str| {
            let path = dir.join(name);
            std::fs::write(
                &path,
                format!("scene Edges {{\n    surface {{ size: 400, 200 }}\n    zone box before {{ from: 200, 0; size: 50, 50; cursor: pointer; label: \"Before\" }}\n    group {{\n        box {{ from: 0, 0; size: 50, 50; color: #ffffff }}\n        zone box early {{ from: 0, 0; size: 50, 50; cursor: pointer; label: \"Early\" }}\n        box {{ from: 0, 60; size: 50, 50; color: #ffffff }}\n        zone box late {{ from: 0, 60; size: 50, 50; cursor: pointer; label: \"Late\" }}\n        hints walk {{ max: 8{except} }}\n    }}\n    zone box after {{ from: 300, 0; size: 50, 50; cursor: pointer; label: \"After\" }}\n    box {{ from: 300, 0; size: 50, 50; color: #ffffff }}\n}}\n"),
            )
            .unwrap();
            crate::language::read_file(path.to_str().unwrap())
        };
        let scene = read("edges.plm", "").map(|(s, _)| s).unwrap_or_else(|e| panic!("it reads: {e:?}"));
        // `except:` names the last zone of the group: it is the group's, so it is no slip.
        let excepted = read("except.plm", "; except: late");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(excepted.is_ok(), "`except: late` names a zone of the group: {:?}", excepted.err());
        let names: Vec<&str> = scene.zones.iter().map(|z| z.id).collect();
        let n = names.len();
        let bounds: Vec<Option<[f32; 4]>> = scene.zones.iter().map(|z| Some(match z.id {
            "before" => [200.0, 0.0, 250.0, 50.0],
            "early" => [0.0, 0.0, 50.0, 50.0],
            "late" => [0.0, 60.0, 50.0, 110.0],
            _ => [300.0, 0.0, 350.0, 50.0],
        })).collect();
        let cut = vec![None; scene.instrs.len()];
        let mut w = Walking::default();
        assert_eq!(w.start(&scene, 0, &vec![true; n], &bounds, &cut, &[[0.0, 0.0, 400.0, 200.0]], 8), 2, "{names:?}");
        let mut offered: Vec<&str> = w.zones.iter().map(|k| names[*k]).collect();
        offered.sort_unstable();
        assert_eq!(offered, ["early", "late"], "the group's own two, and nothing of its parent's");
    }

    #[test]
    fn a_scene_read_again_with_fewer_hints_is_not_walked_and_leaves_nothing_to_unpublish() {
        // The walking was on element 1 of a scene with two; the scene read again has none.
        let mut w = Walking { hint: Some(1), zones: vec![3], chords: vec!["a".into()], ..Walking::default() };
        let fresh = Scene::default();
        assert_eq!(w.start(&fresh, 1, &[], &[], &[], &[], 8), 0, "no element 1 to walk: no panic, nothing");
        assert!(!w.on());
        assert_eq!(w.take_stopped(), None, "nothing of the new scene is taken down by that number");
        // And `forget`, which the render calls on every scene it receives, ends it the same way.
        let mut w = Walking { hint: Some(0), ..Walking::default() };
        w.forget();
        assert!(!w.on() && w.take_stopped().is_none());
    }

    #[test]
    fn the_keyboard_borrowed_is_given_back_once_however_the_walking_ends() {
        let scene = Scene::default();
        let none = crate::scene::Mods::default();
        let on = || Walking { hint: Some(0), zones: vec![0], chords: vec!["a".into(), "s".into()], ids: vec!["x"], ..Walking::default() };
        // Escape.
        let mut w = on();
        w.lend();
        assert!(!w.give_back(), "not while it is on");
        assert!(matches!(w.answer(&scene, "Escape", None, none), Answer::Cancel));
        assert!(w.give_back(), "Escape gives it back");
        assert!(!w.give_back(), "and only once");
        // Backspace with nothing typed, a stop (emitted again, its zones gone), a scene read again.
        let mut w = on();
        w.lend();
        assert!(matches!(w.answer(&scene, "BackSpace", None, none), Answer::Cancel));
        assert!(w.give_back());
        let mut w = on();
        w.lend();
        w.stop();
        assert!(w.give_back());
        let mut w = on();
        w.lend();
        w.forget();
        assert!(w.give_back());
        // A walking that borrowed nothing gives nothing back (a field's loan is not its own).
        let mut w = on();
        w.stop();
        assert!(!w.give_back());
    }

    #[test]
    fn a_half_typed_chord_says_when_it_is_forgotten() {
        let scene = Scene::default();
        let none = crate::scene::Mods::default();
        let wait = std::time::Duration::from_millis(900);
        let mut w = Walking { hint: Some(0), zones: vec![0, 1], chords: vec!["as".into(), "ad".into()], ids: vec!["x", "y"], wait, ..Walking::default() };
        assert_eq!(w.deadline(), None, "nothing typed, nothing to forget");
        let before = Instant::now();
        assert!(matches!(w.answer(&scene, "a", Some("a"), none), Answer::Taken));
        let d = w.deadline().expect("a first letter waits for the second");
        assert!(d >= before + wait && d <= Instant::now() + wait);
        w.forget_prefix();
        assert_eq!(w.deadline(), None);
        // A walking that ended has nothing to forget.
        assert!(matches!(w.answer(&scene, "a", Some("a"), none), Answer::Taken));
        w.stop();
        assert_eq!(w.deadline(), None);
    }

    #[test]
    fn chords_are_one_letter_while_they_fit() {
        assert_eq!(assign(&keys("abc"), 2), vec!["a", "b"]);
        assert_eq!(assign(&keys("abc"), 3), vec!["a", "b", "c"]);
    }

    #[test]
    fn past_the_letters_all_of_them_are_two_never_a_mix() {
        let k = keys("abc");
        assert_eq!(assign(&k, 4), vec!["ab", "ac", "ba", "bc"]);
        // Not one of them is a single letter: there would be no prefix to light.
        assert!(assign(&k, 6).iter().all(|c| c.len() == 2));
        assert_eq!(assign(&k, 6).len(), 6);
    }

    #[test]
    fn past_the_pairs_they_are_three_never_a_mix() {
        let k = keys("abc");
        // Six pairs fit six; the seventh needs a third letter, and then all are three.
        assert!(assign(&k, 7).iter().all(|c| c.len() == 3));
        assert_eq!(assign(&k, 7).len(), 7);
    }

    #[test]
    fn no_chord_repeats_a_letter_back_to_back() {
        // A held key repeats itself; `aa` would fire a chord nobody asked for.
        for n in [3, 7, 50, 200] {
            for c in assign(&keys("ab"), n) {
                assert!(!c.contains("aa") && !c.contains("bb"), "{c}");
            }
        }
    }

    #[test]
    fn the_home_row_holds_seventy_two_pairs_and_hundreds_of_triples() {
        let k = keys("asdfghjkl");
        assert_eq!(assign(&k, 9).len(), 9);
        assert_eq!(assign(&k, 72).len(), 72);
        assert!(assign(&k, 72).iter().all(|c| c.len() == 2));
        // 75 is Settings: one past the pairs, so every chord grows to three.
        assert!(assign(&k, 75).iter().all(|c| c.len() == 3));
        assert_eq!(assign(&k, 75).len(), 75);
        // And the room keeps growing.
        assert_eq!(assign(&k, 500).len(), 500);
        assert!(assign(&k, 500).iter().all(|c| c.len() == 3));
        assert!(assign(&k, 600).iter().all(|c| c.len() == 4));
    }

    #[test]
    fn every_chord_is_unique() {
        let k = keys("asdfghjkl");
        for n in [9, 72, 100, 300] {
            let all = assign(&k, n);
            let mut seen = std::collections::HashSet::new();
            for c in &all {
                assert!(seen.insert(c.clone()), "repeat: {c}");
            }
        }
    }

    #[test]
    fn a_panel_of_sixteen_gets_the_chords_we_saw_live() {
        // One past the nine letters, so all of them are two: this is the
        // launcher as it ran, `as ad af ag ah aj ak al sa sd …`.
        let all = assign(&keys("asdfghjkl"), 16);
        assert_eq!(all[0], "as");
        assert_eq!(all[1], "ad");
        assert_eq!(all[8], "sa");
        assert!(all.iter().all(|c| c.len() == 2));
        assert_eq!(all.len(), 16);
    }
}
