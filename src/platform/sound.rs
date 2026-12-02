//! Sound a scene makes itself: a jump, a coin, a tune under a game.
//!
//! One mixer for the whole program, on its own thread. It opens one stream to
//! the sound server —PulseAudio's protocol, which PipeWire speaks too— the
//! first time something is asked to sound, mixes there whatever is playing
//! each time the server asks for more, and lets the stream go after a few
//! seconds of silence: a scene that makes no sound holds nothing open.
//!
//! What it plays: a WAV or an Ogg Vorbis file, read once and kept, and tones
//! made here —a wave, from one pitch to another, with its rise and its fall—,
//! which is most of what a small game needs and wants no files. And a sound
//! that arrives as it plays (`feed`): samples handed over a little at a time,
//! which says how many of them have sounded —the clock a video keeps to—.
//!
//! Where it goes: on Linux, the sound server, spoken to directly; on Windows,
//! WASAPI through `cpal`, which converts what is sent to what the device takes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
#[cfg(target_os = "linux")]
use std::sync::mpsc::TryRecvError;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What everything is mixed at, and sent as: two channels of 16 bits.
const RATE: u32 = 48_000;
/// How much sound waits in the server's buffer: what is heard comes that
/// long after it is asked for, at most.
const LATENCY: Duration = Duration::from_millis(40);
/// With nothing sounding for this long, the stream is closed.
const IDLE: Duration = Duration::from_secs(4);
/// The longest tone, and how many things sound at once at most: one more
/// takes the place of the one that started first.
const LONGEST_TONE: f32 = 10.0;
const VOICES: usize = 48;
/// The longest a sound can be told to wait, and how many may wait at once:
/// a tune is its notes asked for all together, each with its own delay.
const LONGEST_DELAY: f32 = 60.0;
const WAITING: usize = 4096;

/// A sound, read: two channels interleaved, at its own rate.
pub struct Clip {
    rate: u32,
    samples: Vec<i16>,
}

/// How a sound is played.
#[derive(Clone, Copy)]
pub struct How {
    /// 1 is as it is.
    pub volume: f32,
    /// 1 is as it is; 2, an octave up and half as long.
    pub pitch: f32,
    /// −1 all to the left, 1 all to the right.
    pub pan: f32,
    pub repeats: bool,
    /// Seconds to wait before it starts, counted by the mixer's own clock: the
    /// notes of a tune asked for at once are each where they belong, to the
    /// sample, however late the frame that asked for them was.
    pub delay: f32,
}

impl Default for How {
    fn default() -> How {
        How { volume: 1.0, pitch: 1.0, pan: 0.0, repeats: false, delay: 0.0 }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Wave {
    Sine,
    Square,
    Saw,
    Triangle,
    Noise,
}

/// A tone made here: `wave`, from `from` Hz to `to` Hz over `seconds`, rising
/// in `attack` and falling in `release`.
pub struct Tone {
    pub wave: Wave,
    pub from: f32,
    pub to: f32,
    pub seconds: f32,
    pub attack: f32,
    pub release: f32,
    /// Of a square wave: how much of each turn it is up (0.5, an even one).
    pub duty: f32,
}

/// A sound that arrives as it plays: two channels interleaved, at `rate`, handed over
/// with `push` and taken by the mixer as it sounds. What it has taken is `played`:
/// the clock of whatever goes with it (a video's pictures). When nothing has come
/// in time it is silent, and goes on from where it was when more comes.
/// (Nothing feeds one yet: see `feed`.)
#[allow(dead_code)]
pub struct Feed {
    rate: u32,
    ring: Mutex<std::collections::VecDeque<i16>>,
    /// The most frames it holds: what is pushed beyond that is not taken.
    room: usize,
    played: std::sync::atomic::AtomicU64,
    /// Nothing more is coming (`close`), or it was stopped: it ends once what it holds has sounded.
    closed: std::sync::atomic::AtomicBool,
}

#[allow(dead_code)]
impl Feed {
    /// Hands over frames (left, right, left, right…); answers how many it took,
    /// fewer than given when it is full (the rest are to be given again later).
    pub fn push(&self, stereo: &[i16]) -> usize {
        let mut ring = self.ring.lock().unwrap();
        let frames = (stereo.len() / 2).min(self.room.saturating_sub(ring.len() / 2));
        ring.extend(&stereo[..frames * 2]);
        frames
    }

    /// How many frames have sounded since it started, at its own rate.
    pub fn played(&self) -> u64 {
        self.played.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// How many are waiting to sound.
    pub fn queued(&self) -> usize {
        self.ring.lock().unwrap().len() / 2
    }

    /// No more is coming: it ends when what it holds has sounded.
    pub fn close(&self) {
        self.closed.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether it is closed, or was stopped (`sound::stop`): the one feeding it can stop too.
    pub fn closed(&self) -> bool {
        self.closed.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Copies the first `frames` it holds (or as many as there are) after what `into` has.
    fn peek(&self, frames: usize, into: &mut Vec<i16>) {
        let ring = self.ring.lock().unwrap();
        into.extend(ring.iter().take(frames * 2));
    }

    fn consume(&self, frames: usize) {
        let mut ring = self.ring.lock().unwrap();
        let n = (frames * 2).min(ring.len());
        ring.drain(..n);
        self.played.fetch_add((n / 2) as u64, std::sync::atomic::Ordering::Relaxed);
    }
}

/// What a voice plays: a sound read whole, or one that arrives as it plays.
enum Source {
    Clip(Arc<Clip>),
    Feed(Arc<Feed>),
}

enum Order {
    Play(u32, Source, How),
    /// `None`: everything.
    Stop(Option<u32>),
    Volume(f32),
}

struct Voice {
    id: u32,
    source: Source,
    /// Where it is in the clip, in its frames, and how many it moves on for each one sent.
    at: f64,
    step: f64,
    left: f32,
    right: f32,
    repeats: bool,
    /// Frames still to wait before it starts.
    wait: usize,
}

struct Mixer {
    orders: Sender<Order>,
    next: u32,
    /// What has been read from disk, by its path and when it was written: a
    /// file saved again is read again.
    clips: HashMap<PathBuf, (Option<std::time::SystemTime>, Arc<Clip>)>,
}

static MIXER: Mutex<Option<Mixer>> = Mutex::new(None);

fn with_mixer<T>(f: impl FnOnce(&mut Mixer) -> T) -> T {
    let mut m = MIXER.lock().unwrap();
    let mixer = m.get_or_insert_with(|| {
        let (orders, rx) = std::sync::mpsc::channel();
        let _ = std::thread::Builder::new().name("sound".into()).spawn(move || run(rx));
        Mixer { orders, next: 0, clips: HashMap::new() }
    });
    f(mixer)
}

/// Plays a file. Answers with its number, to stop it by.
pub fn play(path: &Path, how: How) -> Result<u32, String> {
    let written = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let known = with_mixer(|m| m.clips.get(path).filter(|(w, _)| *w == written).map(|(_, c)| c.clone()));
    let clip = match known {
        Some(c) => c,
        None => {
            let c = Arc::new(read(path)?);
            with_mixer(|m| m.clips.insert(path.to_owned(), (written, c.clone())));
            c
        }
    };
    Ok(start(clip, how))
}

/// Reads a file ahead of time, so the first time it sounds it does not wait for the disk.
pub fn load(path: &Path) -> Result<(), String> {
    let written = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    if with_mixer(|m| m.clips.get(path).is_some_and(|(w, _)| *w == written)) {
        return Ok(());
    }
    let c = Arc::new(read(path)?);
    with_mixer(|m| m.clips.insert(path.to_owned(), (written, c)));
    Ok(())
}

/// Plays a tone made here.
pub fn tone(t: &Tone, how: How) -> u32 {
    start(Arc::new(synth(t)), how)
}

/// A sound that arrives as it plays, at `rate` (two channels): answers its number, to stop it
/// by, and where to hand it its samples. It holds up to `seconds` of them. Nothing calls it
/// yet: it is what a video's sound will be played with, and what keeps its pictures in time.
#[allow(dead_code)]
pub fn feed(rate: u32, seconds: f32, how: How) -> (u32, Arc<Feed>) {
    let f = Arc::new(Feed {
        rate: rate.clamp(1000, 384_000),
        ring: Mutex::new(std::collections::VecDeque::new()),
        room: (seconds.clamp(0.05, 60.0) * rate as f32) as usize,
        played: Default::default(),
        closed: Default::default(),
    });
    let id = with_mixer(|m| {
        m.next += 1;
        let _ = m.orders.send(Order::Play(m.next, Source::Feed(f.clone()), how));
        m.next
    });
    (id, f)
}

pub fn stop(id: Option<u32>) {
    if let Some(m) = MIXER.lock().unwrap().as_ref() {
        let _ = m.orders.send(Order::Stop(id));
    }
}

/// How loud everything this program plays is: 1 as it is.
pub fn volume(v: f32) {
    with_mixer(|m| m.orders.send(Order::Volume(v.clamp(0.0, 4.0))).is_ok());
}

fn start(clip: Arc<Clip>, how: How) -> u32 {
    with_mixer(|m| {
        m.next += 1;
        let _ = m.orders.send(Order::Play(m.next, Source::Clip(clip), how));
        m.next
    })
}

// ── reading ───────────────────────────────────────────────────────

fn read(path: &Path) -> Result<Clip, String> {
    let said = |e: String| format!("{}: {e}", path.display());
    let bytes = std::fs::read(path).map_err(|e| said(e.to_string()))?;
    if bytes.starts_with(b"RIFF") {
        wav(&bytes).map_err(|e| said(e.to_owned()))
    } else if bytes.starts_with(b"OggS") {
        vorbis(bytes).map_err(said)
    } else {
        Err(said("neither a WAV nor an Ogg Vorbis file, which are the two it reads".into()))
    }
}

/// A WAV: whole numbers of 8, 16, 24 or 32 bits, or 32 bits with a point.
fn wav(b: &[u8]) -> Result<Clip, &'static str> {
    let u16_at = |k: usize| b.get(k..k + 2).map(|s| u16::from_le_bytes([s[0], s[1]]));
    let u32_at = |k: usize| b.get(k..k + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]));
    if b.get(8..12) != Some(b"WAVE") {
        return Err("it says RIFF but it is not a WAV");
    }
    let (mut format, mut data) = (None, None);
    let mut k = 12;
    while let (Some(name), Some(len)) = (b.get(k..k + 4), u32_at(k + 4)) {
        let body = k + 8;
        let end = (body + len as usize).min(b.len());
        match name {
            b"fmt " => format = Some(body),
            b"data" => data = Some(&b[body..end]),
            _ => {}
        }
        k = body + len as usize + (len as usize & 1);
    }
    let (Some(f), Some(data)) = (format, data) else { return Err("a WAV with no format or no sound in it") };
    let (Some(mut kind), Some(channels), Some(rate), Some(bits)) = (u16_at(f), u16_at(f + 2), u32_at(f + 4), u16_at(f + 14)) else {
        return Err("a WAV cut short");
    };
    // "Extensible": the real kind is further in.
    if kind == 0xfffe {
        kind = u16_at(f + 24).unwrap_or(0);
    }
    let (channels, bytes) = (channels as usize, bits as usize / 8);
    if channels == 0 || rate == 0 || !matches!((kind, bits), (1, 8 | 16 | 24 | 32) | (3, 32)) {
        return Err("a WAV of a kind it does not read: only plain PCM, of 8, 16, 24 or 32 bits");
    }
    let one = |s: &[u8]| -> i16 {
        match (kind, bytes) {
            (1, 1) => (s[0] as i16 - 128) << 8,
            (1, 2) => i16::from_le_bytes([s[0], s[1]]),
            (1, 3) => i16::from_le_bytes([s[1], s[2]]),
            (1, _) => i16::from_le_bytes([s[2], s[3]]),
            _ => (f32::from_le_bytes([s[0], s[1], s[2], s[3]]).clamp(-1.0, 1.0) * 32767.0) as i16,
        }
    };
    let mut samples = Vec::with_capacity(data.len() / (bytes * channels) * 2);
    for frame in data.chunks_exact(bytes * channels) {
        let l = one(&frame[..bytes]);
        // One channel goes to both sides; of more than two, the first two.
        let r = if channels > 1 { one(&frame[bytes..bytes * 2]) } else { l };
        samples.extend([l, r]);
    }
    Ok(Clip { rate, samples })
}

fn vorbis(bytes: Vec<u8>) -> Result<Clip, String> {
    let mut r = lewton::inside_ogg::OggStreamReader::new(std::io::Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let (channels, rate) = (r.ident_hdr.audio_channels as usize, r.ident_hdr.audio_sample_rate);
    if channels == 0 || rate == 0 {
        return Err("an Ogg with no sound in it".into());
    }
    let mut samples = Vec::new();
    while let Some(packet) = r.read_dec_packet_itl().map_err(|e| e.to_string())? {
        for frame in packet.chunks_exact(channels) {
            samples.extend([frame[0], if channels > 1 { frame[1] } else { frame[0] }]);
        }
    }
    Ok(Clip { rate, samples })
}

/// A tone, worked out sample by sample.
fn synth(t: &Tone) -> Clip {
    let seconds = t.seconds.clamp(0.005, LONGEST_TONE);
    let n = (seconds * RATE as f32) as usize;
    let (attack, release) = (t.attack.clamp(0.0, seconds), t.release.clamp(0.0, seconds));
    let mut samples = Vec::with_capacity(n * 2);
    let mut phase = 0.0f32;
    // Noise: a new level at each turn of the pitch, so a low one rumbles and a high one hisses.
    let (mut seed, mut level, mut turn) = (0x2545f491u32, 0.0f32, 1.0f32);
    for k in 0..n {
        let at = k as f32 / RATE as f32;
        let along = k as f32 / n.max(1) as f32;
        // The pitch slides evenly as the ear hears it: by ratio, not by hertz.
        let hz = if t.from > 0.0 && t.to > 0.0 { t.from * (t.to / t.from).powf(along) } else { t.from.max(1.0) };
        phase = (phase + hz / RATE as f32).fract();
        let v = match t.wave {
            Wave::Sine => (phase * std::f32::consts::TAU).sin(),
            Wave::Square => if phase < t.duty.clamp(0.05, 0.95) { 0.7 } else { -0.7 },
            Wave::Saw => (phase * 2.0 - 1.0) * 0.8,
            Wave::Triangle => 1.0 - 4.0 * (phase - 0.5).abs(),
            Wave::Noise => {
                turn += hz * 8.0 / RATE as f32;
                if turn >= 1.0 {
                    turn -= turn.floor();
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    level = (seed >> 8) as f32 / 8_388_608.0 - 1.0;
                }
                level
            }
        };
        let rise = if attack > 0.0 { (at / attack).min(1.0) } else { 1.0 };
        let fall = if release > 0.0 { ((seconds - at) / release).min(1.0) } else { 1.0 };
        let s = (v * rise * fall * 0.6 * 32767.0) as i16;
        samples.extend([s, s]);
    }
    Clip { rate: RATE, samples }
}

// ── mixing ────────────────────────────────────────────────────────

/// The mixer's thread: asleep until something is asked to sound, then a
/// stream to the server for as long as there is something to play.
fn run(orders: Receiver<Order>) {
    let mut voices: Vec<Voice> = Vec::new();
    let mut loud = 1.0f32;
    let mut failed = false;
    loop {
        // Nothing sounds: wait for an order, however long it takes.
        if voices.is_empty() {
            match orders.recv() {
                Ok(o) => take(&mut voices, &mut loud, o),
                Err(_) => return,
            }
            continue;
        }
        if let Err(e) = stream(&orders, &mut voices, &mut loud) {
            // Said once: a machine with no sound server asks for it again at every jump.
            if !std::mem::replace(&mut failed, true) {
                eprintln!("sound  · {e}: nothing will be heard");
            }
            voices.clear();
        }
    }
}

fn take(voices: &mut Vec<Voice>, loud: &mut f32, o: Order) {
    match o {
        Order::Play(id, source, how) => {
            let rate = match &source {
                Source::Clip(clip) if clip.samples.len() < 2 => return,
                Source::Clip(clip) => clip.rate,
                Source::Feed(f) => f.rate,
            };
            let wait = (how.delay.clamp(0.0, LONGEST_DELAY) * RATE as f32) as usize;
            // Only what sounds counts towards the voices; what waits, towards its own limit.
            if wait == 0 && voices.iter().filter(|v| v.wait == 0).count() >= VOICES {
                if let Some(first) = voices.iter().position(|v| v.wait == 0) {
                    end(voices.remove(first));
                }
            }
            if wait > 0 && voices.iter().filter(|v| v.wait > 0).count() >= WAITING {
                return;
            }
            // The same loudness whichever side it is on: what one loses the other gains.
            let angle = (how.pan.clamp(-1.0, 1.0) + 1.0) * std::f32::consts::FRAC_PI_4;
            let v = how.volume.clamp(0.0, 4.0) * std::f32::consts::SQRT_2;
            voices.push(Voice { id, at: 0.0, step: rate as f64 / RATE as f64 * how.pitch.clamp(0.05, 16.0) as f64, left: v * angle.cos(), right: v * angle.sin(), repeats: how.repeats, wait, source });
        }
        Order::Stop(Some(id)) => voices.extract_if(.., |v| v.id == id).for_each(end),
        Order::Stop(None) => voices.drain(..).for_each(end),
        Order::Volume(v) => *loud = v,
    }
}

/// A voice that stops sounding: a sound arriving is told, so whoever feeds it stops too.
fn end(v: Voice) {
    if let Source::Feed(f) = &v.source {
        f.close();
    }
}

/// Fills `out` (bytes: left and right, 16 bits each) with what is sounding.
fn mix(voices: &mut Vec<Voice>, loud: f32, out: &mut [u8]) {
    let mut sum = vec![(0.0f32, 0.0f32); out.len() / 4];
    let mut window: Vec<i16> = Vec::new();
    for v in voices.iter_mut() {
        // What waits starts inside this stretch, or does not sound in it at all.
        let skip = v.wait.min(sum.len());
        v.wait -= skip;
        let stretch = &mut sum[skip..];
        match &v.source {
            Source::Clip(clip) => {
                let frames = clip.samples.len() / 2;
                let s = &clip.samples;
                for (l, r) in stretch.iter_mut() {
                    if v.at >= frames as f64 {
                        if !v.repeats {
                            break;
                        }
                        v.at %= frames as f64;
                    }
                    // Between one sample and the next, in proportion.
                    let k = v.at as usize;
                    let next = if k + 1 < frames { k + 1 } else if v.repeats { 0 } else { k };
                    let f = (v.at - k as f64) as f32;
                    *l += (s[k * 2] as f32 * (1.0 - f) + s[next * 2] as f32 * f) * v.left;
                    *r += (s[k * 2 + 1] as f32 * (1.0 - f) + s[next * 2 + 1] as f32 * f) * v.right;
                    v.at += v.step;
                }
            }
            // What has come so far, as far as this stretch reaches (and one more frame, to
            // lean on between two); what it got through is taken out after.
            Source::Feed(feed) => {
                window.clear();
                feed.peek((v.at + stretch.len() as f64 * v.step) as usize + 2, &mut window);
                let frames = window.len() / 2;
                let last = feed.closed();
                let s = &window;
                for (l, r) in stretch.iter_mut() {
                    let k = v.at as usize;
                    // Nothing more yet: silence until it comes, from where it was. Its last
                    // frame waits for the next one to lean on, unless no more is coming.
                    if k + 1 >= frames && !(last && k < frames) {
                        break;
                    }
                    let next = (k + 1).min(frames - 1);
                    let f = (v.at - k as f64) as f32;
                    *l += (s[k * 2] as f32 * (1.0 - f) + s[next * 2] as f32 * f) * v.left;
                    *r += (s[k * 2 + 1] as f32 * (1.0 - f) + s[next * 2 + 1] as f32 * f) * v.right;
                    v.at += v.step;
                }
                let used = (v.at as usize).min(frames);
                feed.consume(used);
                v.at -= used as f64;
            }
        }
    }
    // Too many at once does not crackle: past three quarters it is eased into the top.
    let ease = |x: f32| {
        let x = x * loud / 32767.0;
        let soft = if x.abs() <= 0.75 { x } else { x.signum() * (0.75 + 0.25 * ((x.abs() - 0.75) / 0.25).tanh()) };
        (soft * 32767.0) as i16
    };
    for (frame, (l, r)) in out.chunks_exact_mut(4).zip(sum) {
        frame[..2].copy_from_slice(&ease(l).to_le_bytes());
        frame[2..].copy_from_slice(&ease(r).to_le_bytes());
    }
    voices.retain(|v| match &v.source {
        Source::Clip(clip) => v.repeats || v.wait > 0 || v.at < (clip.samples.len() / 2) as f64,
        Source::Feed(f) => !f.closed() || f.queued() > 0,
    });
}

/// One stream to the server, fed each time it asks, until there has been
/// nothing to play for a while.
#[cfg(target_os = "linux")]
fn stream(orders: &Receiver<Order>, voices: &mut Vec<Voice>, loud: &mut f32) -> Result<(), String> {
    use pulseaudio::protocol::{self, Command};
    use std::io::BufReader;
    use std::os::unix::net::UnixStream;
    let said = |e: protocol::ProtocolError| e.to_string();
    let path = pulseaudio::socket_path_from_env().ok_or("no sound server")?;
    let mut sock = BufReader::new(UnixStream::connect(path).map_err(|e| e.to_string())?);
    let cookie = pulseaudio::cookie_path_from_env().and_then(|p| std::fs::read(p).ok()).unwrap_or_default();
    let auth = protocol::AuthParams { version: protocol::MAX_VERSION, supports_shm: false, supports_memfd: false, cookie };
    protocol::write_command_message(sock.get_mut(), 0, &Command::Auth(auth), protocol::MAX_VERSION).map_err(said)?;
    let (_, reply) = protocol::read_reply_message::<protocol::AuthReply>(&mut sock, protocol::MAX_VERSION).map_err(said)?;
    let version = protocol::MAX_VERSION.min(reply.version);
    let mut props = protocol::Props::new();
    props.set(protocol::Prop::ApplicationName, c"pleamar".to_owned());
    protocol::write_command_message(sock.get_mut(), 1, &Command::SetClientName(props), version).map_err(said)?;
    protocol::read_reply_message::<protocol::SetClientNameReply>(&mut sock, version).map_err(said)?;

    let wanted = (RATE as f32 * 4.0 * LATENCY.as_secs_f32()) as u32 & !3;
    let mut props = protocol::Props::new();
    props.set(protocol::Prop::MediaName, c"scene".to_owned());
    let params = protocol::PlaybackStreamParams {
        sample_spec: protocol::SampleSpec { format: protocol::SampleFormat::S16Le, channels: 2, sample_rate: RATE },
        channel_map: protocol::ChannelMap::stereo(),
        cvolume: Some(protocol::ChannelVolume::norm(2)),
        sink_name: Some(protocol::DEFAULT_SINK.to_owned()),
        buffer_attr: protocol::stream::BufferAttr { target_length: wanted, pre_buffering: 0, minimum_request_length: wanted / 4, ..Default::default() },
        flags: protocol::stream::StreamFlags { adjust_latency: true, ..Default::default() },
        props,
        ..Default::default()
    };
    protocol::write_command_message(sock.get_mut(), 2, &Command::CreatePlaybackStream(params), version).map_err(said)?;
    let (_, info) = protocol::read_reply_message::<protocol::CreatePlaybackStreamReply>(&mut sock, version).map_err(said)?;

    let mut buffer: Vec<u8> = Vec::new();
    let mut quiet_since: Option<Instant> = None;
    let mut send = |sock: &mut BufReader<UnixStream>, voices: &mut Vec<Voice>, loud: &mut f32, length: usize| -> Result<bool, String> {
        loop {
            match orders.try_recv() {
                Ok(o) => take(voices, loud, o),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(false),
            }
        }
        // Silence is sent too —the server would otherwise count it as a
        // stall—, but not for ever.
        match (voices.is_empty(), quiet_since) {
            (false, _) => quiet_since = None,
            (true, None) => quiet_since = Some(Instant::now()),
            (true, Some(t)) if t.elapsed() > IDLE => return Ok(false),
            _ => {}
        }
        buffer.clear();
        buffer.resize(length & !3, 0);
        mix(voices, *loud, &mut buffer);
        protocol::write_memblock(sock.get_mut(), info.channel, &buffer, 0).map_err(said)?;
        Ok(true)
    };
    if !send(&mut sock, voices, loud, info.requested_bytes as usize)? {
        return Ok(());
    }
    loop {
        let (_, message) = protocol::read_command_message(&mut sock, version).map_err(said)?;
        match message {
            Command::Request(r) if r.channel == info.channel => {
                if !send(&mut sock, voices, loud, r.length as usize)? {
                    return Ok(());
                }
            }
            Command::Error(e) => return Err(format!("the sound server said {e:?}")),
            _ => {}
        }
    }
}

/// The same through WASAPI (`cpal`): the device asks on a thread of its own, which mixes there;
/// this one hands it the orders, and lets it go after a while with nothing to play. Asked for
/// what everything is mixed at (48 kHz, two channels of 16 bits): Windows converts it to what
/// the device takes.
#[cfg(windows)]
fn stream(orders: &Receiver<Order>, voices: &mut Vec<Voice>, loud: &mut f32) -> Result<(), String> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use std::sync::mpsc::RecvTimeoutError;
    let device = cpal::default_host().default_output_device().ok_or("there is no sound output")?;
    let config = cpal::StreamConfig { channels: 2, sample_rate: RATE, buffer_size: cpal::BufferSize::Fixed((RATE as f32 * LATENCY.as_secs_f32() / 2.0) as u32) };
    let shared = Arc::new(Mutex::new((std::mem::take(voices), *loud)));
    let failed: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let build = |config: cpal::StreamConfig| {
        let (mixing, broke) = (shared.clone(), failed.clone());
        let mut bytes: Vec<u8> = Vec::new();
        device.build_output_stream::<i16, _, _>(
            config,
            move |data: &mut [i16], _| {
                bytes.clear();
                bytes.resize(data.len() * 2, 0);
                let mut m = mixing.lock().unwrap();
                let (voices, loud) = &mut *m;
                mix(voices, *loud, &mut bytes);
                drop(m);
                for (d, b) in data.iter_mut().zip(bytes.chunks_exact(2)) {
                    *d = i16::from_le_bytes([b[0], b[1]]);
                }
            },
            move |e| {
                broke.lock().unwrap().get_or_insert(e.to_string());
            },
            Some(Duration::from_secs(5)),
        )
    };
    // A device that will not take the size asked for takes its own.
    let made = build(config.clone()).or_else(|_| build(cpal::StreamConfig { buffer_size: cpal::BufferSize::Default, ..config }));
    let give_back = |voices: &mut Vec<Voice>, loud: &mut f32| {
        let mut m = shared.lock().unwrap();
        *voices = std::mem::take(&mut m.0);
        *loud = m.1;
    };
    let out = match made {
        Ok(s) => s,
        Err(e) => {
            give_back(voices, loud);
            return Err(e.to_string());
        }
    };
    if let Err(e) = out.play() {
        give_back(voices, loud);
        return Err(e.to_string());
    }
    let mut quiet_since: Option<Instant> = None;
    let result = loop {
        match orders.recv_timeout(Duration::from_millis(250)) {
            Ok(o) => {
                let mut m = shared.lock().unwrap();
                let (voices, loud) = &mut *m;
                take(voices, loud, o);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break Ok(()),
        }
        if let Some(e) = failed.lock().unwrap().take() {
            break Err(e);
        }
        let empty = shared.lock().unwrap().0.is_empty();
        match (empty, quiet_since) {
            (false, _) => quiet_since = None,
            (true, None) => quiet_since = Some(Instant::now()),
            (true, Some(t)) if t.elapsed() > IDLE => break Ok(()),
            _ => {}
        }
    };
    drop(out);
    give_back(voices, loud);
    result
}

#[cfg(not(any(target_os = "linux", windows)))]
fn stream(_: &Receiver<Order>, _: &mut Vec<Voice>, _: &mut f32) -> Result<(), String> {
    let _ = (LATENCY, IDLE, mix as fn(&mut Vec<Voice>, f32, &mut [u8]));
    Err("playing sound is not written for this system yet".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wav_is_read_whatever_its_bits() {
        let mut b = Vec::new();
        b.extend(b"RIFF\0\0\0\0WAVEfmt ");
        b.extend(16u32.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(22050u32.to_le_bytes());
        b.extend(22050u32.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(8u16.to_le_bytes());
        b.extend(b"data");
        b.extend(3u32.to_le_bytes());
        b.extend([128u8, 255, 0]);
        let c = wav(&b).unwrap();
        assert_eq!(c.rate, 22050);
        // One channel, to both sides.
        assert_eq!(c.samples, vec![0, 0, 127 << 8, 127 << 8, -128 << 8, -128 << 8]);
        assert!(wav(b"RIFF\0\0\0\0AVI ").is_err());
    }

    #[test]
    fn an_ogg_is_read_if_this_machine_has_one() {
        // The desktop's own sounds, where there are any: without them, nothing to check.
        let path = Path::new("/usr/share/sounds/freedesktop/stereo/bell.oga");
        if path.is_file() {
            let c = read(path).unwrap();
            assert!(c.rate >= 8000 && c.samples.len() > 2000 && c.samples.len() % 2 == 0);
            assert!(c.samples.iter().any(|s| s.abs() > 500));
        }
        assert!(read(Path::new("/nowhere/at-all.ogg")).is_err());
    }

    #[test]
    fn a_tone_lasts_what_it_says_and_ends_in_silence() {
        let c = synth(&Tone { wave: Wave::Square, from: 440.0, to: 880.0, seconds: 0.1, attack: 0.005, release: 0.03, duty: 0.5 });
        assert_eq!(c.samples.len(), 4800 * 2);
        assert_eq!(c.samples[0], 0);
        assert!(c.samples[c.samples.len() - 2].abs() < 200);
        assert!(c.samples.iter().any(|s| s.abs() > 8000));
    }

    #[test]
    fn what_is_mixed_ends_and_what_repeats_goes_on() {
        let clip = Arc::new(Clip { rate: RATE, samples: vec![1000; 8] });
        let mut voices = Vec::new();
        let mut loud = 1.0;
        take(&mut voices, &mut loud, Order::Play(1, Source::Clip(clip.clone()), How::default()));
        take(&mut voices, &mut loud, Order::Play(2, Source::Clip(clip), How { repeats: true, ..Default::default() }));
        let mut out = vec![0u8; 4 * 6];
        mix(&mut voices, loud, &mut out);
        // The first four frames, both; the last two, only the one that repeats.
        let first = i16::from_le_bytes([out[0], out[1]]);
        let last = i16::from_le_bytes([out[20], out[21]]);
        assert!(first > last && last > 0);
        assert_eq!(voices.len(), 1);
        take(&mut voices, &mut loud, Order::Stop(None));
        assert!(voices.is_empty());
    }

    #[test]
    fn what_is_told_to_wait_starts_on_its_sample_and_takes_no_voice() {
        let clip = Arc::new(Clip { rate: RATE, samples: vec![1000; 8] });
        let mut voices = Vec::new();
        let mut loud = 1.0;
        // Three frames late: silence, then its four frames, then silence again.
        take(&mut voices, &mut loud, Order::Play(1, Source::Clip(clip.clone()), How { delay: 3.0 / RATE as f32, ..Default::default() }));
        let mut out = vec![0u8; 4 * 5];
        mix(&mut voices, loud, &mut out);
        let at = |out: &[u8], k: usize| i16::from_le_bytes([out[k * 4], out[k * 4 + 1]]);
        assert_eq!((at(&out, 0), at(&out, 2)), (0, 0));
        assert!(at(&out, 3) > 0 && at(&out, 4) > 0);
        mix(&mut voices, loud, &mut out);
        assert!(at(&out, 1) > 0 && at(&out, 2) == 0);
        assert!(voices.is_empty());
        // A whole tune waiting does not push out what is sounding.
        for id in 0..VOICES as u32 {
            take(&mut voices, &mut loud, Order::Play(id, Source::Clip(clip.clone()), How { repeats: true, ..Default::default() }));
        }
        for id in 100..300 {
            take(&mut voices, &mut loud, Order::Play(id, Source::Clip(clip.clone()), How { delay: 1.0, ..Default::default() }));
        }
        assert_eq!(voices.len(), VOICES + 200);
        assert!(voices.iter().any(|v| v.id == 0));
    }

    fn fed(rate: u32, seconds: f32) -> Arc<Feed> {
        Arc::new(Feed { rate, ring: Mutex::new(Default::default()), room: (seconds * rate as f32) as usize, played: Default::default(), closed: Default::default() })
    }

    #[test]
    fn a_sound_that_arrives_plays_what_came_waits_for_more_and_counts_what_sounded() {
        let at = |out: &[u8], k: usize| i16::from_le_bytes([out[k * 4], out[k * 4 + 1]]);
        let f = fed(RATE, 0.001);
        // It holds what it has room for (48 frames), no more.
        assert_eq!(f.push(&vec![1000; 2 * 100]), 48);
        assert_eq!(f.push(&[1000, 1000]), 0);
        let mut voices = Vec::new();
        let mut loud = 1.0;
        take(&mut voices, &mut loud, Order::Play(1, Source::Feed(f.clone()), How::default()));
        let mut out = vec![0u8; 4 * 40];
        mix(&mut voices, loud, &mut out);
        assert!(at(&out, 0) > 0 && at(&out, 39) > 0);
        assert_eq!(f.played(), 40);
        assert_eq!(f.queued(), 8);
        // Seven more can sound (the last waits for one after it to lean on), then silence: it
        // stays, waiting, and goes on from where it was when more comes.
        mix(&mut voices, loud, &mut out);
        assert!(at(&out, 6) > 0 && at(&out, 7) == 0 && at(&out, 39) == 0);
        assert_eq!((f.played(), voices.len()), (47, 1));
        assert_eq!(f.push(&vec![-1000; 2 * 10]), 10);
        mix(&mut voices, loud, &mut out);
        assert!(at(&out, 0) > 0 && at(&out, 2) < 0);
        // Closed, what it holds sounds to the end and it goes.
        f.close();
        mix(&mut voices, loud, &mut out);
        assert_eq!(f.played(), 58);
        assert!(voices.is_empty());
    }

    #[test]
    fn a_sound_that_arrives_at_another_rate_is_heard_at_its_own_and_a_stop_tells_its_feeder() {
        // At half the rate, each frame given lasts two sent.
        let f = fed(RATE / 2, 1.0);
        f.push(&vec![500; 2 * 100]);
        let mut voices = Vec::new();
        let mut loud = 1.0;
        take(&mut voices, &mut loud, Order::Play(7, Source::Feed(f.clone()), How::default()));
        let mut out = vec![0u8; 4 * 100];
        mix(&mut voices, loud, &mut out);
        assert_eq!(f.played(), 50);
        take(&mut voices, &mut loud, Order::Stop(Some(7)));
        assert!(voices.is_empty() && f.closed());
    }
}
