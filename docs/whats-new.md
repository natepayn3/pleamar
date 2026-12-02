# What's new

The highlights of each line of releases; every release, with what changed, is in [Releases](https://github.com/k4ditano/pleamar/releases).

- **Pleamar's own pilot light, and what it will not record.** While a scene
  captures —a camera, a monitor, a microphone—, pleamar draws a small pill in
  the top right corner of each of its surfaces, after everything the scene
  draws: a red dot for a camera or a monitor, an orange one for a microphone.
  The scene cannot cover it, hide it, restyle it or fade it (an `opacity: 0`
  on everything leaves it there), it takes no input, and a scene that captures
  nothing is drawn exactly as before. `camera`, `screen` and `microphone` are
  marked ⚠ wherever what a scene or plugin asks for is shown —the line printed
  at start, `--approve`, and `--approve --json`, which also says `"sensitive":
  true` and which in `"captures"`—. And on purpose, **what the speakers play is
  never recorded**: an output's monitor (`….monitor` on Linux, WASAPI loopback
  on Windows) is not listed as an input, and `microphone.open` refuses it with
  an error that says so. Sharing the screen through the GNOME and KDE portal is
  not there yet.
- **A camera and a monitor, live.** `stream.open("cam", { camera = true })`
  and `stream.open("desk", { screen = "DP-1" })` make a live picture of the
  first camera or of a monitor, painted as any other: the newest frame only,
  decoded only while drawn. Linux speaks Video4Linux2 directly (MJPEG, NV12,
  I420, YUYV, made colour on the card) and copies a monitor with
  ext-image-copy-capture or wlr-screencopy only when it changes; Windows uses
  Media Foundation for the camera and DXGI Desktop Duplication for the screen.
  No new library on Linux; on Windows, the system's own. Each is a service the
  scene declares (`services: "camera"`, `"screen"`), shown with its permissions
  and by `--approve`; while one captures, the scene reads `camera.on` or
  `screen.on` for its pilot light, and pleamar logs when it starts and stops.
  `sys.ask("camera.devices")` and `sys.ask("screen.outputs")` list them.
- **The microphone, and sound on Windows.** With `services: "microphone"` a
  logic opens an input (`microphone.open({ device, rate, channels })`) and sends
  what it hears to a WAV in the scene's folder (`microphone.record`), to the
  input of a program it started —a speech-to-text reading 16-bit PCM—
  (`microphone.pipe(id)`), and into a level; it is told how it goes with
  `on("microphone", …)`, never sample by sample. While anything listens, the
  scene's `service microphone` says `microphone.on` for an indicator, and each
  start and stop is logged. Linux: a record stream of the sound server; Windows:
  WASAPI. And on Windows `sound.play` and `sound.tone` are heard now: the mixer
  goes out through WASAPI there. The mixer also takes a sound that arrives as it
  plays and counts what has sounded (the clock a video will keep to).
- **Language 0.15: a live picture declared, and the hosts it may come from.**
  `image cam = stream "cam", 0, 0` declares a live source, and the scene reads
  `stream.cam.width`, `.height`, `.fps`, `.live`, `.ended`, `.error` without the
  logic. `permissions { services: "stream"; hosts: "cam.local:8080" }` lets a
  source come from another machine; undeclared, only this one.
- **Live pictures: `stream:NAME`.** A picture whose frames come from another
  program —a browser's screencast, a camera through `ffmpeg`, a video a helper
  decodes— painted as they come, at 15–60 a second, without passing through
  the logic or the workshop that lays out the text: a thread per source keeps
  only the newest frame (never a queue), decodes it only while it is drawn,
  and the render puts it in a texture of its own and repaints only its box.
  `stream.open(name, { connect = "127.0.0.1:port" | spawn = {…} | file = … })`,
  and the scene draws `image v = from t, 0, 0` with the text `stream:NAME`.
  The feed is MJPEG, or a framed one with JPEG, PNG, RGBA, BGRA, I420 and NV12
  (YUV made colour on the card); pleamar answers `seen N` so a feeder can go at
  the pace of whoever looks. Linux and Windows alike, no new libraries.
- **perf: a scene left alone can go slower, and a strip moves at its own pace.**
  `input.idle` is the seconds since the person last touched the scene, read as
  a fact and never a reason for a round: `rate: 165, 30 while input.idle > 2`
  paints at the monitor's pace while it is used and at 30 while nobody touches
  it, and the first touch brings the full pace back in that very frame. And a
  `time` that the drawing reads only through `floor(time * k)` —a sticker's
  `cell: floor(time * 12)`— wakes the scene only when that changes: 12 rounds a
  second for it, not one per refresh.
- **Language 0.13 (exp2): a window drawn bigger, letters and all.**
  `surface { …; zoom: ui_zoom }` draws everything on a surface that many times
  bigger —layout, letters laid out again sharp at their size, pictures, where
  the pointer is and what it reaches—, read while it runs: change the fact and
  it lays out again in the same round, without loading the scene again. To the
  scene it measures that many times fewer pixels (`screen.width` is the window
  divided by the zoom), so a responsive layout simply gets less room, and a
  window's `min_size:` stays in the scene's pixels. Ctrl + and Ctrl − for an
  app's interface are three `on key` rules (a digit is a key now: `Ctrl+0`) and
  a fact. Below 100 % the letters are made at that size too: shrunk from 100 %,
  a thin stem —the «I» of «Italiano»— came and went with where the word was.
- **0.8.0-exp (exp2): a sheet of frames is made cell by cell.** Inline
  pictures, and `cell:` with its grid in numbers: each frame a whole number of
  real pixels, read only inside itself, so at 125 % a face from a strip no
  longer jumps up and down or shows a sliver of the next frame.
  `PLEAMAR_FILM_SCALE=1.25` films a scene as a monitor at that scale paints it.
- **0.8.0-exp (exp2): pictures among the words.** `![alt](where){…}` in a text
  —markdown or plain— is a picture the size of a letter on the line: it wraps
  with the word it touches, sits in bold and in links without becoming them,
  is selected with the words and copied as its alt. From a still, or from a
  sheet or strip of frames that plays by the clock (`{rows=48 fps=12}`), as
  `cell:` plays one, stopping with reduced motion and when it is not seen:
  an agent's face before its name in a conversation, a custom emoji. The
  language is still 0.12: what is new is what a text's words can say.
- **Language 0.12 (exp2): a window with a frame of its own does what a
  compositor's frame does.** `minimize self`, `maximize self`, `restore self`,
  `toggle maximize self` and `toggle fullscreen self` ask the compositor for the
  scene's own window; `self.maximized`, `self.fullscreen` and `self.active` say
  what it did, and `self.can_minimize`… what it can do; `on double bar` hears a
  double press, so a title bar maximizes on it. A compositor scene tells a program
  it has maximized it with `maximized:` on its `window`. Scenes from before read the same.
  Also: a part brought with `include` finds `lib:` and `import scene` as the
  scene does, and `--say … "fact x 1" "emit go"` reaches the logic in that order.
- **Language 0.11 (exp2): installed libraries.** `import "lib:tide/tokens"
  version "1.2"` brings a library installed once for several programs, looked
  for with `--lib`, `PLEAMAR_LIB_PATH`, a `lib/` next to the scene and
  `~/.local/share/pleamar/lib`; each library says its name, version and language
  in a `pleamar-lib` manifest, `--check` says which copy was used, and
  `pleamar lib vendor` copies them next to a program that carries its interface.
- **0.8 (experimental, on the `exp2` branch)**: several scenes in one process
  that talk to each other, checked at both ends (`import scene`, `uses scene`,
  events that say what they carry); text as people and agents write it
  (markdown with tables, links, pictures and code blocks, fields of several
  lines with undo, an input method, mentions and paste); lists with identity
  and windows that draw their own frame, popups out of popups, `pleamar:ui`'s
  menus and tables; colours with their transparency; a real blur and a finer
  glass; it runs on more graphics cards and says why when one cannot; and
  `--film` to see a scene without a screen. Try it with
  `git clone -b exp2 https://github.com/k4ditano/pleamar`.
- **0.6 — what the language would not let you write**: a quote inside a text
  (`\"`), a block that opens on the line after its header, and a colour chosen
  with `pick` or `if` inside a `let`.
- **0.5 — a round costs what changed**: a big scene only works out again what
  changed in it (a pleamar-wm round went from 1.2 ms to 0.4 ms), edges are
  sharper and blended as light would blend them, layouts can hold a chat
  (`stick: end`, `place:`, `tight:`), `motion.reduced` and `color.scheme` come
  from the desktop, and a scene paints on the same card the compositor paints with.
- **0.5.1 – 0.5.3**: the mouse's side buttons reach a scene, and apps and icons
  installed while a shell runs show up without restarting it.

Every release, with what changed: [Releases].


[Releases]: https://github.com/k4ditano/pleamar/releases
