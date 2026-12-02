//! The microphone, for a scene that declares it (`services: "microphone"`).
//!
//! A capture is opened by a logic (`microphone.open`), and its samples go, on a thread of
//! their own, to what that logic asked for: a WAV file in the scene's folder
//! (`microphone.record`), the input of a program it started (`microphone.pipe`: a
//! speech-to-text that reads 16-bit PCM), and a level for a meter. The logic never sees a
//! sample: it is told how it goes (`on("microphone", …)`), up to 20 times a second.
//!
//! Where the samples come from: on Linux, a record stream of the sound server (the same
//! protocol `audio.level` speaks; the server converts to the rate and channels asked for);
//! on Windows, WASAPI through `cpal`, converted here.
//!
//! Privacy: while any capture is open, the `microphone` service says so (`microphone.on`, for
//! a scene's indicator), and each start and stop is written to the log with whose it is.

use crate::platform::SysValue;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How it is opened: which input (`None`, the system's default), and the samples it gives.
pub struct Options {
    pub device: Option<String>,
    pub rate: u32,
    pub channels: u16,
}

/// An input there is: `id` is what `open` takes.
pub struct Device {
    pub id: String,
    pub name: String,
    pub default: bool,
}

/// What became of a piece of sound handed to a program.
pub enum Piped {
    Sent,
    /// It is not reading fast enough: this piece was left out.
    Dropped,
    /// It is gone, or its input was closed.
    Gone,
}

/// The input of a program: takes 16-bit little-endian samples, interleaved.
pub type Pipe = Box<dyn FnMut(Vec<u8>) -> Piped + Send>;

/// How often the logic is told the level: 20 a second is enough for a meter.
const LEVEL_EVERY: Duration = Duration::from_millis(50);
/// The longest it waits for the system to open the input.
const OPENING: Duration = Duration::from_secs(5);
/// A WAV says its length in 32 bits: a recording stops just short of that.
const WAV_MOST: u64 = u32::MAX as u64 - 64;

/// A recording being written: a WAV whose lengths are filled in when it ends.
pub struct Wav {
    file: std::io::BufWriter<std::fs::File>,
    path: PathBuf,
    rate: u32,
    channels: u16,
    bytes: u64,
}

/// The 44 bytes before the samples of a plain 16-bit WAV. `data` is how many bytes of
/// samples follow (`u32::MAX` when it is not known: a WAV handed to a program as it is made).
pub fn wav_header(rate: u32, channels: u16, data: u32) -> [u8; 44] {
    let mut h = [0u8; 44];
    let block = channels as u32 * 2;
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&data.saturating_add(36).to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes());
    h[22..24].copy_from_slice(&channels.to_le_bytes());
    h[24..28].copy_from_slice(&rate.to_le_bytes());
    h[28..32].copy_from_slice(&(rate * block).to_le_bytes());
    h[32..34].copy_from_slice(&(block as u16).to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data.to_le_bytes());
    h
}

impl Wav {
    pub fn create(path: &Path, rate: u32, channels: u16) -> std::io::Result<Wav> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut file = std::io::BufWriter::new(std::fs::File::create(path)?);
        file.write_all(&wav_header(rate, channels, 0))?;
        Ok(Wav { file, path: path.to_owned(), rate, channels, bytes: 0 })
    }

    /// Samples, as they come. False once it is as long as a WAV can be: it is to be finished.
    pub fn write(&mut self, pcm: &[u8]) -> std::io::Result<bool> {
        let room = WAV_MOST.saturating_sub(self.bytes) as usize;
        let take = pcm.len().min(room) & !1;
        self.file.write_all(&pcm[..take])?;
        self.bytes += take as u64;
        Ok(take == pcm.len())
    }

    pub fn seconds(&self) -> f64 {
        self.bytes as f64 / (self.rate as f64 * self.channels as f64 * 2.0)
    }

    /// Its lengths written where they go: a file any program opens. Answers where it is and how long.
    pub fn finish(mut self) -> std::io::Result<(PathBuf, f64)> {
        let seconds = self.seconds();
        self.file.flush()?;
        let file = self.file.get_mut();
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&wav_header(self.rate, self.channels, self.bytes as u32))?;
        file.flush()?;
        Ok((self.path, seconds))
    }
}

/// From what a device gives (floats, its rate, its channels) to what was asked for (16 bits,
/// another rate, one or two channels), a piece at a time: between one sample and the next in
/// proportion, carrying the last frame of each piece to the next so the joins are smooth.
/// (On Linux the sound server converts: there it is only tested.)
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub struct Convert {
    from_channels: usize,
    to_channels: usize,
    step: f64,
    at: f64,
    /// The frames not yet passed, already in the channels asked for; the first is the last of before.
    frames: Vec<f32>,
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
impl Convert {
    pub fn new(from_rate: u32, from_channels: u16, to_rate: u32, to_channels: u16) -> Convert {
        let to = to_channels.max(1) as usize;
        Convert { from_channels: from_channels.max(1) as usize, to_channels: to, step: from_rate as f64 / to_rate.max(1) as f64, at: 0.0, frames: vec![0.0; to] }
    }

    /// Takes `input` (interleaved, `from_channels`) and adds what it gives to `out`.
    pub fn push(&mut self, input: &[f32], out: &mut Vec<i16>) {
        let (from, to) = (self.from_channels, self.to_channels);
        for f in input.chunks_exact(from) {
            match (from, to) {
                // To one: all of them, together.
                (_, 1) => self.frames.push(f.iter().sum::<f32>() / from as f32),
                // From one to two: the same on both sides.
                (1, _) => self.frames.extend([f[0], f[0]]),
                // Of more than two, the first two.
                _ => self.frames.extend([f[0], f[1]]),
            }
        }
        let n = self.frames.len() / to;
        while self.at + 1.0 < n as f64 {
            let k = self.at as usize;
            let w = (self.at - k as f64) as f32;
            for c in 0..to {
                let v = self.frames[k * to + c] * (1.0 - w) + self.frames[(k + 1) * to + c] * w;
                out.push((v.clamp(-1.0, 1.0) * 32767.0) as i16);
            }
            self.at += self.step;
        }
        // What was passed goes, but for the frame the next piece leans on.
        let done = (self.at as usize).min(n.saturating_sub(1));
        self.frames.drain(..done * to);
        self.at -= done as f64;
    }
}

/// How a capture goes, as it is told.
#[derive(Clone, PartialEq)]
enum State {
    Open,
    Closed,
    Error(String),
}

/// What its samples go to, and what has been told.
struct Sinks {
    wav: Option<Wav>,
    pipe: Option<Pipe>,
    /// The program it pipes to, by the number the logic knows it by.
    piped_to: Option<u32>,
    dropped: u64,
    peak: f32,
    level: f64,
    when: Option<Instant>,
    told: Option<SysValue>,
}

/// One microphone opened by one logic.
pub struct Capture {
    owner: String,
    pub rate: u32,
    pub channels: u16,
    device: Mutex<String>,
    stop: AtomicBool,
    state: Mutex<State>,
    sinks: Mutex<Sinks>,
    /// What the `microphone` service reads of it, apart from `sinks`: (level, recording, piping).
    summary: Mutex<(f64, bool, bool)>,
    tell: Box<dyn Fn(SysValue) + Send + Sync>,
    opened: Instant,
}

/// The captures open now, in the order they were opened: what `microphone.on` says.
static OPEN: Mutex<Vec<Arc<Capture>>> = Mutex::new(Vec::new());

/// Whether anything in the program listens now: what pleamar's own pilot light shows (`gpu::Pilot`).
pub fn listening() -> bool {
    !OPEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_empty()
}

/// Why an output is not opened as an input. **Deliberately, pleamar does not record what the
/// speakers play**: a monitor of an output (Linux) or a loopback of one (Windows' WASAPI) is
/// never listed as an input, and opening one is this error.
pub fn refused_output(name: &str) -> String {
    format!("\"{name}\" is what an output plays (its monitor), not a microphone: pleamar does not record what the speakers play")
}

/// The inputs there are.
pub fn devices() -> Result<Vec<Device>, String> {
    system::devices()
}

/// Opens the microphone for `owner` (whose logic, for the log). `tell` hears how it goes.
/// Answers once the system has opened it, or why it could not.
pub fn open(owner: &str, o: Options, tell: Box<dyn Fn(SysValue) + Send + Sync>) -> Result<Arc<Capture>, String> {
    if !(8000..=192_000).contains(&o.rate) {
        return Err(format!("rate is from 8000 to 192000 samples a second, not {}", o.rate));
    }
    if !matches!(o.channels, 1 | 2) {
        return Err(format!("channels is 1 or 2, not {}", o.channels));
    }
    let cap = Arc::new(Capture {
        owner: owner.to_owned(),
        rate: o.rate,
        channels: o.channels,
        device: Mutex::new(String::new()),
        stop: AtomicBool::new(false),
        state: Mutex::new(State::Open),
        sinks: Mutex::new(Sinks { wav: None, pipe: None, piped_to: None, dropped: 0, peak: 0.0, level: 0.0, when: None, told: None }),
        summary: Mutex::new((0.0, false, false)),
        tell,
        opened: Instant::now(),
    });
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<String, String>>();
    let c = cap.clone();
    std::thread::Builder::new()
        .name("microphone".into())
        .spawn(move || {
            let mut said = false;
            let ready_tx2 = ready_tx.clone();
            let mut ready = |r: Result<String, String>| {
                said = true;
                let _ = ready_tx2.send(r);
            };
            let feeder = c.clone();
            let result = system::record(o.device.as_deref(), o.rate, o.channels, &c.stop, &mut ready, &mut |pcm| feeder.feed(pcm));
            if !said {
                // It never opened: `open` answers with why.
                let _ = ready_tx.send(Err(result.err().unwrap_or_else(|| "it stopped before it opened".into())));
                return;
            }
            c.ended(result.err());
        })
        .map_err(|e| e.to_string())?;
    match ready_rx.recv_timeout(OPENING) {
        Ok(Ok(device)) => {
            *cap.device.lock().unwrap() = device.clone();
            OPEN.lock().unwrap().push(cap.clone());
            // Its pilot light, at once, even on a scene at rest.
            crate::stream::wake_render();
            println!("microphone · {owner} listens to \"{device}\" ({} Hz, {} channel{})", o.rate, o.channels, if o.channels == 1 { "" } else { "s" });
            cap.say(None);
            report();
            Ok(cap)
        }
        Ok(Err(e)) => Err(e),
        Err(_) => {
            cap.stop.store(true, Ordering::Relaxed);
            Err(format!("the system did not open the input in {} s", OPENING.as_secs()))
        }
    }
}

impl Capture {
    /// Records into `path` (a WAV) from now on; a recording already going ends first.
    pub fn record(&self, path: &Path) -> Result<Option<(PathBuf, f64)>, String> {
        let wav = Wav::create(path, self.rate, self.channels).map_err(|e| format!("{}: {e}", path.display()))?;
        let before = self.sinks.lock().unwrap().wav.replace(wav);
        let saved = before.map(|w| w.finish().map_err(|e| e.to_string())).transpose()?;
        self.changed();
        Ok(saved)
    }

    /// Ends the recording, if there is one: where it was saved and how long it is.
    pub fn stop_recording(&self) -> Result<Option<(PathBuf, f64)>, String> {
        let wav = self.sinks.lock().unwrap().wav.take();
        let saved = wav.map(|w| w.finish().map_err(|e| e.to_string())).transpose()?;
        if let Some((path, seconds)) = &saved {
            self.say(Some((path, *seconds)));
            report();
        }
        Ok(saved)
    }

    /// Sends what it hears to a program (`id`, the logic's number for it), from now on.
    pub fn pipe(&self, id: u32, pipe: Pipe) {
        let mut s = self.sinks.lock().unwrap();
        (s.pipe, s.piped_to, s.dropped) = (Some(pipe), Some(id), 0);
        drop(s);
        self.changed();
    }

    /// Stops sending to the program; answers which one it was.
    pub fn unpipe(&self) -> Option<u32> {
        let mut s = self.sinks.lock().unwrap();
        s.pipe = None;
        let was = s.piped_to.take();
        drop(s);
        if was.is_some() {
            self.changed();
        }
        was
    }

    pub fn piped_to(&self) -> Option<u32> {
        self.sinks.lock().unwrap().piped_to
    }

    /// Closes it: a recording going is finished here, before answering.
    pub fn close(&self) -> Option<(PathBuf, f64)> {
        let saved = self.stop_recording().ok().flatten();
        self.unpipe();
        self.stop.store(true, Ordering::Relaxed);
        saved
    }

    /// How it is now, as the logic is told it.
    pub fn info(&self) -> SysValue {
        self.state_value(None)
    }

    fn state_value(&self, saved: Option<(&PathBuf, f64)>) -> SysValue {
        let state = self.state.lock().unwrap().clone();
        let s = self.sinks.lock().unwrap();
        let mut m = vec![
            ("state".into(), SysValue::Text(match &state { State::Open => "open", State::Closed => "closed", State::Error(_) => "error" }.into())),
            ("level".into(), SysValue::Num(if state == State::Open { s.level } else { 0.0 })),
            ("device".into(), SysValue::Text(self.device.lock().unwrap().clone())),
            ("rate".into(), SysValue::Num(self.rate as f64)),
            ("channels".into(), SysValue::Num(self.channels as f64)),
            ("recording".into(), s.wav.as_ref().map_or(SysValue::Null, |w| SysValue::Text(w.path.to_string_lossy().into_owned()))),
            ("seconds".into(), SysValue::Num(s.wav.as_ref().map_or(0.0, |w| (w.seconds() * 10.0).round() / 10.0))),
            ("piping".into(), s.piped_to.map_or(SysValue::Null, |id| SysValue::Num(id as f64))),
            ("dropped".into(), SysValue::Num(s.dropped as f64)),
        ];
        if let State::Error(e) = &state {
            m.push(("error".into(), SysValue::Text(e.clone())));
        }
        if let Some((path, seconds)) = saved {
            m.push(("saved".into(), SysValue::Text(path.to_string_lossy().into_owned())));
            m.push(("saved_seconds".into(), SysValue::Num((seconds * 100.0).round() / 100.0)));
        }
        SysValue::Map(m)
    }

    /// Tells the logic how it is, if that is not what it was told last (or a recording was saved).
    fn say(&self, saved: Option<(&PathBuf, f64)>) {
        let v = self.state_value(saved);
        {
            let mut s = self.sinks.lock().unwrap();
            let same = saved.is_none() && s.told.as_ref().is_some_and(|t| format!("{t:?}") == format!("{v:?}"));
            if same {
                return;
            }
            s.told = Some(v.clone());
            *self.summary.lock().unwrap() = (s.level, s.wav.is_some(), s.pipe.is_some());
        }
        (self.tell)(v);
    }

    fn changed(&self) {
        self.say(None);
        report();
    }

    /// A piece of what it hears: to the file, to the program, and into the level.
    fn feed(&self, pcm: &[u8]) {
        let peak = pcm.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs()).max().unwrap_or(0) as f32 / 32768.0;
        let mut s = self.sinks.lock().unwrap();
        let mut ended: Option<Result<(PathBuf, f64), String>> = None;
        if let Some(w) = &mut s.wav {
            match w.write(pcm) {
                Ok(true) => {}
                Ok(false) => ended = s.wav.take().map(|w| w.finish().map_err(|e| e.to_string())),
                Err(e) => {
                    s.wav = None;
                    ended = Some(Err(e.to_string()));
                }
            }
        }
        let mut gone = false;
        if let Some(p) = &mut s.pipe {
            match p(pcm.to_vec()) {
                Piped::Sent => {}
                Piped::Dropped => s.dropped += pcm.len() as u64,
                Piped::Gone => gone = true,
            }
        }
        if gone {
            (s.pipe, s.piped_to) = (None, None);
        }
        s.peak = s.peak.max(peak);
        let now = Instant::now();
        let due = s.when.is_none_or(|w| now.duration_since(w) >= LEVEL_EVERY);
        if due {
            s.when = Some(now);
            s.level = (std::mem::take(&mut s.peak) as f64 * 100.0).round() / 100.0;
        }
        drop(s);
        let recording_ended = ended.is_some();
        match ended {
            Some(Ok((path, seconds))) => {
                eprintln!("microphone · {}: the recording reached the longest a WAV can be, and was saved: {}", self.owner, path.display());
                self.say(Some((&path, seconds)));
            }
            Some(Err(e)) => eprintln!("microphone · {}: the recording stopped: {e}", self.owner),
            None => {}
        }
        if due || gone || recording_ended {
            self.say(None);
            report();
        }
    }

    /// Its thread has ended: closed when asked, or by an error.
    fn ended(&self, error: Option<String>) {
        let why = error.as_ref().map_or(String::new(), |e| format!(": {e}"));
        *self.state.lock().unwrap() = match error {
            Some(e) => State::Error(e),
            None => State::Closed,
        };
        println!("microphone · {} stopped listening to \"{}\" after {:.1} s{why}", self.owner, self.device.lock().unwrap(), self.opened.elapsed().as_secs_f64());
        OPEN.lock().unwrap().retain(|c| !std::ptr::eq(&**c, self));
        crate::stream::wake_render();
        // A recording still going is saved, and said so; otherwise, that it is closed.
        if self.close().is_none() {
            self.say(None);
        }
        report();
    }

    pub fn is_open(&self) -> bool {
        *self.state.lock().unwrap() == State::Open && !self.stop.load(Ordering::Relaxed)
    }
}

/// The program is leaving: every recording going is finished, so its file opens anywhere.
pub fn close_all() {
    let open = OPEN.lock().unwrap().clone();
    for c in open {
        c.close();
    }
}

// ── the `microphone` service: whether anything listens, for a scene's indicator ──

struct Watchers {
    list: Vec<Box<dyn Fn(SysValue) + Send>>,
    last: Option<String>,
}

static WATCHERS: Mutex<Watchers> = Mutex::new(Watchers { list: Vec::new(), last: None });

/// `{ on, level, recording, piping, device }` of every capture open in this program: `on` while
/// any is, the loudest level, whether any records or pipes, and the input of the last one opened.
fn status() -> SysValue {
    let open = OPEN.lock().unwrap().clone();
    let mut level: f64 = 0.0;
    let (mut recording, mut piping) = (false, false);
    for c in &open {
        let (l, r, p) = *c.summary.lock().unwrap();
        level = level.max(l);
        recording |= r;
        piping |= p;
    }
    let device = open.last().map(|c| c.device.lock().unwrap().clone()).unwrap_or_default();
    SysValue::Map(vec![
        ("on".into(), SysValue::Bool(!open.is_empty())),
        ("level".into(), SysValue::Num(level)),
        ("recording".into(), SysValue::Bool(recording)),
        ("piping".into(), SysValue::Bool(piping)),
        ("device".into(), SysValue::Text(device)),
    ])
}

fn report() {
    let v = status();
    let mut w = WATCHERS.lock().unwrap();
    let fingerprint = format!("{v:?}");
    if w.last.as_deref() == Some(&fingerprint) {
        return;
    }
    w.last = Some(fingerprint);
    for f in &w.list {
        f(v.clone());
    }
}

/// `service microphone`, `sys.watch("microphone")`: told now, and whenever it changes.
pub fn service(notify: Box<dyn Fn(SysValue) + Send>) -> bool {
    notify(status());
    WATCHERS.lock().unwrap().list.push(notify);
    true
}

// ── where the samples come from ──

#[cfg(target_os = "linux")]
mod system {
    use super::Device;
    use std::sync::atomic::AtomicBool;

    pub fn devices() -> Result<Vec<Device>, String> {
        Ok(crate::platform::pulse::sources()?.into_iter().map(|(id, name, default)| Device { id, name, default }).collect())
    }

    pub fn record(device: Option<&str>, rate: u32, channels: u16, stop: &AtomicBool, ready: &mut dyn FnMut(Result<String, String>), feed: &mut dyn FnMut(&[u8])) -> Result<(), String> {
        crate::platform::pulse::record(device, rate, channels, stop, ready, feed)
    }
}

#[cfg(windows)]
mod system {
    use super::{Convert, Device};
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    fn id_of(d: &cpal::Device) -> String {
        d.id().map(|i| i.to_string()).unwrap_or_else(|_| d.to_string())
    }

    pub fn devices() -> Result<Vec<Device>, String> {
        let host = cpal::default_host();
        let default = host.default_input_device().map(|d| id_of(&d));
        let list = host.input_devices().map_err(|e| e.to_string())?;
        // Only inputs: an output opened as one would be WASAPI's loopback, what the speakers play.
        Ok(list
            .filter(|d| d.supports_input())
            .map(|d| {
                let id = id_of(&d);
                Device { default: Some(&id) == default.as_ref(), name: d.to_string(), id }
            })
            .collect())
    }

    /// The device's own format (WASAPI captures only in that), converted here to what was asked for.
    pub fn record(device: Option<&str>, rate: u32, channels: u16, stop: &AtomicBool, ready: &mut dyn FnMut(Result<String, String>), feed: &mut dyn FnMut(&[u8])) -> Result<(), String> {
        let host = cpal::default_host();
        let input = match device {
            None => host.default_input_device().ok_or("there is no microphone")?,
            Some(want) => host
                .input_devices()
                .map_err(|e| e.to_string())?
                .find(|d| id_of(d) == want || d.to_string() == want)
                .ok_or_else(|| format!("there is no input \"{want}\""))?,
        };
        let name = input.to_string();
        // An output would be opened in loopback: what the speakers play is never recorded.
        if !input.supports_input() {
            return Err(super::refused_output(&name));
        }
        let config = input.default_input_config().map_err(|e| format!("{name}: {e}"))?;
        let (from_rate, from_channels) = (config.sample_rate(), config.channels());
        let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<f32>>(64);
        let (etx, erx) = std::sync::mpsc::channel::<String>();
        let stream = input
            .build_input_stream_raw(
                config.config(),
                config.sample_format(),
                move |data: &cpal::Data, _: &cpal::InputCallbackInfo| {
                    use cpal::SampleFormat as F;
                    let v: Vec<f32> = match data.sample_format() {
                        F::F32 => data.as_slice::<f32>().map(<[f32]>::to_vec).unwrap_or_default(),
                        F::I16 => data.as_slice::<i16>().map(|s| s.iter().map(|x| *x as f32 / 32768.0).collect()).unwrap_or_default(),
                        F::I32 => data.as_slice::<i32>().map(|s| s.iter().map(|x| *x as f32 / 2_147_483_648.0).collect()).unwrap_or_default(),
                        F::U8 => data.as_slice::<u8>().map(|s| s.iter().map(|x| (*x as f32 - 128.0) / 128.0).collect()).unwrap_or_default(),
                        F::F64 => data.as_slice::<f64>().map(|s| s.iter().map(|x| *x as f32).collect()).unwrap_or_default(),
                        _ => Vec::new(),
                    };
                    // Never waits here: a reader behind loses a piece rather than stall the device.
                    let _ = tx.try_send(v);
                },
                move |e| {
                    let _ = etx.send(e.to_string());
                },
                Some(Duration::from_secs(5)),
            )
            .map_err(|e| format!("{name}: {e}"))?;
        stream.play().map_err(|e| format!("{name}: {e}"))?;
        ready(Ok(name));
        let mut convert = Convert::new(from_rate, from_channels, rate, channels);
        let (mut out, mut bytes) = (Vec::new(), Vec::new());
        while !stop.load(Ordering::Relaxed) {
            if let Ok(e) = erx.try_recv() {
                return Err(e);
            }
            match rx.recv_timeout(Duration::from_millis(250)) {
                Ok(v) => {
                    out.clear();
                    convert.push(&v, &mut out);
                    bytes.clear();
                    bytes.extend(out.iter().flat_map(|s| s.to_le_bytes()));
                    feed(&bytes);
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Err("the input stopped".into()),
            }
        }
        Ok(())
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod system {
    use super::Device;
    use std::sync::atomic::AtomicBool;

    pub fn devices() -> Result<Vec<Device>, String> {
        Err("the microphone is not written for this system yet".into())
    }

    pub fn record(_: Option<&str>, _: u32, _: u16, _: &AtomicBool, _: &mut dyn FnMut(Result<String, String>), _: &mut dyn FnMut(&[u8])) -> Result<(), String> {
        let _ = super::Convert::new;
        Err("the microphone is not written for this system yet".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wav_recorded_says_its_length_and_reads_back() {
        let dir = std::env::temp_dir().join(format!("pleamar-mic-wav-{}", std::process::id()));
        let path = dir.join("talk.wav");
        let mut w = Wav::create(&path, 16000, 1).unwrap();
        let pcm: Vec<u8> = (0..16000i32).flat_map(|k| (((k % 64) - 32) as i16 * 512).to_le_bytes()).collect();
        assert!(w.write(&pcm).unwrap());
        assert!((w.seconds() - 1.0).abs() < 1e-9);
        let (saved, seconds) = w.finish().unwrap();
        assert_eq!((saved, seconds), (path.clone(), 1.0));
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(bytes.len(), 44 + 32000);
        assert_eq!(&bytes[..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 36 + 32000);
        assert_eq!(u32::from_le_bytes(bytes[40..44].try_into().unwrap()), 32000);
        assert_eq!(u32::from_le_bytes(bytes[24..28].try_into().unwrap()), 16000);
        assert_eq!(&bytes[44..], &pcm[..]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_header_for_a_wav_of_unknown_length_says_the_most() {
        let h = wav_header(48000, 2, u32::MAX);
        assert_eq!(u32::from_le_bytes(h[4..8].try_into().unwrap()), u32::MAX);
        assert_eq!(u32::from_le_bytes(h[28..32].try_into().unwrap()), 48000 * 4);
        assert_eq!(u16::from_le_bytes(h[32..34].try_into().unwrap()), 4);
    }

    #[test]
    fn what_a_device_gives_becomes_what_was_asked_for() {
        // 48 kHz stereo, one second of a 440 Hz tone on the left and its opposite on the right,
        // in uneven pieces: to 16 kHz mono it is a third as many samples, and silent (they cancel).
        let input: Vec<f32> = (0..48000).flat_map(|k| {
            let v = (k as f32 * 440.0 / 48000.0 * std::f32::consts::TAU).sin() * 0.5;
            [v, -v]
        }).collect();
        let mut c = Convert::new(48000, 2, 16000, 1);
        let mut out = Vec::new();
        for piece in input.chunks(2 * 441) {
            c.push(piece, &mut out);
        }
        assert!((out.len() as i64 - 16000).abs() <= 2, "{}", out.len());
        assert!(out.iter().all(|s| s.abs() <= 1));
        // Only the left: the tone, as loud as it was, at the new rate.
        let left: Vec<f32> = input.chunks(2).flat_map(|f| [f[0], 0.0]).collect();
        let mut c = Convert::new(48000, 2, 16000, 2);
        let mut out = Vec::new();
        for piece in left.chunks(2 * 1000) {
            c.push(piece, &mut out);
        }
        assert_eq!(out.len() % 2, 0);
        let peak = out.chunks(2).map(|f| f[0].abs()).max().unwrap();
        assert!((peak as i32 - 16383).abs() < 600, "{peak}");
        // And up: 8 kHz mono to 48 kHz stereo, six times as many frames, both sides the same.
        let mut c = Convert::new(8000, 1, 48000, 2);
        let mut out = Vec::new();
        c.push(&[0.25; 800], &mut out);
        assert!((out.len() as i64 - 9600).abs() <= 12, "{}", out.len());
        assert!(out[200..].chunks(2).all(|f| f[0] == f[1] && f[0] == (0.25f32 * 32767.0) as i16));
    }

    /// A capture made by hand, with no system behind it: what it is fed goes where it was asked.
    fn bench(told: Arc<Mutex<Vec<SysValue>>>) -> Capture {
        Capture {
            owner: "test".into(),
            rate: 16000,
            channels: 1,
            device: Mutex::new("bench".into()),
            stop: AtomicBool::new(false),
            state: Mutex::new(State::Open),
            sinks: Mutex::new(Sinks { wav: None, pipe: None, piped_to: None, dropped: 0, peak: 0.0, level: 0.0, when: None, told: None }),
            summary: Mutex::new((0.0, false, false)),
            tell: Box::new(move |v| told.lock().unwrap().push(v)),
            opened: Instant::now(),
        }
    }

    fn field(v: &SysValue, k: &str) -> SysValue {
        match v {
            SysValue::Map(m) => m.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or(SysValue::Null),
            _ => SysValue::Null,
        }
    }

    #[test]
    fn what_is_heard_goes_to_the_program_until_it_is_gone_and_the_logic_hears_how_it_goes() {
        let told = Arc::new(Mutex::new(Vec::new()));
        let c = bench(told.clone());
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let mut budget = 3;
        c.pipe(9, Box::new(move |b| {
            budget -= 1;
            match budget {
                0 => Piped::Dropped,
                n if n < 0 => Piped::Gone,
                _ => {
                    let _ = tx.send(b);
                    Piped::Sent
                }
            }
        }));
        assert_eq!(c.piped_to(), Some(9));
        assert!(matches!(field(told.lock().unwrap().last().unwrap(), "piping"), SysValue::Num(n) if n == 9.0));
        let loud: Vec<u8> = [16384i16, -8000, 0, 100].iter().flat_map(|s| s.to_le_bytes()).collect();
        c.feed(&loud);
        c.feed(&loud);
        c.feed(&loud);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), vec![loud.clone(), loud.clone()]);
        assert_eq!(c.sinks.lock().unwrap().dropped, 8);
        // The program went: it is let go, and the logic told.
        c.feed(&loud);
        assert_eq!(c.piped_to(), None);
        let last = told.lock().unwrap().last().cloned().unwrap();
        assert!(matches!(field(&last, "piping"), SysValue::Null));
        // The level, as the loudest of what came (told once in its twentieth of a second).
        let levels: Vec<f64> = told.lock().unwrap().iter().filter_map(|v| match field(v, "level") { SysValue::Num(n) => Some(n), _ => None }).collect();
        assert!(levels.contains(&0.5), "{levels:?}");
    }

    /// Against a real sound server, on an input made for the test: never the default one, which
    /// is somebody's microphone. Run with `PLEAMAR_TEST_MIC=<source name> cargo test -- --ignored
    /// microphone::tests::a_test_input` while a 440 Hz tone plays into it.
    #[test]
    #[ignore = "needs a sound server and PLEAMAR_TEST_MIC naming an input made for the test"]
    fn a_test_input_is_heard_recorded_and_piped() {
        let Ok(source) = std::env::var("PLEAMAR_TEST_MIC") else { return };
        assert!(devices().unwrap().iter().any(|d| d.id == source), "the test input is listed");
        let e = open("test", Options { device: Some("pleamar-no-such-input".into()), rate: 16000, channels: 1 }, Box::new(|_| {})).err().unwrap();
        assert!(e.contains("there is no input \"pleamar-no-such-input\""), "{e}");
        let told = Arc::new(Mutex::new(Vec::new()));
        let t = told.clone();
        let cap = open("test", Options { device: Some(source), rate: 16000, channels: 1 }, Box::new(move |v| t.lock().unwrap().push(v))).unwrap();
        assert!(matches!(field(&status(), "on"), SysValue::Bool(true)));
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        cap.pipe(1, Box::new(move |b| if tx.send(b).is_ok() { Piped::Sent } else { Piped::Gone }));
        let path = std::env::temp_dir().join(format!("pleamar-mic-live-{}/live.wav", std::process::id()));
        cap.record(&path).unwrap();
        std::thread::sleep(Duration::from_secs(2));
        let (saved, seconds) = cap.stop_recording().unwrap().unwrap();
        cap.close();
        let deadline = Instant::now() + Duration::from_secs(3);
        while cap.state.lock().unwrap().clone() == State::Open && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(*cap.state.lock().unwrap() == State::Closed);
        assert!(matches!(field(&status(), "on"), SysValue::Bool(false)));
        assert!((1.6..2.4).contains(&seconds), "{seconds}");
        let piped: usize = rx.try_iter().map(|b| b.len()).sum();
        assert!((48_000..80_000).contains(&piped), "{piped} bytes piped in 2 s at 16 kHz");
        // What was recorded is the tone: loud, and crossing zero 880 times a second.
        let bytes = std::fs::read(&saved).unwrap();
        let samples: Vec<i16> = bytes[44..].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        let tail = &samples[samples.len() / 2..];
        let peak = tail.iter().map(|s| s.unsigned_abs()).max().unwrap();
        let crossings = tail.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count() as f64 / (tail.len() as f64 / 16000.0);
        assert!(peak > 3000, "{peak}");
        assert!((crossings - 880.0).abs() < 40.0, "{crossings} crossings a second");
        let levels: Vec<f64> = told.lock().unwrap().iter().filter_map(|v| match field(v, "level") { SysValue::Num(n) if n > 0.05 => Some(n), _ => None }).collect();
        assert!(levels.len() >= 5, "{levels:?}");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_recording_is_saved_when_it_is_stopped_and_the_logic_told_where() {
        let told = Arc::new(Mutex::new(Vec::new()));
        let c = bench(told.clone());
        let dir = std::env::temp_dir().join(format!("pleamar-mic-rec-{}", std::process::id()));
        let path = dir.join("notes/one.wav");
        assert!(c.record(&path).unwrap().is_none());
        c.feed(&vec![0u8; 3200]);
        let (saved, seconds) = c.stop_recording().unwrap().unwrap();
        assert_eq!(saved, path);
        assert!((seconds - 0.1).abs() < 1e-9);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 44 + 3200);
        let last = told.lock().unwrap().last().cloned().unwrap();
        assert!(matches!(field(&last, "saved"), SysValue::Text(t) if t.ends_with("one.wav")));
        assert!(matches!(field(&last, "recording"), SysValue::Null));
        assert!(c.stop_recording().unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
