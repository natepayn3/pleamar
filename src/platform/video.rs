//! `video`: a video file played inside the scene, its pictures drawn like any
//! other image (`image screen = from v.picture, 640, 360`) and its sound mixed
//! with the scene's own (`sound`).
//!
//! The decoding is ffmpeg's, run as a program —two of them, one for the
//! pictures and one for the sound—, so pleamar links no codec and a machine
//! without ffmpeg simply has no `video` (the service answers with `error`). The
//! pictures come out of it already the size asked for (`video.open`'s largest
//! size, at most the video's own), at the video's own rate, in NV12 —the light
//! at full size and the colour at half, as decoders make it—, and go to the
//! render as a live picture (`stream:video`, `crate::stream`), which turns them
//! into colour on the card; the sound goes to the mixer as it is decoded
//! (`sound::feed`).
//!
//! Where the card can decode it, it does, and makes it smaller there too: CUDA
//! (NVIDIA), then VA-API (Intel, AMD), each tried on one picture of the file
//! first, with the processor as the last resort. Measured on a 4K HEVC video
//! shown at 1080p: 23 s of the processor's time for 10 s of video decoding it
//! there and turning it into RGB, 1 s with CUDA and NV12. `PLEAMAR_VIDEO_DECODER`
//! (`cuda`, `vaapi`, `cpu`) chooses one.
//!
//! The sound is the clock: a picture is shown when what has been heard reaches
//! it (`Feed::played`), so the two never drift apart. A video with no sound, or
//! whose sound the mixer stops taking (no sound server, its end, `sound.stop`),
//! keeps time by the wall clock instead. Each picture, when its time comes, is
//! handed to the live source, which keeps only the newest; the service tells
//! the scene where the video is.
//!
//! Seeking starts both programs again from there (ffmpeg's own seek, exact to
//! the frame). One video per program: a second `open` takes the place of the first.

use super::SysValue;
use super::sound::{self, Feed, How};
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The largest size the pictures are decoded at when `open` is not told one:
/// what a window is likely to show them at. Bigger costs memory and copying on
/// every frame for nothing the eye sees.
const DEFAULT_MAX: (u32, u32) = (1920, 1080);
/// How many decoded pictures wait to be shown: enough to ride out a slow
/// moment of the decoder, not so many that seeking throws much away.
const AHEAD: usize = 6;
/// How much sound waits to be mixed, in seconds: also how late a change of
/// volume is heard, since it is put into the sound as it is handed over.
const SOUND_AHEAD: f32 = 0.3;
/// The rate the sound is decoded at, which the mixer takes as it is.
const RATE: u32 = 48_000;
/// The live source the pictures are shown through: `stream:video`.
const STREAM: &str = "video";
/// Sound waiting that the mixer has not taken for this long: it is not playing
/// it (no sound server), and the wall clock keeps time instead.
const UNHEARD: Duration = Duration::from_secs(1);
/// How often the scene is told where the video is while nothing else changes
/// (paused, or between pictures of a slow video).
const TELL_EVERY: Duration = Duration::from_millis(250);

/// What the program was asked to play, and what it found out about it.
#[derive(Clone, Default)]
struct Opened {
    path: String,
    duration: f64,
    /// The pictures as decoded, and the video's own.
    width: u32,
    height: u32,
    source: (u32, u32),
    fps: f64,
    has_sound: bool,
    decoder: Decoder,
    /// Its sound tracks and its subtitles, by what they call themselves (language, title): only subtitles in words,
    /// which ffmpeg can draw into the picture (pictures of words, a DVD's or a Blu-ray's, are left out); each with its
    /// place among the file's subtitles, which is how ffmpeg's `subtitles` filter names one.
    audio: Vec<String>,
    subtitles: Vec<(u32, String)>,
}

/// How a run decodes: how fast, which sound track, which subtitles (drawn into the pictures). Changing any of them starts it again where it is.
#[derive(Clone, Copy)]
struct Choice {
    speed: f64,
    audio: usize,
    subtitle: Option<usize>,
}

/// Who decodes the pictures, and where they are made smaller.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
enum Decoder {
    Cuda,
    Vaapi,
    #[default]
    Cpu,
}

impl Decoder {
    /// ffmpeg's arguments before the file, and its filter after it: the pictures
    /// out of it as NV12 at `w × h`, `fps` a second.
    fn args(self, w: u32, h: u32, fps: f64) -> (Vec<String>, String) {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        match self {
            // (`format=nv12` on the card: a 10-bit video comes back 8-bit, what the render reads)
            Decoder::Cuda => (s(&["-hwaccel", "cuda", "-hwaccel_output_format", "cuda"]), format!("scale_cuda={w}:{h}:format=nv12,hwdownload,format=nv12,fps={fps}")),
            Decoder::Vaapi => (s(&["-hwaccel", "vaapi", "-hwaccel_output_format", "vaapi"]), format!("scale_vaapi=w={w}:h={h}:format=nv12,hwdownload,format=nv12,fps={fps}")),
            Decoder::Cpu => (Vec::new(), format!("scale={w}:{h}:flags=bilinear,format=nv12,fps={fps}")),
        }
    }
}

/// The first decoder that gives one picture of the file in time. A card's
/// decoder may not know the codec, or not be there at all (VA-API on NVIDIA
/// fails, and has been seen to hang): each is given two seconds.
fn choose(path: &str, w: u32, h: u32) -> Decoder {
    let forced = match std::env::var("PLEAMAR_VIDEO_DECODER").as_deref() {
        Ok("cuda") => Some(Decoder::Cuda),
        Ok("vaapi") => Some(Decoder::Vaapi),
        Ok("cpu") => Some(Decoder::Cpu),
        _ => None,
    };
    if let Some(d) = forced {
        return d;
    }
    for d in [Decoder::Cuda, Decoder::Vaapi] {
        let (before, filter) = d.args(w, h, 30.0);
        let mut args: Vec<String> = vec!["-nostdin".into(), "-v".into(), "error".into()];
        args.extend(before);
        args.extend(["-i", path, "-map", "0:v:0", "-an", "-sn", "-frames:v", "1", "-vf", &filter, "-f", "null", "-"].iter().map(|x| x.to_string()));
        let Ok(mut child) = Command::new("ffmpeg").args(&args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() else { break };
        let until = Instant::now() + Duration::from_secs(2);
        let ok = loop {
            match child.try_wait() {
                Ok(Some(s)) => break s.success(),
                Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break false;
                }
            }
        };
        if ok {
            return d;
        }
    }
    Decoder::Cpu
}

/// One run of the decoders, from a place in the video: a seek ends it and starts another.
struct Run {
    /// Where in the video this run started.
    from: f64,
    /// How fast it plays: a second heard is this many of the video.
    speed: f64,
    pictures: Receiver<(f64, Vec<u8>)>,
    children: Vec<Arc<Mutex<Child>>>,
    stop: Arc<AtomicBool>,
    /// The pictures are all out: what is left is what waits.
    pictures_done: Arc<AtomicBool>,
}

impl Drop for Run {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for c in &self.children {
            let mut c = c.lock().unwrap();
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

#[derive(Default)]
struct Player {
    opened: Option<Opened>,
    run: Option<Run>,
    /// The sound playing, by its number in the mixer, while it plays.
    feed: Option<(u32, Arc<Feed>)>,
    /// What the mixer had taken of it, and since when: to tell a mixer that does not play it.
    heard_since: Option<(u64, Instant)>,
    /// How loud, in thousandths: put into the sound as it is handed to the mixer.
    gain: Arc<AtomicU32>,
    /// Where its pictures go when their time comes: the live source's producer.
    to_stream: Option<Sender<Vec<u8>>>,
    playing: bool,
    ended: bool,
    looping: bool,
    volume: f32,
    muted: bool,
    speed: f64,
    audio: usize,
    subtitle: Option<usize>,
    /// Where it is, in seconds of the video: the last picture shown.
    position: f64,
    /// Without sound, the wall clock: when the run's time started counting, and from where.
    started: Option<(Instant, f64)>,
    /// The next picture, waiting for its time.
    next: Option<(f64, Vec<u8>)>,
    /// How many pictures have been shown.
    shown: u64,
    /// Each `open` takes a number: what a slow one finds out is dropped if another came after it.
    opening: u64,
    /// An `open` is being found out.
    pending: bool,
    /// A run has just started: its first picture is shown as soon as it comes,
    /// paused or not, so a seek shows where it went and an open its first picture.
    fresh: bool,
    error: String,
    listeners: Vec<Arc<dyn Fn(SysValue) + Send + Sync>>,
    told: Option<Instant>,
}

static PLAYER: OnceLock<Mutex<Player>> = OnceLock::new();
/// Bumped to wake the clock thread early: something was asked of it.
static POKED: AtomicU64 = AtomicU64::new(0);

fn player() -> &'static Mutex<Player> {
    PLAYER.get_or_init(|| {
        let _ = std::thread::Builder::new().name("video".into()).spawn(clock);
        Mutex::new(Player { volume: 1.0, speed: 1.0, gain: Arc::new(AtomicU32::new(1000)), ..Player::default() })
    })
}

pub fn service(notify: Box<dyn Fn(SysValue) + Send>) -> bool {
    let notify = Mutex::new(notify);
    let listener: Arc<dyn Fn(SysValue) + Send + Sync> = Arc::new(move |v| (notify.lock().unwrap())(v));
    let now = {
        let mut p = player().lock().unwrap();
        p.listeners.push(listener.clone());
        p.report()
    };
    listener(now);
    true
}

/// `video.open` (a path, and the largest size to decode at), `video.play`,
/// `video.pause`, `video.toggle`, `video.seek` (seconds), `video.volume` (0 to 1,
/// up to 4), `video.mute` (true or false), `video.loop` (true or false),
/// `video.speed` (0.25 to 4), `video.audio` (a sound track, from 0),
/// `video.subtitle` (one, from 0; -1 for none), `video.close`.
pub fn command(name: &str, args: &[SysValue]) -> Result<(), String> {
    let num = |k: usize| match args.get(k) {
        Some(SysValue::Num(n)) => Some(*n),
        _ => None,
    };
    let flag = |k: usize| match args.get(k) {
        Some(SysValue::Bool(b)) => Some(*b),
        Some(SysValue::Num(n)) => Some(*n != 0.0),
        _ => None,
    };
    let what = name.strip_prefix("video.").unwrap_or(name);
    let mut p = player().lock().unwrap();
    match what {
        "open" => {
            let Some(SysValue::Text(path)) = args.first() else {
                return Err("`video.open` takes the file: sys.call(\"video.open\", \"/home/me/film.mkv\")".into());
            };
            let max = match (num(1), num(2)) {
                (Some(w), Some(h)) if w >= 16.0 && h >= 16.0 => (w as u32, h as u32),
                _ => DEFAULT_MAX,
            };
            p.open(path.clone(), max);
        }
        "play" => p.set_playing(true),
        "pause" => p.set_playing(false),
        "toggle" => {
            let to = !p.playing;
            p.set_playing(to);
        }
        "seek" => {
            let t = num(0).ok_or("`video.seek` takes the seconds: sys.call(\"video.seek\", 90)")?;
            p.seek(t);
        }
        "volume" => {
            p.volume = num(0).ok_or("`video.volume` takes how loud, 0 to 1")?.clamp(0.0, 4.0) as f32;
            p.apply_volume();
        }
        "mute" => {
            p.muted = flag(0).unwrap_or(!p.muted);
            p.apply_volume();
        }
        "loop" => p.looping = flag(0).unwrap_or(!p.looping),
        "speed" => {
            p.speed = num(0).ok_or("`video.speed` takes how fast, 0.25 to 4")?.clamp(0.25, 4.0);
            p.again();
        }
        "audio" => {
            let n = num(0).ok_or("`video.audio` takes a sound track, from 0")?.max(0.0) as usize;
            let have = p.opened.as_ref().map_or(0, |o| o.audio.len());
            if n >= have {
                return Err(format!("this video has {have} sound tracks"));
            }
            p.audio = n;
            p.again();
        }
        "subtitle" => {
            let n = num(0).ok_or("`video.subtitle` takes one, from 0, or -1 for none")?;
            let have = p.opened.as_ref().map_or(0, |o| o.subtitles.len());
            if n >= have as f64 {
                return Err(format!("this video has {have} subtitles it can show"));
            }
            p.subtitle = (n >= 0.0).then_some(n as usize);
            p.again();
        }
        "close" => p.close(),
        _ => return Err(format!("video has no '{what}': open, play, pause, toggle, seek, volume, mute, loop, speed, audio, subtitle, close")),
    }
    p.tell();
    drop(p);
    POKED.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

impl Player {
    fn report(&self) -> SysValue {
        let o = self.opened.clone().unwrap_or_default();
        let picture = if self.shown > 0 { format!("stream:{STREAM}") } else { String::new() };
        SysValue::Map(vec![
            ("picture".into(), SysValue::Text(picture)),
            ("path".into(), SysValue::Text(o.path)),
            ("loaded".into(), SysValue::Bool(self.opened.is_some())),
            ("playing".into(), SysValue::Bool(self.playing)),
            ("ended".into(), SysValue::Bool(self.ended)),
            ("position".into(), SysValue::Num(self.position)),
            ("duration".into(), SysValue::Num(o.duration)),
            ("width".into(), SysValue::Num(o.source.0 as f64)),
            ("height".into(), SysValue::Num(o.source.1 as f64)),
            ("has_sound".into(), SysValue::Bool(o.has_sound)),
            ("volume".into(), SysValue::Num(self.volume as f64)),
            ("muted".into(), SysValue::Bool(self.muted)),
            ("looping".into(), SysValue::Bool(self.looping)),
            ("speed".into(), SysValue::Num(self.speed)),
            ("audio_tracks".into(), SysValue::Num(o.audio.len() as f64)),
            ("audio_track".into(), SysValue::Num(self.audio as f64)),
            ("audio_name".into(), SysValue::Text(o.audio.get(self.audio).cloned().unwrap_or_default())),
            ("subtitles".into(), SysValue::Num(o.subtitles.len() as f64)),
            ("subtitle".into(), SysValue::Num(self.subtitle.map_or(-1.0, |s| s as f64))),
            ("subtitle_name".into(), SysValue::Text(self.subtitle.and_then(|s| o.subtitles.get(s)).map(|s| s.1.clone()).unwrap_or_default())),
            ("error".into(), SysValue::Text(self.error.clone())),
        ])
    }

    fn tell(&mut self) {
        self.told = Some(Instant::now());
        let now = self.report();
        for l in &self.listeners {
            l(now.clone());
        }
    }

    fn close(&mut self) {
        self.run = None;
        self.stop_sound();
        if self.to_stream.take().is_some() {
            crate::stream::close(STREAM);
        }
        *self = Player { listeners: std::mem::take(&mut self.listeners), volume: self.volume, muted: self.muted, gain: self.gain.clone(), looping: self.looping, speed: self.speed, opening: self.opening + 1, ..Player::default() };
    }

    /// The sound let go of: the mixer stops it, and its decoder stops handing it over.
    fn stop_sound(&mut self) {
        if let Some((id, f)) = self.feed.take() {
            f.close();
            sound::stop(Some(id));
        }
        self.heard_since = None;
    }

    /// What it is and who decodes it are found out on a thread of its own
    /// (ffprobe, and a decoder tried on one picture: up to a few seconds on a
    /// card waking up), never in the logic's call, which would be cut off for
    /// taking too long. Until then `loaded` is false; a newer `open` or a
    /// `close` meanwhile wins.
    fn open(&mut self, path: String, max: (u32, u32)) {
        self.close();
        self.opening += 1;
        self.pending = true;
        self.playing = true;
        let ticket = self.opening;
        let _ = std::thread::Builder::new().name("video-open".into()).spawn(move || {
            let found = probe(&path, max);
            let mut p = player().lock().unwrap();
            if p.opening != ticket {
                return;
            }
            p.pending = false;
            match found {
                Ok(o) => match show(&o) {
                    Ok(tx) => {
                        p.to_stream = Some(tx);
                        p.opened = Some(o);
                        p.start(0.0);
                    }
                    Err(e) => {
                        eprintln!("video  · {path}: {e}");
                        p.error = e;
                        p.playing = false;
                    }
                },
                Err(e) => {
                    eprintln!("video  · {path}: {e}");
                    p.error = e;
                    p.playing = false;
                }
            }
            p.tell();
            drop(p);
            POKED.fetch_add(1, Ordering::Relaxed);
        });
    }

    fn set_playing(&mut self, on: bool) {
        if self.opened.is_none() {
            // Still being opened: it starts as asked.
            if self.pending {
                self.playing = on;
            }
            return;
        }
        if on == self.playing && !(on && self.ended) {
            return;
        }
        if !on {
            // Paused: where it is now is kept, and the sound let go (what the
            // mixer holds of it would go on sounding). The pictures decoded wait.
            self.position = self.now().unwrap_or(self.position);
            self.stop_sound();
            self.started = None;
            self.playing = false;
            return;
        }
        self.playing = true;
        // Played again from its end: from the start; otherwise from where it
        // was, the sound decoded again from there.
        let at = if self.ended { 0.0 } else { self.position };
        self.ended = false;
        self.start(at);
    }

    fn seek(&mut self, t: f64) {
        let Some(o) = &self.opened else { return };
        let t = t.clamp(0.0, (o.duration - 0.05).max(0.0));
        self.ended = false;
        self.start(t);
    }

    /// The decoders started again where it is, as they now have to decode it.
    fn again(&mut self) {
        if self.opened.is_some() && !self.ended {
            let at = self.now().unwrap_or(self.position);
            self.start(at);
        }
    }

    fn apply_volume(&self) {
        let v = if self.muted { 0.0 } else { self.volume };
        self.gain.store((v * 1000.0) as u32, Ordering::Relaxed);
    }

    /// The decoders, from `from` on. What was waiting from the last run goes.
    fn start(&mut self, from: f64) {
        let Some(o) = self.opened.clone() else { return };
        self.run = None;
        self.next = None;
        self.stop_sound();
        self.position = from;
        let stop = Arc::new(AtomicBool::new(false));
        let pictures_done = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::sync_channel(AHEAD);
        let mut children = Vec::new();
        let choice = Choice { speed: self.speed, audio: self.audio.min(o.audio.len().saturating_sub(1)), subtitle: self.subtitle.filter(|&s| s < o.subtitles.len()) };
        match pictures(&o, from, choice, tx, stop.clone(), pictures_done.clone()) {
            Ok(c) => children.push(c),
            Err(e) => {
                self.error = e;
                return;
            }
        }
        // The sound only while it plays: paused, it is decoded again from where
        // it is when it plays again. Until the first of it comes the mixer
        // sounds nothing and counts nothing, so the clock waits for it.
        if o.has_sound && self.playing {
            let (id, feed) = sound::feed(RATE, SOUND_AHEAD, How::default());
            match sounds(&o, from, choice, feed.clone(), self.gain.clone(), stop.clone()) {
                Ok(c) => {
                    children.push(c);
                    self.feed = Some((id, feed));
                }
                Err(_) => {
                    feed.close();
                    sound::stop(Some(id));
                }
            }
        }
        self.started = self.playing.then(|| (Instant::now(), from));
        self.fresh = true;
        self.run = Some(Run { from, speed: choice.speed, pictures: rx, children, stop, pictures_done });
        self.error.clear();
    }

    /// Where the video is by its clock: the sound heard, or the wall clock.
    fn now(&self) -> Option<f64> {
        let run = self.run.as_ref()?;
        if let Some((_, f)) = &self.feed {
            return Some(run.from + f.played() as f64 / RATE as f64 * run.speed);
        }
        let (at, from) = self.started?;
        Some(from + at.elapsed().as_secs_f64() * run.speed)
    }
}

/// The clock: shows each picture when its time comes, and tells the scene.
fn clock() {
    let mut seen = 0;
    loop {
        let mut sleep = Duration::from_millis(5);
        {
            let mut p = player().lock().unwrap();
            let poked = POKED.load(Ordering::Relaxed);
            let mut changed = poked != seen;
            seen = poked;
            // Sound the mixer is not taking —it ended, it was stopped, or there is
            // no sound server and it is dropped unheard—: the wall clock from here.
            if let Some((_, f)) = p.feed.clone() {
                let played = f.played();
                let unheard = match p.heard_since {
                    Some((was, since)) if was == played => f.queued() > 0 && since.elapsed() >= UNHEARD,
                    _ => {
                        p.heard_since = Some((played, Instant::now()));
                        false
                    }
                };
                if (f.closed() && f.queued() == 0) || unheard {
                    let at = p.now();
                    p.stop_sound();
                    p.started = at.map(|t| (Instant::now(), t));
                }
            }
            if p.next.is_none() {
                if let Some(r) = &p.run {
                    p.next = r.pictures.try_recv().ok();
                }
            }
            let due = match (p.now(), &p.next) {
                (_, Some(_)) if p.fresh => true,
                (Some(now), Some((t, _))) if p.playing => {
                    // Without sound, a decoder that fell behind is caught up with, not waited for.
                    *t <= now
                }
                _ => false,
            };
            if due && let Some((t, pixels)) = p.next.take() {
                p.shown += 1;
                p.fresh = false;
                p.position = t;
                if let Some(tx) = &p.to_stream {
                    let _ = tx.send(pixels);
                }
                // The first one names the picture; after it, only the source's frame changes.
                changed |= p.shown == 1;
                // A picture already late is not shown: the next one may be due too.
                sleep = Duration::ZERO;
            } else if let (Some(now), Some((t, _))) = (p.now(), &p.next) {
                sleep = Duration::from_secs_f64((t - now).clamp(0.0, 0.02));
            }
            // The end: every picture out and shown.
            let over = p.next.is_none() && p.run.as_ref().is_some_and(|r| r.pictures_done.load(Ordering::Relaxed));
            if over && p.playing && !p.ended {
                if let Some(r) = &p.run {
                    // (what was decoded after the flag went up)
                    if let Ok(n) = r.pictures.try_recv() {
                        p.next = Some(n);
                    }
                }
                if p.next.is_none() {
                    if p.looping {
                        p.start(0.0);
                    } else {
                        p.ended = true;
                        p.playing = false;
                        if let Some(o) = &p.opened {
                            p.position = o.duration;
                        }
                    }
                    changed = true;
                }
            }
            if changed || (p.playing && p.told.is_none_or(|t| t.elapsed() >= TELL_EVERY)) {
                p.tell();
            }
            if p.opened.is_none() {
                sleep = Duration::from_millis(50);
            }
        }
        if !sleep.is_zero() {
            std::thread::sleep(sleep);
        }
    }
}

/// What ffprobe says of the file: how long it is, its size, its rate, and whether it has sound.
fn probe(path: &str, max: (u32, u32)) -> Result<Opened, String> {
    if !std::path::Path::new(path).is_file() {
        return Err("there is no such file".into());
    }
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "format=duration:stream=codec_type,codec_name,width,height,avg_frame_rate,r_frame_rate:stream_tags=language,title", "-of", "json", path])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|_| "ffprobe and ffmpeg are needed to play videos, and ffprobe is not installed".to_string())?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).map_err(|_| "ffprobe could not read it".to_string())?;
    let streams = v["streams"].as_array().cloned().unwrap_or_default();
    let video = streams.iter().find(|s| s["codec_type"] == "video" && s["width"].as_u64().unwrap_or(0) > 0).ok_or("it has no pictures")?;
    let source = (video["width"].as_u64().unwrap_or(0) as u32, video["height"].as_u64().unwrap_or(0) as u32);
    let rate = |s: &str| {
        let (a, b) = s.split_once('/').unwrap_or((s, "1"));
        let (a, b) = (a.parse::<f64>().unwrap_or(0.0), b.parse::<f64>().unwrap_or(1.0));
        if b > 0.0 { a / b } else { 0.0 }
    };
    let mut fps = rate(video["avg_frame_rate"].as_str().unwrap_or("0/1"));
    if !(1.0..=240.0).contains(&fps) {
        fps = rate(video["r_frame_rate"].as_str().unwrap_or("0/1"));
    }
    if !(1.0..=240.0).contains(&fps) {
        fps = 30.0;
    }
    let duration = v["format"]["duration"].as_str().and_then(|d| d.parse::<f64>().ok()).unwrap_or(0.0);
    let has_sound = streams.iter().any(|s| s["codec_type"] == "audio");
    // What a track calls itself: its title, its language, or its number.
    let name = |s: &serde_json::Value, k: usize| {
        let tag = |n: &str| s["tags"][n].as_str().filter(|x| !x.is_empty()).map(str::to_owned);
        match (tag("title"), tag("language")) {
            (Some(t), Some(l)) if !t.to_lowercase().contains(&l.to_lowercase()) => format!("{t} ({l})"),
            (Some(t), _) => t,
            (None, Some(l)) => l,
            (None, None) => format!("Track {}", k + 1),
        }
    };
    let audio: Vec<String> = streams.iter().filter(|s| s["codec_type"] == "audio").enumerate().map(|(k, s)| name(s, k)).collect();
    const WORDS: &[&str] = &["subrip", "ass", "ssa", "mov_text", "webvtt", "text", "srt"];
    let subtitles: Vec<(u32, String)> = streams
        .iter()
        .filter(|s| s["codec_type"] == "subtitle")
        .enumerate()
        .filter(|(_, s)| WORDS.contains(&s["codec_name"].as_str().unwrap_or("")))
        .map(|(si, s)| (si as u32, name(s, si)))
        .collect();
    // Fitted into the largest size, never made bigger, and even (what most decoders' scalers like).
    let k = (max.0 as f64 / source.0 as f64).min(max.1 as f64 / source.1 as f64).min(1.0);
    let even = |x: f64| ((x.round() as u32) & !1).max(2);
    let (width, height) = (even(source.0 as f64 * k), even(source.1 as f64 * k));
    let decoder = choose(path, width, height);
    eprintln!("video  · {path}: {}×{} at {fps:.2} a second, decoded at {width}×{height} by {decoder:?}", source.0, source.1);
    Ok(Opened { path: path.to_owned(), duration, width, height, source, fps, has_sound, decoder, audio, subtitles })
}

/// The live source its pictures are shown through (`stream:video`): each one
/// handed over is the frame to show, NV12 at the size it is decoded at, made
/// colour on the card as the video's own size says (BT.709 from 720 rows up).
fn show(o: &Opened) -> Result<Sender<Vec<u8>>, String> {
    use crate::stream::{self, Colour, Feed, Kind, Opening};
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    let (w, h) = (o.width, o.height);
    let colour = Colour::guess(o.source.1);
    let said = format!("{}, {w}×{h}", o.path);
    let run = move |p: &stream::Producer| -> Result<(), String> {
        p.colour(colour);
        p.started(&said);
        loop {
            match rx.recv_timeout(Duration::from_millis(250)) {
                Ok(nv12) => {
                    if !p.send(Kind::Nv12, w, h, nv12) {
                        return Ok(());
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) if !p.closed() => {}
                Err(_) => return Ok(()),
            }
        }
    };
    stream::open(STREAM, Opening { feed: Feed::Produce { capture: "video", run: Box::new(run) }, colour: Some(colour), tell: Box::new(|_| {}) })?;
    Ok(tx)
}

fn ffmpeg(args: &[String]) -> Result<Child, String> {
    Command::new("ffmpeg")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "ffmpeg is needed to play videos, and it is not installed".to_string())
}

/// The pictures, from `from` on: one every 1/fps of a second, each `width × height`, NV12.
fn pictures(o: &Opened, from: f64, choice: Choice, tx: SyncSender<(f64, Vec<u8>)>, stop: Arc<AtomicBool>, done: Arc<AtomicBool>) -> Result<Arc<Mutex<Child>>, String> {
    let (before, mut filter) = o.decoder.args(o.width, o.height, o.fps);
    let mut args: Vec<String> = vec!["-nostdin".into(), "-v".into(), "error".into()];
    args.extend(before);
    // Subtitles drawn into the pictures, at the size they are decoded at. The file goes to ffmpeg's filter by a name of
    // ours (a link to it in the runtime folder): a path with a colon, a quote or a comma in it would otherwise have to
    // be escaped twice over. `-copyts` keeps the video's own times after a seek, which is what the subtitles are timed by.
    let subs = choice.subtitle.and_then(|s| o.subtitles.get(s)).and_then(|(si, _)| subtitle_link(&o.path).map(|l| (*si, l)));
    if let Some((si, link)) = &subs {
        filter = format!("{filter},subtitles=filename={}:si={si},format=nv12", link.display());
        args.push("-copyts".into());
    }
    args.extend(["-ss", &format!("{from:.3}"), "-i", &o.path, "-map", "0:v:0", "-an", "-sn", "-vf", &filter, "-f", "rawvideo", "-"].iter().map(|s| s.to_string()));
    let mut child = ffmpeg(&args)?;
    let mut out = child.stdout.take().ok_or("ffmpeg gave no output")?;
    let size = o.width as usize * o.height as usize * 3 / 2;
    let fps = o.fps;
    std::thread::Builder::new()
        .name("video-pictures".into())
        .spawn(move || {
            let mut k = 0u64;
            loop {
                let mut buf = vec![0u8; size];
                if stop.load(Ordering::Relaxed) || out.read_exact(&mut buf).is_err() {
                    break;
                }
                if tx.send((from + k as f64 / fps, buf)).is_err() {
                    break;
                }
                k += 1;
            }
            done.store(true, Ordering::Relaxed);
        })
        .map_err(|e| e.to_string())?;
    Ok(Arc::new(Mutex::new(child)))
}

/// The sound, from `from` on, into the feed as fast as it takes it (it holds
/// `SOUND_AHEAD` seconds), made as loud as `gain` says on the way.
fn sounds(o: &Opened, from: f64, choice: Choice, feed: Arc<Feed>, gain: Arc<AtomicU32>, stop: Arc<AtomicBool>) -> Result<Arc<Mutex<Child>>, String> {
    let rate = RATE.to_string();
    let track = format!("0:a:{}", choice.audio);
    let mut args: Vec<String> = ["-nostdin", "-v", "error", "-ss", &format!("{from:.3}"), "-i", &o.path, "-map", &track, "-vn", "-sn", "-ac", "2", "-ar", &rate]
        .iter()
        .map(|s| s.to_string())
        .collect();
    // Faster or slower at the same pitch: `atempo` takes 0.5 to 2 at a time, so a speed past them is two of it.
    if (choice.speed - 1.0).abs() > 1e-3 {
        args.extend(["-af".to_string(), atempo(choice.speed)]);
    }
    args.extend(["-f", "s16le", "-"].iter().map(|s| s.to_string()));
    let mut child = ffmpeg(&args)?;
    let mut out = child.stdout.take().ok_or("ffmpeg gave no output")?;
    std::thread::Builder::new()
        .name("video-sound".into())
        .spawn(move || {
            let mut buf = vec![0u8; 4096];
            // What has come and not been handed over: a read may end inside a frame.
            let mut bytes: Vec<u8> = Vec::new();
            let mut samples: Vec<i16> = Vec::new();
            'reading: loop {
                let n = match out.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                bytes.extend_from_slice(&buf[..n]);
                // Whole frames only: left and right, two bytes each.
                let whole = bytes.len() & !3;
                let g = gain.load(Ordering::Relaxed) as f32 / 1000.0;
                samples.clear();
                samples.extend(bytes[..whole].chunks_exact(2).map(|b| (i16::from_le_bytes([b[0], b[1]]) as f32 * g).clamp(-32768.0, 32767.0) as i16));
                bytes.drain(..whole);
                let mut given = 0;
                while given * 2 < samples.len() {
                    if stop.load(Ordering::Relaxed) || feed.closed() {
                        break 'reading;
                    }
                    let took = feed.push(&samples[given * 2..]);
                    given += took;
                    if took == 0 {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
            }
            // No more is coming: the mixer ends it once what it holds has sounded.
            feed.close();
        })
        .map_err(|e| e.to_string())?;
    Ok(Arc::new(Mutex::new(child)))
}

/// ffmpeg's `atempo` for a speed: as many of it as it takes, each between 0.5 and 2.
fn atempo(speed: f64) -> String {
    let mut left = speed.clamp(0.25, 4.0);
    let mut parts = Vec::new();
    while left > 2.0 {
        parts.push("atempo=2".to_string());
        left /= 2.0;
    }
    while left < 0.5 {
        parts.push("atempo=0.5".to_string());
        left /= 0.5;
    }
    parts.push(format!("atempo={left:.4}"));
    parts.join(",")
}

/// A name for the file with nothing in it that ffmpeg's filters would read as their own: a link to it in the runtime folder.
fn subtitle_link(path: &str) -> Option<std::path::PathBuf> {
    let dir = std::path::PathBuf::from(std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| std::env::temp_dir().to_string_lossy().into_owned())).join("pleamar").join("video");
    std::fs::create_dir_all(&dir).ok()?;
    let link = dir.join(format!("{}.subs", std::process::id()));
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(std::fs::canonicalize(path).ok()?, &link).ok()?;
    Some(link)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_video_is_fitted_into_the_size_asked_and_never_made_bigger() {
        let fit = |source: (u32, u32), max: (u32, u32)| {
            let k = (max.0 as f64 / source.0 as f64).min(max.1 as f64 / source.1 as f64).min(1.0);
            let even = |x: f64| ((x.round() as u32) & !1).max(2);
            (even(source.0 as f64 * k), even(source.1 as f64 * k))
        };
        assert_eq!(fit((3840, 2160), (1920, 1080)), (1920, 1080));
        assert_eq!(fit((640, 360), (1920, 1080)), (640, 360));
        assert_eq!(fit((1080, 1920), (1920, 1080)), (608, 1080));
    }

    #[test]
    fn a_speed_is_made_of_atempos_ffmpeg_takes() {
        assert_eq!(atempo(1.5), "atempo=1.5000");
        assert_eq!(atempo(3.0), "atempo=2,atempo=1.5000");
        assert_eq!(atempo(0.25), "atempo=0.5,atempo=0.5000");
    }
}
