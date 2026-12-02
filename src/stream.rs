//! Live picture sources (`stream:NAME`): a picture whose frames come from outside —a program's
//! output, a local socket, a file of frames, the logic— and are painted as they come, without
//! passing through the logic or the workshop.
//!
//! Each source has two threads of its own. One reads: it takes each message whole and keeps only
//! the newest one (a mailbox of one: a frame that arrives before the last was painted replaces it,
//! undecoded). The other decodes: only the newest, only while the source is drawn somewhere (the
//! first frame always, to know its size), into the pixels the card takes as they are —RGBA, BGRA,
//! or the planes of YUV, which the card turns into colour—, and wakes the render once (a flag:
//! no second call until the render has taken the first). The render puts it into the source's own
//! texture, made again only when the size or the kind changes, and paints the boxes it is drawn
//! in. No atlas, no scaling on the CPU: the card filters it to whatever size it is drawn. With no
//! frames coming, nothing runs.
//!
//! What a source is fed, on its connection (docs/10-luau-logic.md, *Live pictures*):
//!
//! - **MJPEG**: JPEG files one after the other, as `ffmpeg -f mjpeg -` writes them. Told by its
//!   first two bytes, `FF D8`.
//! - **Framed**: `PLMS` once, then messages of a 21-byte header and their data:
//!   `[u32 data length][u8 kind][u32 width][u32 height][u64 timestamp µs][data]`, little-endian.
//!   Kinds: `J` a JPEG, `P` a PNG (or any picture file pleamar reads), `R` RGBA and `B` BGRA (rows
//!   packed, width × 4 bytes each), `I` I420 and `N` NV12 (planes packed: the light, width ×
//!   height, then the colour at half the size each way, rounded up), `E` the end.
//!
//! What pleamar answers on the same connection, if the feeder reads: `seen N\n` when the N-th
//! message (from 1) has been painted, so a feeder can go at the pace of whoever looks.

use crate::platform::SysValue;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Where the sources' textures are numbered, among the pictures of their own (`AtlasSlot::page`):
/// far above the workshop's, which count from 1, and still a whole number a float holds exactly
/// (the element carries it as one).
pub const PAGE_BASE: u32 = 0x00F0_0000;
/// The most a message may bring, and the widest or tallest a frame may be.
pub const MOST_BYTES: usize = 64 << 20;
pub const MOST_SIDE: u32 = 8192;
/// What a framed connection starts with.
pub const MAGIC: &[u8; 4] = b"PLMS";
pub const HEADER: usize = 21;

/// What a message brings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Jpeg,
    /// A PNG, or any picture file `image` reads.
    Picture,
    Rgba,
    Bgra,
    I420,
    Nv12,
    End,
}

impl Kind {
    pub fn from_byte(b: u8) -> Option<Kind> {
        Some(match b {
            b'J' => Kind::Jpeg,
            b'P' => Kind::Picture,
            b'R' => Kind::Rgba,
            b'B' => Kind::Bgra,
            b'I' => Kind::I420,
            b'N' => Kind::Nv12,
            b'E' => Kind::End,
            _ => return None,
        })
    }
}

/// One message as it came: undecoded.
#[derive(Debug)]
pub struct Message {
    pub kind: Kind,
    pub width: u32,
    pub height: u32,
    /// When the feeder made it: read and kept for a clock to come (a video's), not used yet.
    #[allow(dead_code)]
    pub micros: u64,
    pub data: Vec<u8>,
}

/// The bytes a YUV frame of that size takes: the light, and the two halves of colour.
pub fn yuv_len(w: u32, h: u32) -> usize {
    let (cw, ch) = (w.div_ceil(2) as usize, h.div_ceil(2) as usize);
    w as usize * h as usize + 2 * cw * ch
}

/// Where the first JPEG of `buf` ends (past its `FF D9`), if it is all there: the segments are
/// walked by their lengths (a thumbnail inside an APP1 is skipped whole) and the coded data is
/// read up to the next marker that is not a stuffed `FF 00` nor a restart, as many scans as it has.
/// `Err` if it is not a JPEG at all.
pub fn jpeg_end(buf: &[u8]) -> Result<Option<usize>, String> {
    if buf.len() < 2 {
        return Ok(None);
    }
    if buf[0] != 0xFF || buf[1] != 0xD8 {
        return Err("a JPEG starts with FF D8".into());
    }
    let mut i = 2;
    loop {
        // Any number of FF may stand before a marker.
        while buf.get(i) == Some(&0xFF) && buf.get(i + 1) == Some(&0xFF) {
            i += 1;
        }
        let (Some(&ff), Some(&marker)) = (buf.get(i), buf.get(i + 1)) else { return Ok(None) };
        if ff != 0xFF {
            return Err(format!("a JPEG's marker was expected at byte {i}"));
        }
        i += 2;
        match marker {
            0xD9 => return Ok(Some(i)),
            0x01 | 0xD0..=0xD7 => continue,
            _ => {}
        }
        let Some(len) = buf.get(i..i + 2).map(|b| u16::from_be_bytes([b[0], b[1]]) as usize) else { return Ok(None) };
        if len < 2 {
            return Err("a JPEG segment shorter than its own length".into());
        }
        i += len;
        if i > buf.len() {
            return Ok(None);
        }
        if marker == 0xDA {
            // The coded data, up to the next real marker.
            loop {
                let Some(at) = buf[i..].iter().position(|&b| b == 0xFF) else { return Ok(None) };
                i += at;
                match buf.get(i + 1) {
                    None => return Ok(None),
                    Some(0x00) | Some(0xD0..=0xD7) => i += 2,
                    Some(0xFF) => i += 1,
                    Some(_) => break,
                }
            }
        }
    }
}

/// Reads the messages of a connection, one at a time: MJPEG or framed, told by how it starts.
pub struct Reader<R: Read> {
    from: R,
    /// What has been read and not yet handed over.
    buf: Vec<u8>,
    mode: Option<Mode>,
    /// The coded data scanned so far in the JPEG being read, so a big one is not scanned again
    /// from its start each time a little more arrives. (Only from where a scan could restart.)
    ended: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Mjpeg,
    Framed,
}

impl<R: Read> Reader<R> {
    pub fn new(from: R) -> Self {
        Reader { from, buf: Vec::new(), mode: None, ended: false }
    }

    /// More bytes, at least one: false at the end of the connection.
    fn fill(&mut self) -> std::io::Result<bool> {
        let at = self.buf.len();
        let want = (at + (256 << 10)).min(MOST_BYTES + HEADER + 1);
        if want <= at {
            return Err(std::io::Error::other(format!("a message of more than {} MB", MOST_BYTES >> 20)));
        }
        self.buf.resize(want, 0);
        loop {
            match self.from.read(&mut self.buf[at..]) {
                Ok(n) => {
                    self.buf.truncate(at + n);
                    return Ok(n > 0);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    self.buf.truncate(at);
                    return Err(e);
                }
            }
        }
    }

    /// The next message; `None` at a clean end (between messages, or an `E`).
    pub fn next(&mut self) -> Result<Option<Message>, String> {
        if self.ended {
            return Ok(None);
        }
        loop {
            if self.mode.is_none() && self.buf.len() >= 2 {
                if self.buf.starts_with(&[0xFF, 0xD8]) {
                    self.mode = Some(Mode::Mjpeg);
                } else if self.buf.len() >= 4 {
                    if &self.buf[..4] != MAGIC {
                        return Err("the feed is neither MJPEG (FF D8…) nor framed (PLMS…)".into());
                    }
                    self.buf.drain(..4);
                    self.mode = Some(Mode::Framed);
                }
            }
            match self.mode {
                Some(Mode::Mjpeg) => {
                    // Whatever is between two JPEGs (a newline some feeders write) is skipped.
                    if let Some(start) = self.buf.windows(2).position(|w| w == [0xFF, 0xD8]) {
                        if start > 0 {
                            self.buf.drain(..start);
                        }
                        if let Some(end) = jpeg_end(&self.buf)? {
                            let data: Vec<u8> = self.buf.drain(..end).collect();
                            return Ok(Some(Message { kind: Kind::Jpeg, width: 0, height: 0, micros: 0, data }));
                        }
                    } else if self.buf.len() > 1 {
                        let keep = self.buf.len() - 1;
                        self.buf.drain(..keep);
                    }
                }
                Some(Mode::Framed) if self.buf.len() >= HEADER => {
                    let h = &self.buf[..HEADER];
                    let len = u32::from_le_bytes([h[0], h[1], h[2], h[3]]) as usize;
                    let kind = Kind::from_byte(h[4]).ok_or_else(|| format!("unknown kind of message '{}' (J, P, R, B, I, N or E)", h[4].escape_ascii()))?;
                    let width = u32::from_le_bytes([h[5], h[6], h[7], h[8]]);
                    let height = u32::from_le_bytes([h[9], h[10], h[11], h[12]]);
                    let micros = u64::from_le_bytes([h[13], h[14], h[15], h[16], h[17], h[18], h[19], h[20]]);
                    if len > MOST_BYTES {
                        return Err(format!("a message of {len} bytes: at most {} MB", MOST_BYTES >> 20));
                    }
                    if self.buf.len() >= HEADER + len {
                        let mut data: Vec<u8> = self.buf.drain(..HEADER + len).collect();
                        data.drain(..HEADER);
                        if kind == Kind::End {
                            self.ended = true;
                            return Ok(None);
                        }
                        return Ok(Some(Message { kind, width, height, micros, data }));
                    }
                }
                _ => {}
            }
            match self.fill() {
                Ok(true) => {}
                Ok(false) if self.buf.iter().all(|b| b.is_ascii_whitespace()) => return Ok(None),
                Ok(false) => return Err("the feed ended in the middle of a message".into()),
                Err(e) => return Err(e.to_string()),
            }
        }
    }
}

/// A frame ready for the card: its pixels as the card takes them.
pub struct Frame {
    /// Which message it was (from 1): what `seen` answers.
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    pub pixels: Pixels,
}

pub enum Pixels {
    Rgba(Vec<u8>),
    Bgra(Vec<u8>),
    /// The planes one after the other, and how to turn them into colour.
    I420(Vec<u8>, Colour),
    Nv12(Vec<u8>, Colour),
}

impl Pixels {
    pub fn bytes(&self) -> &[u8] {
        match self {
            Pixels::Rgba(b) | Pixels::Bgra(b) | Pixels::I420(b, _) | Pixels::Nv12(b, _) => b,
        }
    }
    fn into_bytes(self) -> Vec<u8> {
        match self {
            Pixels::Rgba(b) | Pixels::Bgra(b) | Pixels::I420(b, _) | Pixels::Nv12(b, _) => b,
        }
    }
}

/// How YUV is turned into colour: BT.709 (HD) or BT.601, and whether the light goes from 16 to 235
/// (limited, what video almost always is) or the whole byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colour {
    pub hd: bool,
    pub full: bool,
}

impl Colour {
    /// As video usually is, when the feeder does not say: BT.709 from 720 rows up, limited.
    pub fn guess(h: u32) -> Colour {
        Colour { hd: h >= 720, full: false }
    }
}

/// A message made into a frame; `spare` is a buffer to decode into, if one came back.
pub fn decode(m: Message, seq: u64, colour: Option<Colour>, spare: Option<Vec<u8>>) -> Result<Frame, String> {
    let (w, h) = (m.width, m.height);
    let raw = |per: usize| -> Result<(), String> {
        if w == 0 || h == 0 || w > MOST_SIDE || h > MOST_SIDE {
            return Err(format!("a raw frame of {w}×{h}: its size has to be said, at most {MOST_SIDE} a side"));
        }
        let want = if per == 0 { yuv_len(w, h) } else { w as usize * h as usize * per };
        if m.data.len() != want {
            return Err(format!("a {w}×{h} frame of {} bytes: it takes {want}", m.data.len()));
        }
        Ok(())
    };
    let pixels = match m.kind {
        Kind::Rgba => {
            raw(4)?;
            Pixels::Rgba(m.data)
        }
        Kind::Bgra => {
            raw(4)?;
            Pixels::Bgra(m.data)
        }
        Kind::I420 => {
            raw(0)?;
            Pixels::I420(m.data, colour.unwrap_or_else(|| Colour::guess(h)))
        }
        Kind::Nv12 => {
            raw(0)?;
            Pixels::Nv12(m.data, colour.unwrap_or_else(|| Colour::guess(h)))
        }
        Kind::Jpeg => return decode_jpeg(&m.data, seq, spare),
        Kind::Picture => {
            let img = crate::picture::decode(&m.data).map_err(|e| format!("a picture that cannot be read: {e}"))?.to_rgba8();
            let (w, h) = img.dimensions();
            if w > MOST_SIDE || h > MOST_SIDE {
                return Err(format!("a picture of {w}×{h}: at most {MOST_SIDE} a side"));
            }
            return Ok(Frame { seq, width: w, height: h, pixels: Pixels::Rgba(img.into_raw()) });
        }
        Kind::End => return Err("the end is not a frame".into()),
    };
    Ok(Frame { seq, width: w, height: h, pixels })
}

/// A JPEG straight to RGBA, with zune-jpeg (the decoder `image` uses, without the copy from RGB
/// to RGBA after it); the ones it reads wrong, and any it fails on, through `crate::picture`.
fn decode_jpeg(data: &[u8], seq: u64, spare: Option<Vec<u8>>) -> Result<Frame, String> {
    if !crate::picture::scans_one_colour_at_a_time(data) {
        use zune_jpeg::zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
        let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA).set_max_width(MOST_SIDE as usize).set_max_height(MOST_SIDE as usize);
        let mut d = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(data), options);
        if d.decode_headers().is_ok() {
            if let (Some((w, h)), Some(size)) = (d.dimensions(), d.output_buffer_size()) {
                let mut out = spare.unwrap_or_default();
                out.resize(size, 0);
                if d.decode_into(&mut out).is_ok() && size == w * h * 4 {
                    return Ok(Frame { seq, width: w as u32, height: h as u32, pixels: Pixels::Rgba(out) });
                }
            }
        }
    }
    let img = crate::picture::decode(data).map_err(|e| format!("a JPEG that cannot be read: {e}"))?.to_rgba8();
    let (w, h) = img.dimensions();
    if w > MOST_SIDE || h > MOST_SIDE {
        return Err(format!("a JPEG of {w}×{h}: at most {MOST_SIDE} a side"));
    }
    Ok(Frame { seq, width: w, height: h, pixels: Pixels::Rgba(img.into_raw()) })
}

// ── the sources ─────────────────────────────────────────────────

/// How a source is in its life, as the logic hears it.
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Opening,
    Live,
    Ended,
    Error(String),
}

impl Status {
    fn word(&self) -> &'static str {
        match self {
            Status::Opening => "opening",
            Status::Live => "live",
            Status::Ended => "ended",
            Status::Error(_) => "error",
        }
    }
}

/// Where a source's frames come from.
pub enum Feed {
    /// A connection: what it reads, where the `seen` answers go (if anywhere), and how it is cut
    /// (a socket shut, a program killed) so the reading ends.
    Connection { read: Box<dyn Read + Send>, answer: Option<Box<dyn Write + Send>>, cut: Option<Box<dyn FnOnce() + Send>> },
    /// A connection still to be made, on the source's own thread (a feeder that is still
    /// starting is waited for there, never by the logic): what it makes is a `Connection`.
    Dial(Box<dyn FnOnce() -> Result<Feed, String> + Send>),
    /// A file of frames (MJPEG or framed), played at that many frames a second; looping or not.
    File { data: Vec<u8>, fps: f32, looping: bool },
    /// Only what the logic pushes (`stream.push`).
    Pushed,
    /// Frames made in this process by a producer —a camera, a monitor (`capture`)—, on a thread of
    /// the source's own: it hands each to the `Producer` until that says the source is closed,
    /// and returns when its frames end (`Ok`) or fail (`Err`, said as the source's error).
    /// `capture` is what it captures, `"camera"` or `"screen"`: while it does, the scene reads
    /// `camera.on` / `screen.on` (`Taken::capturing`), and a line is logged when it starts and stops.
    Produce { capture: &'static str, run: Box<dyn FnOnce(&Producer) -> Result<(), String> + Send> },
}

/// What a producer (`Feed::Produce`) hands its frames to.
pub struct Producer {
    source: Arc<Source>,
}

impl Producer {
    /// A frame made: it replaces the one waiting, as any source's. False once the source is closed:
    /// the producer stops then, and lets its device go.
    pub fn send(&self, kind: Kind, width: u32, height: u32, data: Vec<u8>) -> bool {
        if self.closed() {
            return false;
        }
        self.source.arrived(Message { kind, width, height, micros: 0, data });
        true
    }

    pub fn closed(&self) -> bool {
        self.source.lock().closed
    }

    /// Whether the scene draws it now. Once it has a first frame, a producer whose frames cost
    /// (a monitor copied) may rest while nobody looks.
    pub fn drawn(&self) -> bool {
        self.source.drawn.load(Ordering::Acquire)
    }

    /// Waits that long, or until the source is closed: false if it was.
    pub fn rest(&self, d: Duration) -> bool {
        let until = Instant::now() + d;
        let mut s = self.source.lock();
        while !s.closed {
            let now = Instant::now();
            if now >= until {
                return true;
            }
            s = self.source.cv.wait_timeout(s, until - now).unwrap_or_else(|e| e.into_inner()).0;
        }
        false
    }

    /// How its YUV frames are made colour, as the device says (BT.601 or 709, the range).
    pub fn colour(&self, c: Colour) {
        self.source.lock().colour = Some(c);
    }

    /// The device is open and capturing: logged once (`camera · cam: on, /dev/video0 1280×720 MJPG`).
    pub fn started(&self, what: &str) {
        if let Some(kind) = self.source.capture
            && !self.source.capturing.swap(true, Ordering::AcqRel)
        {
            eprintln!("{kind} · {}: on, {what}", self.source.name);
        }
        wake();
    }
}

/// What a source is opened with.
pub struct Opening {
    pub feed: Feed,
    /// How its YUV is turned into colour, if it is said.
    pub colour: Option<Colour>,
    /// Told of each change of state (`on("stream:NAME", …)`).
    pub tell: Box<dyn Fn(SysValue) + Send + Sync>,
}

struct State {
    /// The newest message not decoded yet, and its number.
    latest: Option<(Message, u64)>,
    /// The newest frame decoded and not yet taken by the render.
    ready: Option<Frame>,
    /// A buffer the render gave back, to decode the next one into.
    spare: Option<Vec<u8>>,
    received: u64,
    dropped: u64,
    shown: u64,
    answered: u64,
    status: Status,
    /// The size of the last frame decoded.
    size: (u32, u32),
    closed: bool,
    decoded_any: bool,
    /// Frames a second, as they arrive: an average that forgets.
    fps: f32,
    last_arrival: Option<Instant>,
    answer: Option<Box<dyn Write + Send>>,
    /// How a producer said its YUV is made colour (`Producer::colour`), over the opening's.
    colour: Option<Colour>,
}

pub struct Source {
    name: String,
    page: u32,
    m: Mutex<State>,
    cv: Condvar,
    /// Whether the scene draws it now: frames not drawn are not decoded.
    drawn: AtomicBool,
    colour: Option<Colour>,
    tell: Box<dyn Fn(SysValue) + Send + Sync>,
    cut: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// A file played on the film's clock, frame by frame, in the render (`take`).
    film: Option<Mutex<FilmFile>>,
    /// What it captures (`Feed::Produce`): `"camera"`, `"screen"`, or nothing.
    capture: Option<&'static str>,
    /// Its producer said it is capturing, and it has not been logged as stopped yet.
    capturing: AtomicBool,
}

struct FilmFile {
    frames: Vec<std::ops::Range<usize>>,
    framed: bool,
    data: Vec<u8>,
    fps: f32,
    looping: bool,
    since: Instant,
    at: Option<usize>,
}

#[derive(Default)]
struct Registry {
    sources: HashMap<String, Arc<Source>>,
    next: u32,
    /// The pages of sources closed, for the render to let their textures go.
    gone: Vec<u32>,
    /// What the card shows of each source now: its page and size (`slot`).
    shown: HashMap<String, (u32, u32, u32)>,
    /// What the scene was last told of each source (`READINGS`), to tell it only what changes.
    told: HashMap<String, [f32; READINGS.len()]>,
    /// And of what is captured (`CAPTURES`).
    told_capturing: [f32; CAPTURES.len()],
}

/// What a scene that declares `services: "camera"` or `"screen"` reads while one of its sources
/// captures it —from the moment it is opened until it is closed, ends or fails—: a pilot light
/// for the person, set by the render without the logic.
pub const CAPTURES: [(&str, &str); 2] = [("camera", "camera.on"), ("screen", "screen.on")];

/// What a scene reads of a source it declares (`image cam = stream "cam"`), as facts the render
/// sets without the logic: `stream.cam.width`, `.height` (of the frame shown), `.fps` (as they
/// arrive, whole), `.live` (it has a frame and its feed goes on), `.ended`, `.error`.
pub const READINGS: [&str; 6] = ["width", "height", "fps", "live", "ended", "error"];

static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
static WAKER: OnceLock<Mutex<Sender<crate::scene::ToRender>>> = OnceLock::new();
/// A frame (or a source gone) is waiting for the render, and it has been woken for it.
static PENDING: AtomicBool = AtomicBool::new(false);

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    REGISTRY.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// Who to wake when a frame is ready: the render.
pub fn set_waker(to_render: Sender<crate::scene::ToRender>) {
    let _ = WAKER.set(Mutex::new(to_render));
}

/// The render is woken for a round: a capture outside the streams (the microphone) began or
/// ended, and pleamar's pilot light is to be shown or taken away at once.
pub fn wake_render() {
    if let Some(w) = WAKER.get() {
        let _ = w.lock().unwrap_or_else(|e| e.into_inner()).send(crate::scene::ToRender::Stream);
    }
}

fn wake() {
    if !PENDING.swap(true, Ordering::AcqRel) {
        if let Some(w) = WAKER.get() {
            let _ = w.lock().unwrap_or_else(|e| e.into_inner()).send(crate::scene::ToRender::Stream);
        }
    }
}

impl Source {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.m.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A capture that was on is off: logged once, however it stopped.
    fn stopped(&self, why: &str) {
        if let Some(kind) = self.capture
            && self.capturing.swap(false, Ordering::AcqRel)
        {
            eprintln!("{kind} · {}: off{why}", self.name);
        }
    }

    fn report(&self, s: &State) -> SysValue {
        let mut m = vec![
            ("name".to_owned(), SysValue::Text(self.name.clone())),
            ("state".to_owned(), SysValue::Text(s.status.word().into())),
            ("width".to_owned(), SysValue::Num(s.size.0 as f64)),
            ("height".to_owned(), SysValue::Num(s.size.1 as f64)),
            ("fps".to_owned(), SysValue::Num((s.fps as f64 * 10.0).round() / 10.0)),
            ("frames".to_owned(), SysValue::Num(s.received as f64)),
            ("shown".to_owned(), SysValue::Num(s.shown as f64)),
            ("dropped".to_owned(), SysValue::Num(s.dropped as f64)),
        ];
        if let Status::Error(e) = &s.status {
            m.push(("error".to_owned(), SysValue::Text(e.clone())));
        }
        SysValue::Map(m)
    }

    /// A new state, told to the logic if it is one.
    fn set_status(&self, status: Status) {
        let told = {
            let mut s = self.lock();
            if s.closed || s.status == status || (s.status != Status::Opening && status == Status::Opening) {
                return;
            }
            if let Status::Error(e) = &status {
                eprintln!("stream · {}: {e}", self.name);
            }
            s.status = status;
            self.report(&s)
        };
        let status = self.lock().status.clone();
        match status {
            Status::Ended => self.stopped(" (its frames ended)"),
            Status::Error(_) => self.stopped(" (an error)"),
            _ => {}
        }
        (self.tell)(told);
        self.cv.notify_all();
        // The scene reads it too (`stream.NAME.live`…): the render is woken to tell it.
        wake();
    }

    /// A message has arrived: it replaces the one waiting, if any (that one is dropped undecoded).
    fn arrived(&self, m: Message) {
        let mut s = self.lock();
        if s.closed {
            return;
        }
        s.received += 1;
        let now = Instant::now();
        if let Some(last) = s.last_arrival {
            let gap = now.duration_since(last).as_secs_f32().max(1e-4);
            s.fps = if s.fps == 0.0 { 1.0 / gap } else { s.fps * 0.8 + 0.2 / gap };
        }
        s.last_arrival = Some(now);
        let seq = s.received;
        if s.latest.replace((m, seq)).is_some() {
            s.dropped += 1;
        }
        drop(s);
        self.cv.notify_all();
    }

    /// The decoding thread: the newest message, when the scene draws the source (or it has none yet).
    fn decode_loop(self: Arc<Self>) {
        loop {
            let (m, seq, spare, colour) = {
                let mut s = self.lock();
                loop {
                    if s.closed {
                        return;
                    }
                    // The answers owed: a feeder that reads them goes at the pace of whoever looks.
                    // Written without the lock: a feeder slow to read holds up only this thread.
                    if s.shown > s.answered {
                        let n = s.shown;
                        s.answered = n;
                        if let Some(mut w) = s.answer.take() {
                            drop(s);
                            let ok = w.write_all(format!("seen {n}\n").as_bytes()).and_then(|_| w.flush()).is_ok();
                            s = self.lock();
                            if ok && !s.closed {
                                s.answer = Some(w);
                            }
                        }
                        continue;
                    }
                    let wanted = !s.decoded_any || self.drawn.load(Ordering::Acquire);
                    if wanted && s.latest.is_some() {
                        break;
                    }
                    s = self.cv.wait(s).unwrap_or_else(|e| e.into_inner());
                }
                let (m, seq) = s.latest.take().unwrap();
                (m, seq, s.spare.take(), s.colour)
            };
            match decode(m, seq, colour.or(self.colour), spare) {
                Ok(frame) => {
                    let size = (frame.width, frame.height);
                    let first = {
                        let mut s = self.lock();
                        if s.closed {
                            return;
                        }
                        if let Some(old) = s.ready.replace(frame) {
                            s.dropped += 1;
                            s.spare.get_or_insert(old.pixels.into_bytes());
                        }
                        let changed = s.size != size;
                        s.size = size;
                        s.decoded_any = true;
                        (s.status == Status::Opening || changed).then(|| s.status.clone())
                    };
                    wake();
                    match first {
                        Some(Status::Opening) => self.set_status(Status::Live),
                        // A new size, told as the state it already has.
                        Some(_) => {
                            let told = self.report(&self.lock());
                            (self.tell)(told);
                        }
                        None => {}
                    }
                }
                Err(e) => eprintln!("stream · {}: frame {seq} left out: {e}", self.name),
            }
        }
    }
}

/// Opens a source by that name (one already open by it is closed first).
pub fn open(name: &str, o: Opening) -> Result<(), String> {
    if name.is_empty() || name.contains(['?', '\n']) {
        return Err(format!("a source's name has no '?' and is not empty: \"{name}\""));
    }
    close(name);
    let mut produce = None;
    let (read, answer, cut, file, dial) = match o.feed {
        Feed::Connection { read, answer, cut } => (Some(read), answer, cut, None, None),
        Feed::Dial(dial) => (None, None, None, None, Some(dial)),
        Feed::File { data, fps, looping } => (None, None, None, Some((data, fps, looping)), None),
        Feed::Pushed => (None, None, None, None, None),
        Feed::Produce { capture, run } => {
            produce = Some((capture, run));
            (None, None, None, None, None)
        }
    };
    let film = match &file {
        Some((data, fps, looping)) if crate::clock::is_virtual() => {
            let (frames, framed) = frames_of(data)?;
            Some(Mutex::new(FilmFile { frames, framed, data: data.clone(), fps: *fps, looping: *looping, since: crate::clock::now(), at: None }))
        }
        _ => None,
    };
    let page = {
        let mut r = registry();
        r.next += 1;
        PAGE_BASE + r.next
    };
    let state = State { latest: None, ready: None, spare: None, received: 0, dropped: 0, shown: 0, answered: 0, status: Status::Opening, size: (0, 0), closed: false, decoded_any: false, fps: 0.0, last_arrival: None, answer, colour: None };
    let capture = produce.as_ref().map(|p| p.0);
    let source = Arc::new(Source { name: name.to_owned(), page, m: Mutex::new(state), cv: Condvar::new(), drawn: AtomicBool::new(false), colour: o.colour, tell: o.tell, cut: Mutex::new(cut), film, capture, capturing: AtomicBool::new(false) });
    registry().sources.insert(name.to_owned(), source.clone());
    (source.tell)(source.report(&source.lock()));
    if source.film.is_some() {
        return Ok(());
    }
    let thread = |what: &str| std::thread::Builder::new().name(format!("stream {what} {name}"));
    let s = source.clone();
    thread("decode").spawn(move || s.decode_loop()).map_err(|e| e.to_string())?;
    if let Some((_, run)) = produce {
        // The scene reads `camera.on` from the moment it is asked for: woken to tell it.
        wake();
        let s = source.clone();
        thread("capture").spawn(move || {
            let producer = Producer { source: s.clone() };
            let done = run(&producer);
            if s.lock().closed {
                return;
            }
            match done {
                Ok(()) => s.set_status(Status::Ended),
                Err(e) => s.set_status(Status::Error(e)),
            }
        }).map_err(|e| e.to_string())?;
    }
    if read.is_some() || dial.is_some() {
        let s = source.clone();
        thread("read").spawn(move || {
            let read = match (read, dial) {
                (Some(read), _) => read,
                (None, Some(dial)) => match dial() {
                    Ok(Feed::Connection { read, answer, cut }) => {
                        let mut st = s.lock();
                        if st.closed {
                            drop(st);
                            if let Some(cut) = cut {
                                cut();
                            }
                            return;
                        }
                        st.answer = answer;
                        *s.cut.lock().unwrap_or_else(|e| e.into_inner()) = cut;
                        read
                    }
                    Ok(_) => return s.set_status(Status::Error("a connection was expected".into())),
                    Err(e) => return s.set_status(Status::Error(e)),
                },
                (None, None) => return,
            };
            let mut reader = Reader::new(read);
            loop {
                match reader.next() {
                    Ok(Some(m)) => s.arrived(m),
                    Ok(None) => break s.set_status(Status::Ended),
                    Err(e) => break s.set_status(Status::Error(e)),
                }
            }
        }).map_err(|e| e.to_string())?;
    }
    if let Some((data, fps, looping)) = file {
        let (frames, framed) = frames_of(&data)?;
        let s = source.clone();
        thread("play").spawn(move || {
            let every = Duration::from_secs_f32(1.0 / fps.clamp(0.1, 240.0));
            let start = Instant::now();
            let mut k = 0u64;
            loop {
                let at = k as usize % frames.len().max(1);
                if frames.is_empty() || (!looping && k as usize >= frames.len()) {
                    break s.set_status(Status::Ended);
                }
                match message_at(&data, &frames[at], framed) {
                    Ok(m) => s.arrived(m),
                    Err(e) => break s.set_status(Status::Error(e)),
                }
                k += 1;
                // Until the next one is due, or the source is closed.
                let due = start + every * k as u32;
                let mut st = s.lock();
                while !st.closed {
                    let now = Instant::now();
                    if now >= due {
                        break;
                    }
                    st = s.cv.wait_timeout(st, due - now).unwrap_or_else(|e| e.into_inner()).0;
                }
                if st.closed {
                    return;
                }
            }
        }).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The frames of a file: where each message is, and whether they are framed (else MJPEG).
fn frames_of(data: &[u8]) -> Result<(Vec<std::ops::Range<usize>>, bool), String> {
    let mut frames = Vec::new();
    if data.starts_with(MAGIC) {
        let mut i = MAGIC.len();
        while i + HEADER <= data.len() {
            let len = u32::from_le_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]) as usize;
            if data[i + 4] == b'E' || i + HEADER + len > data.len() {
                break;
            }
            frames.push(i..i + HEADER + len);
            i += HEADER + len;
        }
        return Ok((frames, true));
    }
    let mut i = 0;
    while let Some(start) = data[i..].windows(2).position(|w| w == [0xFF, 0xD8]) {
        let from = i + start;
        match jpeg_end(&data[from..])? {
            Some(end) => {
                frames.push(from..from + end);
                i = from + end;
            }
            None => break,
        }
    }
    if frames.is_empty() {
        return Err("the file holds no frames: MJPEG (JPEGs one after another) or framed (PLMS…)".into());
    }
    Ok((frames, false))
}

fn message_at(data: &[u8], r: &std::ops::Range<usize>, framed: bool) -> Result<Message, String> {
    let bytes = &data[r.clone()];
    if !framed {
        return Ok(Message { kind: Kind::Jpeg, width: 0, height: 0, micros: 0, data: bytes.to_vec() });
    }
    let mut reader = Reader { from: std::io::empty(), buf: bytes.to_vec(), mode: Some(Mode::Framed), ended: false };
    reader.next()?.ok_or_else(|| "an empty message".to_owned())
}

/// A frame from the logic (`stream.push`): a picture file's bytes. A source by that name that is
/// not open is opened for it.
pub fn push(name: &str, data: Vec<u8>, tell: impl FnOnce() -> Box<dyn Fn(SysValue) + Send + Sync>) -> Result<(), String> {
    let source = registry().sources.get(name).cloned();
    let source = match source {
        Some(s) => s,
        None => {
            open(name, Opening { feed: Feed::Pushed, colour: None, tell: tell() })?;
            registry().sources.get(name).cloned().ok_or("the source closed as it opened")?
        }
    };
    let kind = if data.starts_with(&[0xFF, 0xD8]) { Kind::Jpeg } else { Kind::Picture };
    source.arrived(Message { kind, width: 0, height: 0, micros: 0, data });
    Ok(())
}

/// Closes it: its threads end, its feeder is cut, and the render lets its texture go.
pub fn close(name: &str) -> bool {
    let Some(source) = registry().sources.remove(name) else { return false };
    {
        let mut s = source.lock();
        s.closed = true;
        s.latest = None;
        s.ready = None;
        s.answer = None;
    }
    source.cv.notify_all();
    if let Some(cut) = source.cut.lock().unwrap_or_else(|e| e.into_inner()).take() {
        cut();
    }
    source.stopped("");
    registry().gone.push(source.page);
    wake();
    true
}

/// How a source is now, as its events tell it; `None` if none is open by that name.
pub fn info(name: &str) -> Option<SysValue> {
    let source = registry().sources.get(name).cloned()?;
    let s = source.lock();
    Some(source.report(&s))
}

// ── the render's side ───────────────────────────────────────────

/// What the render takes in a round: new frames (by page), sources gone, and whether what the
/// scene draws changes shape (a source's first frame, a new size, one gone): then the drawing is
/// made again, not only painted again where the sources are.
#[derive(Default)]
pub struct Taken {
    pub frames: Vec<(u32, Frame)>,
    pub gone: Vec<u32>,
    pub reshaped: bool,
    /// The sources whose readings changed (`READINGS`, in that order), by name: a source closed
    /// is all zeros.
    pub states: Vec<(String, [f32; READINGS.len()])>,
    /// What is being captured now, where it changed: `("camera.on", 1.0)`, `("screen.on", 0.0)`.
    pub capturing: Vec<(&'static str, f32)>,
}

impl Taken {
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty() && self.gone.is_empty()
    }
}

/// The frames ready, and the sources gone, since the last time. Called by the render at the start
/// of a round, before the drawing is made: the sizes `slot` gives are then those of these frames.
pub fn take() -> Taken {
    PENDING.store(false, Ordering::Release);
    let mut taken = Taken::default();
    let sources: Vec<Arc<Source>> = {
        let mut r = registry();
        taken.gone = std::mem::take(&mut r.gone);
        for page in &taken.gone {
            r.shown.retain(|_, s| s.0 != *page);
        }
        r.sources.values().cloned().collect()
    };
    for s in &sources {
        if let Some(film) = &s.film {
            film_frame(s, film);
        }
        let frame = s.lock().ready.take();
        if let Some(f) = frame {
            taken.frames.push((s.page, f));
        }
    }
    let mut r = registry();
    taken.reshaped = !taken.gone.is_empty();
    for (page, f) in &taken.frames {
        let Some(name) = sources.iter().find(|s| s.page == *page).map(|s| s.name.clone()) else { continue };
        let now = (*page, f.width, f.height);
        if r.shown.insert(name, now) != Some(now) {
            taken.reshaped = true;
        }
    }
    // What the scene reads of each, where it changed.
    let flag = |b: bool| if b { 1.0 } else { 0.0 };
    let mut now: HashMap<String, [f32; READINGS.len()]> = HashMap::new();
    for src in &sources {
        let st = src.lock();
        let shown = r.shown.get(&src.name).copied();
        let (w, h) = shown.map_or((0, 0), |s| (s.1, s.2));
        let live = shown.is_some() && st.status == Status::Live;
        let fps = if live { st.fps.round() } else { 0.0 };
        now.insert(src.name.clone(), [w as f32, h as f32, fps, flag(live), flag(st.status == Status::Ended), flag(matches!(st.status, Status::Error(_)))]);
    }
    for (k, (kind, fact)) in CAPTURES.iter().enumerate() {
        let on = sources.iter().any(|s| s.capture == Some(*kind) && { let st = s.lock(); !st.closed && matches!(st.status, Status::Opening | Status::Live) });
        let v = flag(on);
        if r.told_capturing[k] != v {
            r.told_capturing[k] = v;
            taken.capturing.push((*fact, v));
        }
    }
    let gone: Vec<String> = r.told.keys().filter(|n| !now.contains_key(*n)).cloned().collect();
    for name in gone {
        r.told.remove(&name);
        taken.states.push((name, [0.0; READINGS.len()]));
    }
    for (name, v) in now {
        if r.told.get(&name) != Some(&v) {
            r.told.insert(name.clone(), v);
            taken.states.push((name, v));
        }
    }
    taken
}

/// A file played in a film: the frame of this moment of the film's clock, decoded here and now,
/// so the same film gives the same frames.
fn film_frame(s: &Source, film: &Mutex<FilmFile>) {
    let mut f = film.lock().unwrap_or_else(|e| e.into_inner());
    if f.frames.is_empty() {
        return;
    }
    let k = (crate::clock::since(f.since).as_secs_f64() * f.fps as f64).floor() as usize;
    let at = if f.looping { k % f.frames.len() } else { k.min(f.frames.len() - 1) };
    if f.at == Some(at) {
        if !f.looping && k >= f.frames.len() {
            drop(f);
            s.set_status(Status::Ended);
        }
        return;
    }
    f.at = Some(at);
    let m = match message_at(&f.data, &f.frames[at], f.framed) {
        Ok(m) => m,
        Err(e) => return s.set_status(Status::Error(e)),
    };
    drop(f);
    let seq = at as u64 + 1;
    match decode(m, seq, s.colour, None) {
        Ok(frame) => {
            let first = {
                let mut st = s.lock();
                st.received = st.received.max(seq);
                st.size = (frame.width, frame.height);
                st.decoded_any = true;
                st.ready = Some(frame);
                st.status == Status::Opening
            };
            if first {
                s.set_status(Status::Live);
            }
        }
        Err(e) => s.set_status(Status::Error(e)),
    }
}

/// Where a source is on the card, as an image of the scene finds it (`stream:NAME`): its page and
/// the size of the frame it shows. `None` until its first frame is there.
pub fn slot(name: &str) -> Option<(u32, u32, u32)> {
    REGISTRY.get()?.lock().unwrap_or_else(|e| e.into_inner()).shown.get(name).copied()
}

/// The pages the drawing holds now: a source not among them is not decoded until it is again.
pub fn note_drawn(pages: &[u32]) {
    let Some(r) = REGISTRY.get() else { return };
    let sources: Vec<Arc<Source>> = r.lock().unwrap_or_else(|e| e.into_inner()).sources.values().cloned().collect();
    for s in sources {
        let drawn = pages.contains(&s.page);
        if s.drawn.swap(drawn, Ordering::AcqRel) != drawn && drawn {
            // Drawn again: the newest message waiting is decoded now.
            let _guard = s.lock();
            s.cv.notify_all();
        }
    }
}

/// That frame of that page has been painted: its feeder is told (`seen N`), and its buffer comes
/// back to decode the next one into.
pub fn shown(page: u32, seq: u64, buffer: Option<Vec<u8>>) {
    let Some(r) = REGISTRY.get() else { return };
    let source = r.lock().unwrap_or_else(|e| e.into_inner()).sources.values().find(|s| s.page == page).cloned();
    let Some(s) = source else { return };
    let mut st = s.lock();
    st.shown = st.shown.max(seq);
    if let Some(b) = buffer {
        st.spare.get_or_insert(b);
    }
    let answer = st.answer.is_some();
    drop(st);
    if answer {
        s.cv.notify_all();
    }
}

/// Closes them all (the program is leaving, or a logic that opened them is gone).
pub fn close_all(names: &[String]) {
    for n in names {
        close(n);
    }
}

// ── the card: YUV made colour ───────────────────────────────────

/// Paints a frame's YUV planes into the source's texture as RGBA: on the card, on any backend
/// (DirectX 12, Vulkan, Metal, OpenGL), from plain R8 and RG8 textures.
pub struct YuvPass {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
}

/// The planes of a source's YUV frames, kept while the size and the kind stay the same.
pub struct Planes {
    pub size: (u32, u32),
    pub nv12: bool,
    light: wgpu::Texture,
    /// U, or UV interleaved (NV12).
    first: wgpu::Texture,
    /// V (I420; NV12 binds `first` again).
    second: wgpu::Texture,
    uniform: wgpu::Buffer,
    group: Option<wgpu::BindGroup>,
}

const YUV_SHADER: &str = r#"
struct V { @builtin(position) p: vec4<f32>, @location(0) uv: vec2<f32> };
@group(0) @binding(0) var light: texture_2d<f32>;
@group(0) @binding(1) var first: texture_2d<f32>;
@group(0) @binding(2) var second: texture_2d<f32>;
@group(0) @binding(3) var s: sampler;
// x: BT.709 (else 601) · y: full range (else limited) · z: NV12 (else I420)
@group(0) @binding(4) var<uniform> how: vec4<f32>;
@vertex fn vs(@builtin(vertex_index) i: u32) -> V {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return V(vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0), uv);
}
@fragment fn fs(v: V) -> @location(0) vec4<f32> {
    var y = textureSampleLevel(light, s, v.uv, 0.0).r;
    var c: vec2<f32>;
    if how.z > 0.5 {
        c = textureSampleLevel(first, s, v.uv, 0.0).rg;
    } else {
        c = vec2<f32>(textureSampleLevel(first, s, v.uv, 0.0).r, textureSampleLevel(second, s, v.uv, 0.0).r);
    }
    c = c - vec2<f32>(128.0 / 255.0);
    if how.y < 0.5 {
        y = (y - 16.0 / 255.0) * (255.0 / 219.0);
        c = c * (255.0 / 224.0);
    }
    var rgb: vec3<f32>;
    if how.x > 0.5 {
        rgb = vec3<f32>(y + 1.5748 * c.y, y - 0.1873 * c.x - 0.4681 * c.y, y + 1.8556 * c.x);
    } else {
        rgb = vec3<f32>(y + 1.402 * c.y, y - 0.344136 * c.x - 0.714136 * c.y, y + 1.772 * c.x);
    }
    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
"#;

impl YuvPass {
    pub fn new(device: &wgpu::Device) -> YuvPass {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("stream yuv"), source: wgpu::ShaderSource::Wgsl(YUV_SHADER.into()) });
        let tex = |binding| wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("stream yuv"),
            entries: &[
                tex(0),
                tex(1),
                tex(2),
                wgpu::BindGroupLayoutEntry { binding: 3, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
                wgpu::BindGroupLayoutEntry { binding: 4, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }, count: None },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("stream yuv"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("stream yuv"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState { module: &module, entry_point: Some("fs"), compilation_options: Default::default(), targets: &[Some(wgpu::ColorTargetState { format: wgpu::TextureFormat::Rgba8Unorm, blend: None, write_mask: wgpu::ColorWrites::ALL })] }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor { label: Some("stream yuv"), mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear, ..Default::default() });
        YuvPass { pipeline, layout, sampler }
    }

    /// Planes for frames of that size and kind.
    pub fn planes(&self, device: &wgpu::Device, (w, h): (u32, u32), nv12: bool) -> Planes {
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let make = |label, size: (u32, u32), format| {
            device.create_texture(&wgpu::TextureDescriptor { label: Some(label), size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 }, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format, usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST, view_formats: &[] })
        };
        let light = make("stream light", (w, h), wgpu::TextureFormat::R8Unorm);
        let first = make("stream colour", (cw, ch), if nv12 { wgpu::TextureFormat::Rg8Unorm } else { wgpu::TextureFormat::R8Unorm });
        let second = make("stream colour", if nv12 { (1, 1) } else { (cw, ch) }, wgpu::TextureFormat::R8Unorm);
        let uniform = device.create_buffer(&wgpu::BufferDescriptor { label: Some("stream yuv"), size: 16, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let mut p = Planes { size: (w, h), nv12, light, first, second, uniform, group: None };
        let views = [&p.light, &p.first, if nv12 { &p.first } else { &p.second }].map(|t| t.create_view(&Default::default()));
        p.group = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("stream yuv"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&views[0]) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&views[1]) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&views[2]) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 4, resource: p.uniform.as_entire_binding() },
            ],
        }));
        p
    }

    /// The planes written, and painted as colour into `target` (an RGBA texture of their size).
    pub fn paint(&self, device: &wgpu::Device, queue: &wgpu::Queue, p: &Planes, bytes: &[u8], colour: Colour, target: &wgpu::TextureView) {
        let (w, h) = p.size;
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let write = |t: &wgpu::Texture, data: &[u8], per_row: u32, size: (u32, u32)| {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: t, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                data,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(per_row), rows_per_image: None },
                wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            );
        };
        let light = (w * h) as usize;
        let quarter = (cw * ch) as usize;
        write(&p.light, &bytes[..light], w, (w, h));
        if p.nv12 {
            write(&p.first, &bytes[light..light + 2 * quarter], cw * 2, (cw, ch));
        } else {
            write(&p.first, &bytes[light..light + quarter], cw, (cw, ch));
            write(&p.second, &bytes[light + quarter..light + 2 * quarter], cw, (cw, ch));
        }
        let flag = |b: bool| if b { 1.0f32 } else { 0.0 };
        queue.write_buffer(&p.uniform, 0, bytemuck::cast_slice(&[flag(colour.hd), flag(colour.full), flag(p.nv12), 0.0]));
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("stream yuv") });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("stream yuv"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: target, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store } })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, p.group.as_ref(), &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit(Some(encoder.finish()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jpeg(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
        let img = image::RgbImage::from_pixel(w, h, image::Rgb(rgb));
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img).write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
        out.into_inner()
    }

    fn framed(kind: u8, w: u32, h: u32, data: &[u8]) -> Vec<u8> {
        let mut m = Vec::new();
        m.extend_from_slice(&(data.len() as u32).to_le_bytes());
        m.push(kind);
        m.extend_from_slice(&w.to_le_bytes());
        m.extend_from_slice(&h.to_le_bytes());
        m.extend_from_slice(&7u64.to_le_bytes());
        m.extend_from_slice(data);
        m
    }

    /// Hands over what it has a few bytes at a time, as a socket may.
    struct Trickle(Vec<u8>, usize);
    impl Read for Trickle {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            let n = out.len().min(self.1).min(self.0.len());
            out[..n].copy_from_slice(&self.0[..n]);
            self.0.drain(..n);
            Ok(n)
        }
    }

    #[test]
    fn mjpeg_is_cut_into_its_jpegs_however_it_arrives() {
        let (a, b) = (jpeg(40, 30, [255, 0, 0]), jpeg(64, 48, [0, 0, 255]));
        let mut feed = a.clone();
        feed.extend_from_slice(b"\n");
        feed.extend_from_slice(&b);
        for chunk in [1, 7, 4096] {
            let mut r = Reader::new(Trickle(feed.clone(), chunk));
            let first = r.next().unwrap().unwrap();
            let second = r.next().unwrap().unwrap();
            assert_eq!((first.kind, first.data.len(), second.data.len()), (Kind::Jpeg, a.len(), b.len()), "read {chunk} bytes at a time");
            assert!(r.next().unwrap().is_none());
            let f = decode(second, 2, None, None).unwrap();
            assert_eq!((f.width, f.height), (64, 48));
            let Pixels::Rgba(px) = f.pixels else { panic!("a JPEG is RGBA") };
            assert_eq!(px.len(), 64 * 48 * 4);
            assert!(px[2] > 200 && px[0] < 40 && px[3] == 255, "blue, opaque: {:?}", &px[..4]);
        }
    }

    #[test]
    fn a_marker_inside_a_thumbnail_does_not_end_the_jpeg() {
        let inner = jpeg(8, 8, [0, 255, 0]);
        let outer = jpeg(16, 16, [0, 255, 0]);
        // An APP1 holding a whole JPEG (with its FF D9), as EXIF thumbnails are.
        let mut with = vec![0xFF, 0xD8, 0xFF, 0xE1];
        with.extend_from_slice(&((inner.len() + 2) as u16).to_be_bytes());
        with.extend_from_slice(&inner);
        with.extend_from_slice(&outer[2..]);
        assert_eq!(jpeg_end(&with).unwrap(), Some(with.len()));
        assert_eq!(jpeg_end(&with[..with.len() - 1]).unwrap(), None);
    }

    #[test]
    fn framed_messages_bring_their_kind_and_size() {
        let px: Vec<u8> = (0..2 * 3 * 4).map(|i| i as u8).collect();
        let mut feed = MAGIC.to_vec();
        feed.extend(framed(b'R', 2, 3, &px));
        feed.extend(framed(b'I', 3, 3, &vec![128; yuv_len(3, 3)]));
        feed.extend(framed(b'J', 0, 0, &jpeg(10, 10, [9, 9, 9])));
        feed.extend(framed(b'E', 0, 0, &[]));
        feed.extend(framed(b'R', 2, 3, &px)); // after the end: never read
        let mut r = Reader::new(Trickle(feed, 5));
        let m = r.next().unwrap().unwrap();
        assert_eq!((m.kind, m.width, m.height, m.micros, m.data.clone()), (Kind::Rgba, 2, 3, 7, px.clone()));
        assert!(matches!(decode(m, 1, None, None).unwrap().pixels, Pixels::Rgba(p) if p == px));
        let m = r.next().unwrap().unwrap();
        assert_eq!(yuv_len(3, 3), 9 + 2 * 4);
        assert!(matches!(decode(m, 2, None, None).unwrap().pixels, Pixels::I420(_, Colour { hd: false, full: false })));
        let m = r.next().unwrap().unwrap();
        assert_eq!(decode(m, 3, None, None).unwrap().width, 10);
        assert!(r.next().unwrap().is_none());
        assert!(r.next().unwrap().is_none());
    }

    #[test]
    fn a_wrong_feed_says_what_is_wrong() {
        assert!(Reader::new(&b"GET / HTTP/1.1\r\n"[..]).next().unwrap_err().contains("neither MJPEG"));
        let mut bad = MAGIC.to_vec();
        bad.extend(framed(b'R', 2, 2, &[0; 15]));
        let m = Reader::new(&bad[..]).next().unwrap().unwrap();
        assert!(decode(m, 1, None, None).err().unwrap().contains("it takes 16"));
        let mut huge = MAGIC.to_vec();
        huge.extend_from_slice(&u32::MAX.to_le_bytes());
        huge.extend_from_slice(&[b'R'; 17]);
        assert!(Reader::new(&huge[..]).next().unwrap_err().contains("at most"));
        let mut cut = MAGIC.to_vec();
        cut.extend(framed(b'R', 2, 2, &[0; 16]));
        cut.truncate(cut.len() - 3);
        assert!(Reader::new(&cut[..]).next().unwrap_err().contains("middle of a message"));
        // Nothing at all is an end, not a mistake.
        assert!(Reader::new(&b""[..]).next().unwrap().is_none());
    }

    /// The sources are the program's: the tests that open some take turns.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    #[test]
    fn the_newest_frame_wins_and_the_ones_before_it_are_never_decoded() {
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let told = Arc::new(Mutex::new(Vec::<String>::new()));
        let t = told.clone();
        let tell: Box<dyn Fn(SysValue) + Send + Sync> = Box::new(move |v| {
            if let SysValue::Map(m) = v {
                if let Some((_, SysValue::Text(s))) = m.iter().find(|(k, _)| k == "state") {
                    t.lock().unwrap().push(s.clone());
                }
            }
        });
        // A feeder that writes ten frames at once and then waits.
        let (mut write, read) = pipe();
        open("t-newest", Opening { feed: Feed::Connection { read: Box::new(read), answer: None, cut: None }, colour: None, tell }).unwrap();
        let source = registry().sources.get("t-newest").cloned().unwrap();
        let mut first = MAGIC.to_vec();
        first.extend(framed(b'R', 1, 1, &[0, 0, 0, 255]));
        write.write_all(&first).unwrap();
        // Not drawn: the first is decoded all the same, to know the size.
        let until = Instant::now() + Duration::from_secs(5);
        let frame = loop {
            let mut t = take();
            if let Some(i) = t.frames.iter().position(|(p, _)| *p == source.page) {
                break t.frames.swap_remove(i).1;
            }
            assert!(Instant::now() < until, "the first frame never came");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(frame.seq, 1);
        assert_eq!(slot("t-newest"), Some((source.page, 1, 1)));
        // Nine more at once, still not drawn: none is decoded, the newest waits.
        let mut feed = Vec::new();
        for k in 1..10u8 {
            feed.extend(framed(b'R', 1, 1, &[k, 0, 0, 255]));
        }
        write.write_all(&feed).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while source.lock().received < 10 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(50));
        assert!(!take().frames.iter().any(|(p, _)| *p == source.page));
        {
            let s = source.lock();
            assert_eq!((s.received, s.latest.as_ref().map(|l| l.1)), (10, Some(10)), "the newest waits, undecoded");
            assert_eq!(s.dropped, 8);
        }
        // Drawn: the newest is decoded, and only it.
        note_drawn(&[source.page]);
        let until = Instant::now() + Duration::from_secs(5);
        let frame = loop {
            let mut t = take();
            if let Some(i) = t.frames.iter().position(|(p, _)| *p == source.page) {
                break t.frames.swap_remove(i).1;
            }
            assert!(Instant::now() < until, "the newest frame never came");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!((frame.seq, frame.pixels.bytes()[0]), (10, 9));
        drop(write);
        let until = Instant::now() + Duration::from_secs(5);
        while !told.lock().unwrap().contains(&"ended".to_owned()) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(*told.lock().unwrap(), ["opening", "live", "ended"]);
        assert!(close("t-newest"));
        assert!(take().gone.contains(&source.page));
        assert_eq!(slot("t-newest"), None);
    }

    #[test]
    fn the_scene_is_told_how_a_source_goes_only_when_it_changes() {
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let mut seen: Vec<[f32; READINGS.len()]> = Vec::new();
        fn gather(seen: &mut Vec<[f32; READINGS.len()]>, until: &dyn Fn(&[f32; READINGS.len()]) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                for (n, v) in take().states {
                    if n == "t-read" {
                        seen.push(v);
                    }
                }
                if seen.last().is_some_and(until) {
                    return;
                }
                assert!(Instant::now() < deadline, "never told: {seen:?}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        push("t-read", jpeg(32, 16, [0, 0, 0]), || Box::new(|_| {})).unwrap();
        gather(&mut seen, &|v| v[3] == 1.0);
        assert_eq!(&seen.last().unwrap()[..2], &[32.0, 16.0], "its size, once it is live");
        let told = seen.len();
        assert!(take().states.iter().all(|(n, _)| n != "t-read"), "nothing new, nothing told");
        assert_eq!(seen.len(), told);
        close("t-read");
        gather(&mut seen, &|v| v.iter().all(|x| *x == 0.0));
    }

    #[test]
    fn a_painted_frame_is_answered_to_its_feeder() {
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let (mut write, read) = pipe();
        let (answer, mut answers) = pipe();
        open("t-seen", Opening { feed: Feed::Connection { read: Box::new(read), answer: Some(Box::new(answer)), cut: None }, colour: None, tell: Box::new(|_| {}) }).unwrap();
        let page = registry().sources.get("t-seen").unwrap().page;
        let mut feed = MAGIC.to_vec();
        feed.extend(framed(b'B', 1, 1, &[1, 2, 3, 255]));
        write.write_all(&feed).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        let frame = loop {
            let mut t = take();
            if let Some(i) = t.frames.iter().position(|(p, _)| *p == page) {
                break t.frames.swap_remove(i).1;
            }
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(matches!(frame.pixels, Pixels::Bgra(_)));
        shown(page, frame.seq, None);
        let mut line = [0u8; 7];
        answers.read_exact(&mut line).unwrap();
        assert_eq!(&line, b"seen 1\n");
        close("t-seen");
    }

    /// What a live 1100×800 MJPEG feed costs, at 15 a second for 10 seconds, through a local TCP
    /// socket as a feeder would send it: the CPU of the whole process (reading, decoding, the
    /// feeder's own sending) and how long from a frame sent to it ready for the card. The JPEGs are
    /// read from `PLEAMAR_STREAM_BENCH` (paths split by `:`), sent in turn.
    ///     PLEAMAR_STREAM_BENCH=a.jpg:b.jpg cargo test --release --lib stream::tests::measure -- --ignored --nocapture
    #[test]
    #[ignore]
    #[cfg(target_os = "linux")]
    fn measure_a_live_mjpeg_feed() {
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(paths) = std::env::var("PLEAMAR_STREAM_BENCH") else { return };
        let jpegs: Vec<Vec<u8>> = paths.split(':').map(|p| std::fs::read(p).unwrap()).collect();
        let (fps, seconds) = (15u32, 10u32);
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = server.local_addr().unwrap();
        let sent: Arc<Mutex<Vec<Instant>>> = Default::default();
        let log = sent.clone();
        let feeder = std::thread::spawn(move || {
            let (mut conn, _) = server.accept().unwrap();
            let start = Instant::now();
            for k in 0..fps * seconds {
                let due = start + Duration::from_secs(1) * k / fps;
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
                log.lock().unwrap().push(Instant::now());
                conn.write_all(&jpegs[k as usize % jpegs.len()]).unwrap();
            }
        });
        let (tx, rx) = std::sync::mpsc::channel();
        set_waker(tx);
        let cpu = || {
            let mut u: libc::rusage = unsafe { std::mem::zeroed() };
            unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut u) };
            let t = |v: libc::timeval| v.tv_sec as f64 * 1e3 + v.tv_usec as f64 / 1e3;
            t(u.ru_utime) + t(u.ru_stime)
        };
        let conn = std::net::TcpStream::connect(at).unwrap();
        let (c0, w0) = (cpu(), Instant::now());
        open("bench", Opening { feed: Feed::Connection { read: Box::new(conn), answer: None, cut: None }, colour: None, tell: Box::new(|_| {}) }).unwrap();
        let page = registry().sources.get("bench").unwrap().page;
        note_drawn(&[page]);
        let mut late = Vec::new();
        // The render's side: woken, it takes the frame and gives its buffer back.
        while late.len() < (fps * seconds) as usize {
            if rx.recv_timeout(Duration::from_secs(2)).is_err() {
                break;
            }
            for (p, f) in take().frames {
                if p == page {
                    let at = sent.lock().unwrap()[f.seq as usize - 1];
                    late.push(at.elapsed().as_secs_f64() * 1e3);
                    shown(page, f.seq, Some(f.pixels.into_bytes()));
                }
            }
        }
        let (c1, w1) = (cpu(), w0.elapsed().as_secs_f64() * 1e3);
        feeder.join().unwrap();
        close("bench");
        late.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let n = late.len();
        println!(
            "stream bench · {n} of {} frames ready · CPU {:.1} % of a core · from sent to ready: median {:.1} ms, p95 {:.1} ms, max {:.1} ms",
            fps * seconds,
            (c1 - c0) / w1 * 100.0,
            late[n / 2],
            late[n * 95 / 100],
            late[n - 1]
        );
    }

    /// A pipe in memory: what is written is read on the other end, which ends when the writer is dropped.
    fn pipe() -> (PipeWrite, PipeRead) {
        let (tx, rx) = std::sync::mpsc::channel();
        (PipeWrite(tx), PipeRead(rx, Vec::new()))
    }
    struct PipeWrite(std::sync::mpsc::Sender<Vec<u8>>);
    struct PipeRead(std::sync::mpsc::Receiver<Vec<u8>>, Vec<u8>);
    impl Write for PipeWrite {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.send(b.to_vec()).map_err(|_| std::io::Error::other("closed"))?;
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl Read for PipeRead {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            if self.1.is_empty() {
                match self.0.recv() {
                    Ok(b) => self.1 = b,
                    Err(_) => return Ok(0),
                }
            }
            let n = out.len().min(self.1.len());
            out[..n].copy_from_slice(&self.1[..n]);
            self.1.drain(..n);
            Ok(n)
        }
    }
}
