# Design: a `for`'s rows read once and stamped

**State: built** (`perf-for-template`, on exp.64), compile side only. From ola's chat: `for m in said key m.id` over `model said max 160`, each row carrying cards, pieces and faces, read its body 160 times — 1.1 million instructions, most of reading the scene.

## 1. What is done

Two things, each giving the same compiled scene as before (section 4):

1. **Expression nodes are shared** (`scene::Kid`). A tree's node holds a count of its holders: cloning a `Kid` counts one more instead of copying the tree. And while a scene is read (`scene::share_trees`, held by `compile`), a node made the same as one already there —the same kind, the same children, the same numbers— *is* that one (hash-consing, by a thread-local table that owns nothing: a node gone takes itself out). A node never changes once made, so this is not seen: it prints, evaluates and compares as the tree it is. The count is 8 bytes the allocator gave anyway (40 asked, 48 taken, as for the 32 of a box).
2. **Rows stamped** (`language/stamp.rs`). Each child of a stack's row (a `for` straight in a `column`/`row`) is read for real while it learns, with everything it writes noted; the reading of row *k−1*, carried to row *k*, is compared with row *k* read. If they are the same, the rest of the rows are that reading carried to theirs, without reading them.

## 2. Carrying a row to another

What changes from one row to the next is only:

- **its record and its mark**, in names: `said.5.text` → `said.6.text`, `bub#m5` → `bub#m6` (a row's own lists too: `said.5.pics.2` → `said.6.pics.2`);
- **the numbers the copies counter gave while it was read**: `·placed1234`, `#Chip77`. Each one is noted where it is made (`Compiler::counted`), so only those are shifted, never a number written in the scene;
- **where each list was when it started**: what it made (properties, facts, texts, images, instructions, behaviours, `z:` blocks, zone candidates, rules) is shifted to where the list is now;
- what it reads from before it (the record's facts, the row's earlier properties) is found **by its name carried** — through the compiler's own maps first, as a name may be in the scene's list twice.

Expressions are rebuilt only where something in them changes: a node that carries to itself reads nothing of the row, and is not walked again for the next rows.

What a row writes is noted so that it can be put in again:

- the scene's lists, by where they were;
- the compiler's maps through `JMap`/`JSet`, which note each key written (a write with a key that is not a name stops stamping);
- the row's own scope, by what changed in it (a write to any scope outside the row stops it);
- the big `let`s computed once (`let_props`), the scrolls, the zone springs, and what the compiler is left with (`last_size`, the last colour's alpha, the place last read).

## 3. When rows are read as always

- A row without `key` whose `index` is read while drawing, or a component reading the `index` of the record it was given: `index` is a number there, and `show: r.index < 3` folds differently in each row. (Rules read it at the end, in each row's scope: that is carried.)
- A row whose child does what carrying does not know: an error, a page, a hint, a popup or surface, a write to something made before it (a model's `key`, an early `.scroll`'s spring), a window or terminal, a scope outside its row, a map keyed by something not a name.
- Children of rows inside a row being learned from: learning them cost more than it saved (they are read only in the rows learned from).
- A window the layout works out (`for` with `view:`, no `key`): never stamped.
- The first row may do what the others do not (a text seen for the first time): one such row is read and the next ones learned from; a second, and the rows are read as always.

`PLEAMAR_STAMP=0` reads every row. `PLEAMAR_STAMP_LOG=1` says, per child of a row, whether it was carried and why not, and the time each part took.

## 4. Checking it is the same

`examples/scene-fingerprint.rs` prints a hash of everything the compiler makes of a scene (`{:?}` of each of its lists; `--no-hash` only reads them, to time it; `FINGERPRINT_KINDS=1` counts instructions by kind). The same before and after, for:

- the 425 scenes of `tests/` and `examples/`, and the 50 of the docs that `run-tests.sh` checks;
- three made for this: `tests/stamp-chat.plm` (keyed, a list per record, a measured named column, springs, a spin, a rule on change, a `let`, `show:`, zones pressed with the index, a component given the record, a text child, an included part, `z:`, `between`), `tests/stamp-grid.plm` (no `key`, a `wrap` grid, rules reading `index`), `tests/stamp-index.plm` (rows that must be read);
- ola's scene with `said max` 1, 20, 40 and 160.

A unit test (`stamp::tests::stamped_rows_are_the_rows_read`) compiles lists with stamping on and off and compares everything.

## 5. Measured (ola's scene, `said max 160`, this machine, lightly loaded)

| | exp.64 | this branch |
| --- | --- | --- |
| `--check`: pass 2 (drawing) | 4 343 ms | 1 970 ms |
| `--check`: wall · CPU | 4.88 s · 5.1 s | 2.47 s · 2.6 s |
| `--check`: peak RSS | 1 126 MB | 952 MB |
| heap once read (`scene-memory`) | 862.7 MB | 706.5 MB |
| expression nodes | 4.86 M × 32 B (148 MB) | 0.66 M × 40 B (25 MB) |

With `said max 40` (CPU of reading, `scene-memory`): 1.46 → 0.87 s; a row 30 → ~12 ms.

## 6. What is left

- **The instructions themselves** are now most of the heap: 1.1 M × 432 B ≈ 475 MB of ola's 706. `Instr` is as big as its biggest kind (`Fill`, then `Field`, `Image`, `Shader`); most are `Solid` (37 %), `Transform`/`Opacity` and their closings (35 %), `Text` (11 %). Boxing those four kinds' payloads makes it `Solid`'s size (~312 B, −120 B each, ~130 MB on ola); boxing `Solid`'s colour too, ~232 B (~175 MB net). It touches every `match` on those kinds in `gpu.rs`, `render.rs` and `agent.rs`.
- **Rows that are not there** still have their instructions. Building a row's instructions only when the model's `count` reaches it needs the render to take instructions in (or keep a row's apart, as `design-deferred-include.md` §7 says for pages); a template carried at run time by the same carrying (no compiler) is what this branch prepares. *Done another way:* `design-rows-made.md` (the first rows made, the scene read again with more when a list outgrows them).
- *The instructions' size is done:* a fill's paint, light and border, a solid's colour, and a field's, a picture's, a shader's and a window's big parts are boxed (`Instr` 432 → 232 bytes; ola's heap once read 706.5 → 546.5 MB with every row made).
- Carrying a row costs ~9 ms on ola (6 000 instructions, 180 zones, 200 rules' scopes); comparing the two learned readings, ~70 ms per `for`.
