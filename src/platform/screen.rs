//! `screen`: a monitor as a live picture (`stream.open("desk", { screen = "DP-1" })`), and the
//! monitors there are (`sys.ask("screen.outputs")`). Both with `services: "screen"`.
//!
//! A copy is made only when the monitor has changed since the last one, at most `fps` a second
//! (15 unsaid), and once the scene has its first frame, only while it draws it: a monitor nobody
//! looks at is not copied. Frames are BGRA, painted as they come (no conversion here).
//!
//! - **Linux** (Wayland): `capture::Live`, the same protocols as `capture.freeze`
//!   (ext-image-copy-capture, else wlr-screencopy), on a connection of its own. Compositors that
//!   have neither (GNOME, KDE) share the screen only through the desktop portal and PipeWire, which
//!   is not written here yet.
//! - **Windows**: DXGI Desktop Duplication (`dxgi` below), the monitor's own frames copied out of
//!   the card when they change.
//! - Elsewhere: not written yet, and said so.

use super::SysValue;
use crate::stream::{Feed, Kind, Producer};
use std::time::{Duration, Instant};

/// What `stream.open(name, { screen = … })` asks for.
#[derive(Clone, Debug, Default)]
pub struct Ask {
    /// The monitor, as `screen.name` or `screen.outputs` name it (`DP-1`; on Windows `DISPLAY1`). Unsaid, the first.
    pub output: Option<String>,
    /// At most this many copies a second (15 unsaid).
    pub fps: f32,
}

pub fn query(name: &str, args: &[SysValue]) -> Result<SysValue, String> {
    let _ = args;
    match name {
        "screen.outputs" => outputs(),
        _ => Err(format!("the screen answers 'screen.outputs', not '{name}'")),
    }
}

pub fn feed(ask: Ask) -> Feed {
    Feed::Produce { capture: "screen", run: Box::new(move |p: &Producer| run(ask, p)) }
}

/// The loop every system shares: a copy when it changed, at most `fps` a second, only while drawn.
fn pace(p: &Producer, fps: f32, mut next: impl FnMut(Duration) -> Result<Option<(Vec<u8>, u32, u32)>, String>) -> Result<(), String> {
    let every = Duration::from_secs_f32(1.0 / if fps > 0.0 { fps.clamp(0.5, 60.0) } else { 15.0 });
    let mut first = true;
    loop {
        if p.closed() {
            return Ok(());
        }
        if !first && !p.drawn() {
            if !p.rest(Duration::from_millis(100)) {
                return Ok(());
            }
            continue;
        }
        let started = Instant::now();
        // Waited in short turns, so closing it is heard soon.
        match next(Duration::from_millis(200))? {
            Some((px, w, h)) => {
                first = false;
                if !p.send(Kind::Bgra, w, h, px) {
                    return Ok(());
                }
                let spent = started.elapsed();
                if spent < every && !p.rest(every - spent) {
                    return Ok(());
                }
            }
            None => continue,
        }
    }
}

#[cfg(target_os = "linux")]
fn outputs() -> Result<SysValue, String> {
    super::capture::outputs()
}

#[cfg(target_os = "linux")]
fn run(ask: Ask, p: &Producer) -> Result<(), String> {
    let (mut live, name) = super::capture::Live::open(ask.output.as_deref())?;
    p.started(&format!("monitor {name}"));
    pace(p, ask.fps, |within| live.next(within))
}

#[cfg(windows)]
fn outputs() -> Result<SysValue, String> {
    dxgi::outputs()
}

#[cfg(windows)]
fn run(ask: Ask, p: &Producer) -> Result<(), String> {
    let mut d = dxgi::Duplication::open(ask.output.as_deref())?;
    p.started(&format!("monitor {}", d.name));
    pace(p, ask.fps, |within| d.next(within))
}

#[cfg(not(any(target_os = "linux", windows)))]
fn outputs() -> Result<SysValue, String> {
    Err("copying the screen is not written for this system yet".into())
}

#[cfg(not(any(target_os = "linux", windows)))]
fn run(_: Ask, _: &Producer) -> Result<(), String> {
    Err("copying the screen is not written for this system yet".into())
}

#[cfg(windows)]
mod dxgi {
    //! DXGI Desktop Duplication: the monitor's frames as Windows composes them, on the card, copied
    //! into a texture the processor can read when they change. Windows 8 and later.
    use super::SysValue;
    use std::time::Duration;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;
    use windows::Win32::Foundation::HMODULE;
    use windows::core::Interface;

    /// `\\.\DISPLAY1` as `DISPLAY1`.
    fn short(name: &[u16]) -> String {
        let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        let s = String::from_utf16_lossy(&name[..end]);
        s.trim_start_matches(r"\\.\").to_owned()
    }

    /// Every monitor of every card: its card, itself, its name and size.
    fn all() -> Result<Vec<(IDXGIAdapter1, IDXGIOutput, String, (u32, u32))>, String> {
        // SAFETY: DXGI calls with their own out-parameters.
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(|e| format!("DXGI would not start: {e}"))?;
            let mut out = Vec::new();
            for a in 0.. {
                let Ok(adapter) = factory.EnumAdapters1(a) else { break };
                for o in 0.. {
                    let Ok(output) = adapter.EnumOutputs(o) else { break };
                    let Ok(desc) = output.GetDesc() else { continue };
                    let r = desc.DesktopCoordinates;
                    out.push((adapter.clone(), output, short(&desc.DeviceName), ((r.right - r.left) as u32, (r.bottom - r.top) as u32)));
                }
            }
            Ok(out)
        }
    }

    pub fn outputs() -> Result<SysValue, String> {
        Ok(SysValue::List(
            all()?
                .into_iter()
                .map(|(_, _, name, (w, h))| SysValue::Map(vec![("name".into(), SysValue::Text(name)), ("width".into(), SysValue::Num(w as f64)), ("height".into(), SysValue::Num(h as f64))]))
                .collect(),
        ))
    }

    pub struct Duplication {
        pub name: String,
        output: IDXGIOutput1,
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        dup: Option<IDXGIOutputDuplication>,
        /// A texture the processor reads, as big as the monitor.
        staging: Option<(ID3D11Texture2D, (u32, u32))>,
    }

    // SAFETY: made and used only on the capture thread that owns it.
    unsafe impl Send for Duplication {}

    impl Duplication {
        pub fn open(name: Option<&str>) -> Result<Duplication, String> {
            let list = all()?;
            let known: Vec<String> = list.iter().map(|m| m.2.clone()).collect();
            let (adapter, output, name, _) = match name {
                None => list.into_iter().next().ok_or("there is no monitor")?,
                Some(n) => list.into_iter().find(|m| m.2.eq_ignore_ascii_case(n.trim_start_matches(r"\\.\"))).ok_or_else(|| format!("there is no monitor '{n}' (there are: {})", known.join(", ")))?,
            };
            // SAFETY: D3D11 and DXGI calls with their own out-parameters.
            unsafe {
                let mut device = None;
                let mut context = None;
                D3D11CreateDevice(&adapter, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context))
                    .map_err(|e| format!("no Direct3D 11 device for {name}: {e}"))?;
                let output: IDXGIOutput1 = output.cast().map_err(|e| e.to_string())?;
                Ok(Duplication { name, output, device: device.ok_or("no device")?, context: context.ok_or("no context")?, dup: None, staging: None })
            }
        }

        pub fn next(&mut self, within: Duration) -> Result<Option<(Vec<u8>, u32, u32)>, String> {
            // SAFETY: D3D11 and DXGI calls on objects of our own, on this thread; the mapped
            // texture is read within its Map and Unmap.
            unsafe {
                if self.dup.is_none() {
                    // Not while another program has the screen to itself (a UAC prompt, a game in
                    // exclusive full screen): tried again on the next turn.
                    match self.output.DuplicateOutput(&self.device) {
                        Ok(d) => self.dup = Some(d),
                        Err(e) if e.code() == DXGI_ERROR_NOT_CURRENTLY_AVAILABLE || e.code() == E_ACCESSDENIED => {
                            std::thread::sleep(within);
                            return Ok(None);
                        }
                        Err(e) => return Err(format!("{} cannot be copied: {e}", self.name)),
                    }
                }
                let dup = self.dup.as_ref().unwrap();
                let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
                let mut resource: Option<IDXGIResource> = None;
                match dup.AcquireNextFrame(within.as_millis() as u32, &mut info, &mut resource) {
                    Ok(()) => {}
                    Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
                    // The desktop changed (a mode, a secure desktop): duplicated again.
                    Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                        self.dup = None;
                        return Ok(None);
                    }
                    Err(e) => return Err(format!("{} stopped being copied: {e}", self.name)),
                }
                // Only the pointer moved: no new picture.
                if info.LastPresentTime == 0 {
                    let _ = dup.ReleaseFrame();
                    return Ok(None);
                }
                let got = (|| -> Result<(Vec<u8>, u32, u32), String> {
                    let texture: ID3D11Texture2D = resource.ok_or("no frame")?.cast().map_err(|e| e.to_string())?;
                    let mut desc = D3D11_TEXTURE2D_DESC::default();
                    texture.GetDesc(&mut desc);
                    let size = (desc.Width, desc.Height);
                    if self.staging.as_ref().is_none_or(|s| s.1 != size) {
                        let mut d = desc;
                        d.Usage = D3D11_USAGE_STAGING;
                        d.BindFlags = 0;
                        d.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                        d.MiscFlags = 0;
                        d.MipLevels = 1;
                        d.ArraySize = 1;
                        d.SampleDesc = DXGI_SAMPLE_DESC { Count: 1, Quality: 0 };
                        let mut t = None;
                        self.device.CreateTexture2D(&d, None, Some(&mut t)).map_err(|e| e.to_string())?;
                        self.staging = Some((t.ok_or("no texture")?, size));
                    }
                    let staging = &self.staging.as_ref().unwrap().0;
                    self.context.CopyResource(staging, &texture);
                    if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM && desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM_SRGB {
                        return Err(format!("{} is in a layout pleamar does not read ({:?})", self.name, desc.Format));
                    }
                    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                    self.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).map_err(|e| e.to_string())?;
                    let (w, h) = (size.0 as usize, size.1 as usize);
                    let mut px = Vec::with_capacity(w * h * 4);
                    for y in 0..h {
                        let row = std::slice::from_raw_parts((mapped.pData as *const u8).add(y * mapped.RowPitch as usize), w * 4);
                        px.extend_from_slice(row);
                    }
                    self.context.Unmap(staging, 0);
                    for p in px.chunks_exact_mut(4) {
                        p[3] = 255;
                    }
                    Ok((px, size.0, size.1))
                })();
                let _ = dup.ReleaseFrame();
                got.map(Some)
            }
        }
    }

    use windows::Win32::Foundation::E_ACCESSDENIED;
}
