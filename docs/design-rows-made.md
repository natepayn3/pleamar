# Design: a big list's rows made as it reaches them

**State: built** (branch `perf`, on exp.64 + `perf-runtime` + `perf-for-template`). From ola's chat: `for m in said key m.id` over `model said max 160`, each row ~6 600 instructions, while a chat shows forty. Every row was read and kept: memory grew with `max`, not with the list.

## 1. What it does

- A scene **read from a file** (`--scene`, `--check`, a save, `read_scene`) makes, of a `for` over a model of more than 64 records (`rows::CUT_ABOVE`), its first **48 rows** (`rows::FIRST`). The scene says which in `Scene::rows` (the model, its `count` fact, the rows made, its `max`) and where to read it again (its file).
- The render, after taking in what arrived each round, looks at those `count`s. When one goes past the rows made, the scene is **read again with more** (twice as many, or sixteen past the count, never past `max`: `rows::grown`) on a thread of its own, and sent as a saved scene is (`ToRender::Scene`, the logic's `NewScene`). Rows made are **never let go**: a list that was long once is ready to be long again, and a save reads as many as were made.
- Facts and texts are the model's, every record of them, as before: the logic, a service or `--say` write any record and see no change. Only what the `for` draws for a row (its instructions, properties, zones, rules, behaviours) waits for the list to reach it.
- `PLEAMAR_ROWS=all` makes every row (the scene as before, byte for byte: `examples/scene-fingerprint.rs` with it gives the old hash); `PLEAMAR_ROWS=N` makes N at first. `--check` says which lists were cut: `rows · made at first, more as the list grows …: said 48 of 160`.

Not cut: a `for` that starts further on (`from`) or one in a window the layout works out (`view:` with no `key`): those are already a window over their list. A list inside a record, a path's points, a model of 64 records or fewer.

## 2. Why reading again, and not putting rows in

Putting a row's instructions into the running scene would move everything after it: an instruction's place is what zones (`Zone::at`), spans, pages, `z:` blocks, the shapes' memos, the stretches kept, the readers (`Onlookers`) and the text selection hold, and a property's, zone's and rule's place is what every expression, rule and behaviour reads. Reserving places for rows not made does not save their memory, and a second list of instructions for rows (an instruction's place becoming a pair) touches every one of those at once — what `design-deferred-include.md` §7 calls the riskiest part, to be tested with films.

Reading the scene again gives every place from the compiler, as a save does, which is already how a scene changes while it runs (ola reloads when a piece is built). Only what a save already keeps has to be kept, and it is kept by name:

- properties, facts and texts by name (as a save);
- now also, for every reload: the zone dragged, held by a window's handle, last clicked, carried — by the zone's name; the field being written in (and the one parked while the keyboard is away) — by its text's name; a text selection — while the instruction at its place is the same one;
- and for a reading with more rows only (`Rows::grown`), the zones the pointer is over stay so (a hover does not go out and come in again).

A reading with more rows must not be seen. First built, each growth drew the list **empty for ~11 frames** and then let it travel from where it was (`growtest`: 30 → 60 → 100 records in a `stick: end` column). Four causes, four cures (in `render`):

1. **What the compiler names with its copies counter** (`·placed12`, `·along40`, `·visible7`: a layout's sums, its rows' places and presences) is numbered by how many rows came before it, so it was not found again by name and started at 0: every row at the top. Now, before the first frame of the new scene, what is bound is computed and the compiler's own properties are put where their follow or their list's places send them (`settle_made_now`, four passes for what reads what), and kept there for its first eight frames.
2. **The scene in place was told what it could not show**: the list's 60 records reached the scene of 48 rows a frame before the new one, and with them its count, its places and its end. Now what the logic says of a list past its rows (a `count` past them, and from then on everything of that model) is held, in its order, and goes in right after the scene with more rows (or after 10 s, if none comes).
3. **The workshop was emptied** (`atlas_stale`): every text laid out again, a frame without them. A reading with more rows has the same pictures and fonts: what is laid out stays.
4. **`stick: end` and `keep: visible` took the list for one seen for the first time**, jumped to its end, and every text in sight came a frame late. Their state is carried by their scroll's name.

Measured on `growtest` (240 frames at 60 fps): frames with the list empty 16 → 0 (besides the first two of the film, as with every row made). Frames that differ from `PLEAMAR_ROWS=all`: the reading's own frame (the count shows the old list one frame longer) and the scroll's way to the end, where the `all` run brings its new rows from where their hidden springs were (a pile at the list's end, spreading) and this one has them already in place; both end in the same frame, identical.

A plain save (the `.plm` written again) still leaves the list without its texts for one frame, as exp.64 does (the workshop is emptied: a picture may have changed on disk under the same name).

Rows that were made keep their names (`hit#m3`) and their places: only what comes after a cut `for` moves.

The cost is a reading of the scene each time a list outgrows its rows (stamped rows make it cheap: a row ~12 ms on ola), on the reload thread, while the scene in place keeps running; the rows past the old ones appear when it arrives. A list that grows a record at a time reads again at 49, 97, … (ola's chat: at most twice, 48 → 96 → 160).

## 3. When a reading cannot cut

If a scene reads with all its rows but not with the first ones (something outside the `for` names a row past them), it is read with all, and so from then on (`rows::all`): it says `rows · … all of them are made`. A reading with more rows that fails (a file half saved) says so, and the scene stays as it was.

## 4. Measured (ola's scene, `said max 160`, this machine, loaded)

| | before (`perf`, 707aafa) | instructions boxed, every row (`PLEAMAR_ROWS=all`) | and rows made as reached (default) |
| --- | --- | --- | --- |
| `size_of::<Instr>()` | 432 B | 232 B | 232 B |
| heap once read (`scene-memory`) | 706.5 MB | 546.5 MB | **176.5 MB** |
| properties · instructions | 163 010 · 1 099 527 | the same | 51 038 · 346 463 |
| rules · zones | 35 736 · 31 270 | the same | 11 912 · 10 246 |
| pass 2 (drawing) | ~1 970 ms | 2 250 ms (machine loaded) | 797 ms |

Facts (32 097) and texts (19 378) are the same in all three: they are the models'.

## 5. Checked

- `scenes::from_file::tests::a_big_list_makes_its_first_rows_and_all_of_them_when_asked`: a keyed chat in a column with zones, a loose `for` and a small model; the first rows' names are those of the full scene, facts and texts are the same, and asked for every row the scene is the full one, list by list.
- `scenes::from_file::tests::a_list_past_its_rows_brings_the_scene_again_with_more`: a `count` past the rows brings the scene again (and the logic its `NewScene`), once.
- `PLEAMAR_ROWS=all scene-fingerprint` gives the old hashes.
