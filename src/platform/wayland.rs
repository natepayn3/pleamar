//! Wayland: one layer-shell surface per monitor, its scale —the fractional
//! one too— and the mouse. It's the only part of the program that knows what Wayland is.

use super::PlatformWindow;
use crate::scene::*;
use crate::gpu;
use raw_window_handle::{RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle};
use smithay_client_toolkit::data_device_manager::{
    data_device::{DataDevice, DataDeviceData, DataDeviceHandler},
    data_offer::{DataOfferHandler, DragOffer},
    data_source::DataSourceHandler,
    DataDeviceManagerState, WritePipe,
};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Region},
    delegate_registry,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers, RepeatInfo},
        pointer::{cursor_shape::CursorShapeManager, PointerEvent, PointerEventKind, PointerHandler},
        Capability, SeatHandler, SeatState,
    },
    shell::{
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure},
        xdg::{
            popup::{Popup, PopupConfigure, PopupHandler},
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
            XdgPositioner, XdgShell, XdgSurface,
        },
        WaylandSurface,
    },
};
use smithay_client_toolkit::reexports::protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::sync::mpsc::Sender;
use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::reexports::protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_fractional_scale_v1::{self, WpFractionalScaleV1},
};
use smithay_client_toolkit::reexports::protocols::wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter};
use wayland_protocols::wp::single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1;
use wayland_protocols::wp::presentation_time::client::{wp_presentation::{self, WpPresentation}, wp_presentation_feedback::{self, WpPresentationFeedback}};
use wayland_protocols::xdg::foreign::zv2::client::{zxdg_exporter_v2::ZxdgExporterV2, zxdg_exported_v2::{self, ZxdgExportedV2}};
use wayland_protocols::wp::pointer_gestures::zv1::client::{zwp_pointer_gesture_pinch_v1::{self, ZwpPointerGesturePinchV1}, zwp_pointer_gestures_v1::ZwpPointerGesturesV1};
use wayland_protocols::wp::text_input::zv3::client::{zwp_text_input_manager_v3::ZwpTextInputManagerV3, zwp_text_input_v3::{self, ZwpTextInputV3}};
use wayland_protocols::ext::background_effect::v1::client::{ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1, ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1};

/// Whoever blurs what's behind a surface, if the compositor knows how to do
/// it (`ext-background-effect`): Hyprland and KWin, yes. Without it, the glass
/// is a tint with its light, with nothing blurry behind.
static BACKGROUND_EFFECTS: std::sync::OnceLock<ExtBackgroundEffectManagerV1> = std::sync::OnceLock::new();

use wayland_protocols_wlr::screencopy::v1::client::{zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1}, zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1};
use wayland_client::protocol::{wl_buffer::WlBuffer, wl_shm::{self, WlShm}, wl_shm_pool::WlShmPool};
use smithay_client_toolkit::reexports::protocols::wp::linux_dmabuf::zv1::client::{zwp_linux_buffer_params_v1, zwp_linux_dmabuf_feedback_v1::{self, ZwpLinuxDmabufFeedbackV1}, zwp_linux_dmabuf_v1::{self, ZwpLinuxDmabufV1}};

/// Whoever takes frames on the card from us (`linux-dmabuf`): with it a
/// surface is painted in frames of its own, and the compositor is told
/// which piece of each changed. And the layouts it reads ARGB8888 in.
struct Dmabufs {
    global: ZwpLinuxDmabufV1,
    qh: QueueHandle<State>,
    connection: Connection,
}
static DMABUFS: std::sync::OnceLock<Dmabufs> = std::sync::OnceLock::new();
/// Buffers of one pixel (`single-pixel-buffer`): what a closed surface shows,
/// stretched by its viewport, instead of three frames the size of the monitor.
static SINGLE_PIXEL: std::sync::OnceLock<WpSinglePixelBufferManagerV1> = std::sync::OnceLock::new();
static ARGB_LAYOUTS: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static XRGB_LAYOUTS: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// The layouts the compositor reads a format in: where a capture of the screen can be left.
pub fn backdrop_layouts(fourcc: u32) -> Vec<u64> {
    if fourcc == crate::dmabuf::XRGB { XRGB_LAYOUTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone() } else { ARGB_LAYOUTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone() }
}

/// Version 3 says each format and layout it reads, one by one.
struct Layouts;
impl Dispatch2<ZwpLinuxDmabufV1, State> for Layouts {
    fn event(&self, _: &mut State, _: &ZwpLinuxDmabufV1, ev: zwp_linux_dmabuf_v1::Event, _: &Connection, _: &QueueHandle<State>) {
        if let zwp_linux_dmabuf_v1::Event::Modifier { format, modifier_hi, modifier_lo } = ev {
            let m = ((modifier_hi as u64) << 32) | modifier_lo as u64;
            let mut all = ARGB_LAYOUTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if format == crate::dmabuf::ARGB && !all.contains(&m) {
                all.push(m);
            }
            drop(all);
            let mut all = XRGB_LAYOUTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if format == crate::dmabuf::XRGB && !all.contains(&m) {
                all.push(m);
            }
        }
    }
}

/// Version 4 says which card the compositor paints with: ours is chosen to be
/// the same (see `gpu::compositor_card`).
struct MainDevice;
impl Dispatch2<ZwpLinuxDmabufFeedbackV1, State> for MainDevice {
    fn event(&self, _: &mut State, feedback: &ZwpLinuxDmabufFeedbackV1, ev: zwp_linux_dmabuf_feedback_v1::Event, _: &Connection, _: &QueueHandle<State>) {
        match ev {
            zwp_linux_dmabuf_feedback_v1::Event::MainDevice { device } => {
                if let Ok(dev) = <[u8; 8]>::try_from(device.as_slice()) {
                    crate::gpu::compositor_card(u64::from_ne_bytes(dev));
                }
            }
            zwp_linux_dmabuf_feedback_v1::Event::Done => feedback.destroy(),
            _ => {}
        }
    }
}

/// A frame of ours the compositor has stopped reading: it can be painted in again.
struct Released(Arc<std::sync::atomic::AtomicBool>);
impl Dispatch2<WlBuffer, State> for Released {
    fn event(&self, _: &mut State, _: &WlBuffer, ev: wayland_client::protocol::wl_buffer::Event, _: &Connection, _: &QueueHandle<State>) {
        if let wayland_client::protocol::wl_buffer::Event::Release = ev {
            self.0.store(false, Ordering::Release);
        }
    }
}

/// A surface's frames, ours: three, painted in turn —the one on screen, one
/// on its way, one to paint—. Each is handed over once the card has painted
/// it, with only the pieces that changed damaged, from a thread of its own so
/// the render does not wait for the card.
struct OwnFrames {
    wl: wl_surface::WlSurface,
    px: (u32, u32),
    frames: Vec<OwnFrame>,
    latest: Option<usize>,
    failed: bool,
    to_show: Option<Sender<Show>>,
    /// The same queue, for the window's own commits (see `WaylandWindow::shown`).
    shared: Arc<Mutex<Option<Sender<Show>>>>,
    /// Whether the surface has a viewport that sets its size, whatever the
    /// buffer's: then, closed, it can show a buffer of one pixel (`rest`).
    viewport: bool,
    /// That buffer of one transparent pixel, once made.
    empty: Option<WlBuffer>,
    /// Whether frames were made before: said in the log only the first time.
    made_before: bool,
}

struct OwnFrame {
    texture: wgpu::Texture,
    buffer: WlBuffer,
    /// On screen or on its way there: not to be painted in.
    busy: Arc<std::sync::atomic::AtomicBool>,
    fd: std::os::fd::OwnedFd,
}

/// Whether nobody is still reading or writing that frame on the card, waiting
/// for it up to `wait` (none: just asking). A compositor lets go of a frame
/// (`wl_buffer.release`) once it has asked the card to read it, not once the
/// card has: the kernel keeps that read on the buffer, and a program that
/// paints with the system's own frames waits for it without knowing. Ours are
/// painted by Vulkan as plain memory, which does not wait: painted in at
/// once, on Hyprland with an AMD card, a frame was being brought up to date
/// while the compositor was still putting it on the screen, and pieces of an
/// older one showed through, flickering. Without the kernel's answer
/// (before Linux 6.0), it is taken as free.
fn card_done_with(fd: &std::os::fd::OwnedFd, wait: std::time::Duration) -> bool {
    #[repr(C)]
    struct ExportSyncFile {
        flags: u32,
        fd: i32,
    }
    // DMA_BUF_IOCTL_EXPORT_SYNC_FILE, asking for what a write has to wait for:
    // every read and write still pending.
    const EXPORT_SYNC_FILE: libc::c_ulong = 0xC008_6202;
    const SYNC_WRITE: u32 = 2;
    let mut arg = ExportSyncFile { flags: SYNC_WRITE, fd: -1 };
    // SAFETY: a dmabuf of ours and the structure the call fills.
    let r = unsafe { libc::ioctl(std::os::fd::AsRawFd::as_raw_fd(fd), EXPORT_SYNC_FILE, &mut arg) };
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| match r {
        0 => println!("render · our frames are painted in again once the card has finished reading them"),
        _ => println!("render · the kernel does not say when the card has finished reading our frames ({}): they are painted in again when the compositor lets go of them", std::io::Error::last_os_error()),
    });
    if r != 0 || arg.fd < 0 {
        return true;
    }
    // SAFETY: the call has just made this file, and it is ours to close.
    let fence = unsafe { <std::os::fd::OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(arg.fd) };
    let mut p = libc::pollfd { fd: std::os::fd::AsRawFd::as_raw_fd(&fence), events: libc::POLLIN, revents: 0 };
    // SAFETY: one pollfd of ours.
    let n = unsafe { libc::poll(&mut p, 1, wait.as_millis().min(i32::MAX as u128) as i32) };
    n > 0
}

enum Show {
    /// That one, once the card has painted it: those pieces changed (`None`, all).
    Frame { buffer: WlBuffer, px: (u32, u32), pieces: Option<Vec<[u32; 4]>>, sent: gpu::Sent },
    /// That buffer of one transparent pixel, which the viewport stretches to the
    /// surface's size: what a closed surface shows (`Frames::rest`).
    Empty(WlBuffer),
    /// These are not used any more: after whatever was asked before.
    Forget(Vec<WlBuffer>),
    /// Say so once everything asked before has reached the compositor.
    Settled(std::sync::mpsc::Sender<()>),
    /// A commit of what the window has changed meanwhile (its input region, its
    /// keyboard), after the frames asked before it.
    Commit,
    /// Something to send the compositor once the frames asked before have reached it: a
    /// capture of the screen with the last of them on it, asked without the render
    /// waiting for the card to finish that frame.
    Run(Box<dyn FnOnce() + Send>),
}

const OWN_FRAMES: usize = 3;

impl OwnFrames {
    fn forget(&mut self) {
        let buffers: Vec<WlBuffer> = self.frames.drain(..).map(|f| f.buffer).collect();
        self.latest = None;
        if buffers.is_empty() {
            return;
        }
        match &self.to_show {
            Some(tx) => {
                let _ = tx.send(Show::Forget(buffers));
            }
            None => buffers.iter().for_each(|b| b.destroy()),
        }
    }

    fn make(&mut self, device: &wgpu::Device) -> Result<(), String> {
        let d = DMABUFS.get().ok_or("the compositor takes no frames on the card")?;
        let mut layouts = ARGB_LAYOUTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        // `PLEAMAR_OWN_FRAMES_LINEAR=1`: only the plain layout, rows one after
        // another, which every card and compositor read alike. To find out
        // whether the dots on Intel (#132) come from a tiled layout.
        if std::env::var_os("PLEAMAR_OWN_FRAMES_LINEAR").is_some() {
            if !layouts.is_empty() && !layouts.contains(&0) {
                return Err("PLEAMAR_OWN_FRAMES_LINEAR asks for the plain layout, and the compositor does not offer it".into());
            }
            layouts = vec![0];
        }
        let mut modifier = 0;
        for _ in 0..OWN_FRAMES {
            let e = crate::dmabuf::export(device, self.px, &layouts)?;
            modifier = e.modifier;
            let params = d.global.create_params(&d.qh, Silent);
            for (k, (offset, stride)) in e.planes.iter().enumerate() {
                params.add(std::os::fd::AsFd::as_fd(&e.fd), k as u32, *offset, *stride, (e.modifier >> 32) as u32, e.modifier as u32);
            }
            let busy = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let buffer = params.create_immed(self.px.0 as i32, self.px.1 as i32, crate::dmabuf::ARGB, zwp_linux_buffer_params_v1::Flags::empty(), &d.qh, Released(busy.clone()));
            params.destroy();
            self.frames.push(OwnFrame { texture: e.texture, buffer, busy, fd: e.fd });
        }
        let _ = d.connection.flush();
        if !std::mem::replace(&mut self.made_before, true) {
            println!("render · {} frames of our own of {}×{} handed to the compositor, with what changed in each (layout {modifier:#018x})", self.frames.len(), self.px.0, self.px.1);
        }
        Ok(())
    }

    /// The queue that hands things to the compositor in order, made the first time.
    fn queue(&mut self, device: &wgpu::Device) -> Sender<Show> {
        self.to_show
            .get_or_insert_with(|| {
                let (tx, rx) = std::sync::mpsc::channel::<Show>();
                let (wl, device) = (self.wl.clone(), device.clone());
                let connection = DMABUFS.get().map(|d| d.connection.clone());
                let _ = std::thread::Builder::new().name("frames shown".into()).spawn(move || {
                    for job in rx {
                        match job {
                            Show::Frame { buffer, px, pieces, sent } => {
                                // The compositor reads it as it is: not before the card has finished it.
                                sent.wait(&device, std::time::Duration::from_secs(1));
                                wl.attach(Some(&buffer), 0, 0);
                                match pieces {
                                    None => wl.damage_buffer(0, 0, px.0 as i32, px.1 as i32),
                                    Some(p) => {
                                        for [x, y, w, h] in p.into_iter().filter(|b| b[2] > 0 && b[3] > 0) {
                                            wl.damage_buffer(x as i32, y as i32, w as i32, h as i32);
                                        }
                                    }
                                }
                                wl.commit();
                            }
                            Show::Empty(buffer) => {
                                wl.attach(Some(&buffer), 0, 0);
                                wl.damage_buffer(0, 0, 1, 1);
                                wl.commit();
                            }
                            Show::Forget(buffers) => buffers.iter().for_each(|b| b.destroy()),
                            Show::Commit => wl.commit(),
                            Show::Run(f) => f(),
                            Show::Settled(done) => {
                                if let Some(c) = &connection {
                                    let _ = c.flush();
                                }
                                let _ = done.send(());
                            }
                        }
                        if let Some(c) = &connection {
                            let _ = c.flush();
                        }
                    }
                });
                *self.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(tx.clone());
                tx
            })
            .clone()
    }
}

impl gpu::Frames for OwnFrames {
    fn acquire(&mut self, device: &wgpu::Device, _modifiers: &[u64]) -> Option<(usize, wgpu::Texture)> {
        if self.failed {
            return None;
        }
        if self.frames.is_empty()
            && let Err(e) = self.make(device)
        {
            println!("render · no frames of our own ({e}): the system's swapchain, which tells the compositor all of it changed each time");
            self.forget();
            self.failed = true;
            return None;
        }
        // Not the one just handed over, which may not be on screen yet; of
        // the others, one the card has finished reading (see `card_done_with`),
        // or else the first let go of, once the card is done with it.
        let free: Vec<usize> = (0..self.frames.len()).filter(|k| Some(*k) != self.latest && !self.frames[*k].busy.load(Ordering::Acquire)).collect();
        let k = match free.iter().copied().find(|k| card_done_with(&self.frames[*k].fd, std::time::Duration::ZERO)) {
            Some(k) => k,
            None => {
                let k = *free.first()?;
                card_done_with(&self.frames[k].fd, std::time::Duration::from_millis(100));
                k
            }
        };
        Some((k, self.frames[k].texture.clone()))
    }

    fn present(&mut self, which: usize, done: wgpu::SubmissionIndex, device: &wgpu::Device, queue: &wgpu::Queue, changed: Option<[u32; 4]>) {
        self.present_pieces(which, done, device, queue, changed.map(|c| vec![c]).as_deref());
    }

    fn present_pieces(&mut self, which: usize, _done: wgpu::SubmissionIndex, device: &wgpu::Device, queue: &wgpu::Queue, pieces: Option<&[[u32; 4]]>) {
        let Some(f) = self.frames.get(which) else { return };
        f.busy.store(true, Ordering::Release);
        let buffer = f.buffer.clone();
        self.latest = Some(which);
        let tx = self.queue(device);
        let _ = tx.send(Show::Frame { buffer, px: self.px, pieces: pieces.map(|p| p.to_vec()), sent: gpu::Sent::after(queue) });
    }

    fn whole_screen(&self) -> bool {
        false
    }

    /// A glass's capture of what is behind is asked for right after a frame:
    /// asked before the frame reached the compositor, it showed the one
    /// before, and the lens unmixed the wrong picture.
    fn settle(&mut self) {
        // Nothing to wait for: a window with frames of its own sends its capture through
        // the same queue (`capture_backdrop`), after the frame. Waiting here held the render
        // for as long as the card took to finish the frame —behind other programs' work on
        // a shared card, twenty milliseconds and more— on every capture.
        if DEFERRED_CAPTURE.load(Ordering::Relaxed) {
            return;
        }
        let Some(tx) = &self.to_show else { return };
        let (done, wait) = std::sync::mpsc::channel();
        if tx.send(Show::Settled(done)).is_ok() {
            let _ = wait.recv_timeout(std::time::Duration::from_secs(1));
        }
    }

    fn resize(&mut self, px: (u32, u32)) {
        if px != self.px {
            self.forget();
            self.px = px;
        }
    }

    fn gave_up(&self) -> bool {
        self.failed
    }

    /// Closed: one transparent pixel, stretched by the viewport over the whole
    /// surface, and its three frames let go (#147: some 25 MB per 1080p monitor
    /// for a surface nobody sees). They are made again when it paints. Only with
    /// a viewport —without it the buffer sets the size— and `single-pixel-buffer`.
    fn can_rest(&self) -> bool {
        self.viewport && !self.failed && SINGLE_PIXEL.get().is_some() && DMABUFS.get().is_some()
    }

    fn rest(&mut self, device: &wgpu::Device) {
        let (true, Some(m), Some(d)) = (self.can_rest(), SINGLE_PIXEL.get(), DMABUFS.get()) else { return };
        let empty = self.empty.get_or_insert_with(|| m.create_u32_rgba_buffer(0, 0, 0, 0, &d.qh, Silent)).clone();
        let _ = self.queue(device).send(Show::Empty(empty));
        // After the empty one, in the same queue: the one on screen is let go
        // only once the compositor has the empty one instead.
        self.forget();
    }
}

impl Drop for OwnFrames {
    fn drop(&mut self) {
        self.forget();
        if let Some(b) = self.empty.take() {
            match &self.to_show {
                Some(tx) => {
                    let _ = tx.send(Show::Forget(vec![b]));
                }
                None => b.destroy(),
            }
        }
        // Back to the system's frames: the window commits by itself again.
        *self.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

/// Whoever photographs the screen (`wlr-screencopy`), and the shared memory
/// where it leaves the capture. With both, pleamar can see what's behind it.
static SCREENCOPY: std::sync::OnceLock<(ZwlrScreencopyManagerV1, WlShm)> = std::sync::OnceLock::new();

/// What's needed to capture what's behind a surface: which
/// monitor it's on and where inside it —in logical pixels—, and whether there's
/// already a capture on the way. The position is set by the Wayland thread when configuring it.
struct BackdropTarget {
    id: u32,
    /// Which monitor it's on, and what it's called. A window knows it when it enters it.
    output: Mutex<Option<(wl_output::WlOutput, String)>>,
    /// Where it is on its monitor, and its size, in logical pixels.
    position: Mutex<Option<(i32, i32)>>,
    size: Mutex<(u32, u32)>,
    /// A layer: the edges it is stuck to and its margins now, and how big its monitor is. The scene can move it
    /// to another edge while running (`anchor: fact`); worked out from the edge it was born with, a sheet that
    /// went from the top to the bottom photographed what was where it used to be, and bent that.
    placement: Mutex<Option<(Anchor, [i32; 4])>>,
    monitor: Mutex<Option<(i32, i32)>>,
    kind: BackdropKind,
    /// When the compositor was last asked where it is.
    last_asked: Mutex<Option<std::time::Instant>>,
    /// With what opacity the compositor blends its content: a window may not be fully opaque.
    opacity: Mutex<f32>,
    in_flight: std::sync::atomic::AtomicBool,
    /// The captures on the way (one per part of the box), so they can be forgotten.
    frames: Mutex<Vec<ZwlrScreencopyFrameV1>>,
    /// When the last one asked for went to the compositor; `None` while it waits for its frame.
    sent: Mutex<Option<std::time::Instant>>,
    /// Which capture is the current one: `cancel_backdrop` moves it on, so a capture still waiting in the
    /// frames-shown queue when it was forgotten is not sent after all, even if another was asked meanwhile.
    asked: std::sync::atomic::AtomicU64,
}

/// How to know where a surface is on its monitor.
enum BackdropKind {
    /// A layer: by the layer-shell rules, and if it's Hyprland, by asking it.
    Layer,
    /// A normal window: only by asking, since anyone can move it.
    Window,
    /// A popup: wherever its parent is, plus where the compositor put it.
    Popup { parent: Arc<BackdropTarget>, offset: Mutex<(i32, i32)> },
}

impl BackdropTarget {
    fn new(id: u32, output: Option<(wl_output::WlOutput, String)>, kind: BackdropKind) -> Arc<BackdropTarget> {
        Arc::new(BackdropTarget { id, output: Mutex::new(output), position: Mutex::new(None), size: Mutex::new((0, 0)), placement: Mutex::new(None), monitor: Mutex::new(None), kind, last_asked: Mutex::new(None), opacity: Mutex::new(1.0), in_flight: std::sync::atomic::AtomicBool::new(false), frames: Mutex::new(Vec::new()), sent: Mutex::new(Some(std::time::Instant::now())), asked: std::sync::atomic::AtomicU64::new(0) })
    }

    /// A layer stuck to these edges with these margins (born so, or moved): where it is follows.
    fn place(&self, anchor: Anchor, margin: [i32; 4]) {
        *self.placement.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((anchor, margin));
        self.locate();
    }

    /// Where a layer is, by the layer-shell rules, from its edges, its size and its monitor's.
    fn locate(&self) {
        let (Some((anchor, margin)), Some(monitor)) = (*self.placement.lock().unwrap_or_else(std::sync::PoisonError::into_inner), *self.monitor.lock().unwrap_or_else(std::sync::PoisonError::into_inner)) else { return };
        let size = *self.size.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if size.0 == 0 || size.1 == 0 {
            return;
        }
        *self.position.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(position_on_output(anchor, margin, size, monitor));
        // And let the next capture ask the compositor whether it's true.
        *self.last_asked.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    /// On which monitor and where, now. With Hyprland it gets asked, at most
    /// once per second: a window moves without anyone reconfiguring it,
    /// and a layer gets pushed aside by a bar that arrives later.
    fn output_and_position(&self) -> Option<(wl_output::WlOutput, (i32, i32))> {
        if let BackdropKind::Popup { parent, offset } = &self.kind {
            let (output, (x, y)) = parent.output_and_position()?;
            let r = *offset.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            return Some((output, (x + r.0, y + r.1)));
        }
        let due = self.last_asked.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_none_or(|t| t.elapsed() > std::time::Duration::from_secs(1));
        if due && super::hyprland::is_present() {
            *self.last_asked.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(std::time::Instant::now());
            let size = *self.size.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            match self.kind {
                BackdropKind::Layer => {
                    let name = self.output.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().map(|s| s.1.clone());
                    if let Some(position) = name.and_then(|n| super::hyprland::layer_position(&n, size)) {
                        *self.position.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(position);
                    }
                }
                BackdropKind::Window => {
                    if let Some((monitor, position, opacity)) = super::hyprland::window_position(size) {
                        *self.opacity.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = opacity;
                        if let Some(o) = OUTPUTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&monitor) {
                            *self.output.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((o.clone(), monitor));
                        }
                        *self.position.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(position);
                    }
                }
                BackdropKind::Popup { .. } => {}
            }
        }
        let output = self.output.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref()?.0.clone();
        Some((output, (*self.position.lock().unwrap_or_else(std::sync::PoisonError::into_inner))?))
    }
}

/// The monitors by their name: a window that moves from one to another is
/// photographed on the one the compositor says.
static OUTPUTS: std::sync::LazyLock<Mutex<std::collections::HashMap<String, wl_output::WlOutput>>> = std::sync::LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));
/// When a monitor last came or went. While they are changing (a wake from deep
/// sleep, where Hyprland's stand-in FALLBACK comes and goes as the real ones
/// return), a monitor can be gone in the compositor before this side has heard
/// so, and photographing it then is a fatal protocol error: no backdrop is
/// photographed until they have been still for a moment.
/// How each monitor stands (wl_output's transform, 0 to 7), by its handle: a
/// capture comes as the monitor's buffer is, not as it is seen, and on a
/// monitor turned on its side it has to be stood upright (`upright`).
static TURNS: std::sync::LazyLock<Mutex<std::collections::HashMap<wayland_client::backend::ObjectId, u8>>> = std::sync::LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

/// A capture of a monitor that stands turned (`turn`, wl_output's transform),
/// stood upright as it is seen: what the compositor shows of that buffer.
/// pleamar-wm hands its pictures already upright; Hyprland and others hand
/// the buffer as it is.
fn upright(src: &[u8], (w, h, stride): (u32, u32, u32), turn: u8) -> (Vec<u8>, u32, u32) {
    let (w, h, stride) = (w as usize, h as usize, stride as usize);
    let (dw, dh) = if turn % 2 == 1 { (h, w) } else { (w, h) };
    let mut out = vec![0u8; dw * dh * 4];
    for y in 0..h {
        for x in 0..w {
            let (dx, dy) = match turn {
                1 => (h - 1 - y, x),
                2 => (w - 1 - x, h - 1 - y),
                3 => (y, w - 1 - x),
                4 => (w - 1 - x, y),
                5 => (h - 1 - y, w - 1 - x),
                6 => (x, h - 1 - y),
                7 => (y, x),
                _ => (x, y),
            };
            let (a, b) = (y * stride + x * 4, (dy * dw + dx) * 4);
            if a + 4 <= src.len() {
                out[b..b + 4].copy_from_slice(&src[a..a + 4]);
            }
        }
    }
    (out, dw as u32, dh as u32)
}

static OUTPUTS_CHANGED: std::sync::LazyLock<Mutex<Option<std::time::Instant>>> = std::sync::LazyLock::new(|| Mutex::new(None));
const OUTPUTS_SETTLE: std::time::Duration = std::time::Duration::from_millis(1500);

/// A monitor came or went: backdrops wait until they have been still for
/// `OUTPUTS_SETTLE`, and then the render is woken, so that a glass whose
/// capture was refused meanwhile gets a fresh one even if nothing else moves.
fn outputs_changed(to_render: &Sender<ToRender>) {
    *OUTPUTS_CHANGED.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(std::time::Instant::now());
    let tx = to_render.clone();
    std::thread::spawn(move || {
        std::thread::sleep(OUTPUTS_SETTLE + std::time::Duration::from_millis(50));
        let _ = tx.send(ToRender::Repaint);
    });
}

/// Where a layer lands inside its monitor, by the layer-shell rules: the
/// margin only counts on the side it's stuck to, and what isn't stuck to
/// any side goes centred. It doesn't know about the zones another layer reserves (a
/// bar that pushes the others aside): with one of those, it's off by its height.
fn position_on_output(anchor: Anchor, margin: [i32; 4], size: (u32, u32), output: (i32, i32)) -> (i32, i32) {
    let (w, h) = (size.0 as i32, size.1 as i32);
    let x = match (anchor.contains(Anchor::LEFT), anchor.contains(Anchor::RIGHT)) {
        (true, true) => margin[3] + (output.0 - margin[3] - margin[1] - w) / 2,
        (true, false) => margin[3],
        (false, true) => output.0 - w - margin[1],
        (false, false) => (output.0 - w) / 2,
    };
    let y = match (anchor.contains(Anchor::TOP), anchor.contains(Anchor::BOTTOM)) {
        (true, true) => margin[0] + (output.1 - margin[0] - margin[2] - h) / 2,
        (true, false) => margin[0],
        (false, true) => output.1 - h - margin[2],
        (false, false) => (output.1 - h) / 2,
    };
    (x, y)
}

/// A capture on the way: whose, and which box.
struct CaptureFor {
    target: Arc<BackdropTarget>,
    on_change: bool,
    /// What the compositor offers to copy it into: size, stride and format.
    format: Mutex<Option<(u32, u32, u32, wl_shm::Format)>>,
    /// A capture of several small boxes instead of one big one: which of them this is, and what they share.
    part: Option<(Arc<Mutex<Parts>>, usize)>,
    /// What it offers to copy into on the card: format and size.
    dmabuf: Mutex<Option<(u32, u32, u32)>>,
    /// How its monitor stands (wl_output's transform) and the box asked for:
    /// on a monitor on its side, a picture that comes with its width and height
    /// the other way round from the box comes turned, and is stood upright here.
    turn: u8,
    asked: (i32, i32),
    /// The buffer on the card it was asked to copy into.
    on_card: Mutex<Option<Arc<super::CardBackdrop>>>,
    /// The compositor says the picture is of what is behind our surface, without it (pleamar-wm's
    /// `WITHOUT_YOU` flag): it is the background as it is, and nothing of ours is unmixed from it.
    without_us: std::sync::atomic::AtomicBool,
}

/// pleamar-wm's flag on a screencopy frame (after `y_invert`, 1): the picture leaves out the surfaces of the
/// program that asked. Under our opaque parts —a grid of pictures— the background cannot be unmixed, and
/// left holes a dome magnified into view; with it there is nothing to unmix.
const WITHOUT_YOU: u32 = 1 << 16;

/// A capture made of several small ones: the glass of a shell is a frame round the screen, and the one box
/// that holds it all is the whole screen, of which the compositor would read back (and we would upload) twenty
/// times what is needed. Each part is photographed on its own and copied to where it goes in one buffer
/// the size of the whole box, which reaches the render as any other capture, with the list of what in it is real.
struct Parts {
    /// The whole box, and the parts, logical, `[x, y, width, height]` in the window's coordinates.
    hull: [i32; 4],
    rects: Vec<[i32; 4]>,
    /// The parts that have arrived, in real pixels of the assembled buffer.
    valid: Vec<[u32; 4]>,
    /// It has been sent (or failed): what still arrives is forgotten.
    over: bool,
}

/// A capture of what is behind goes through the frames-shown queue, after the frame, instead of
/// the render waiting for that frame to reach the compositor (`PLEAMAR_SYNC_CAPTURE=1` puts the old wait back, to compare).
static DEFERRED_CAPTURE: std::sync::LazyLock<std::sync::atomic::AtomicBool> = std::sync::LazyLock::new(|| std::sync::atomic::AtomicBool::new(std::env::var_os("PLEAMAR_SYNC_CAPTURE").is_none()));
/// Set when the parts of a capture did not fit together (a size the compositor rounded another way): from
/// then on the box is captured whole, as it always was.
static PARTS_BROKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The compositor has offered to copy a capture onto the card (`linux_dmabuf`): from then on a glass is
/// captured whole, so it can be (a capture of parts is put together by the processor).
static CARD_OFFERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The assembled buffer of a surface, and its size in real pixels.
struct Assembled {
    size: (u32, u32),
    map: Arc<MappedMemory>,
}

/// The memory where the compositor leaves a surface's captures. It's
/// reused as long as it has the same size.
struct CaptureBuffer {
    map: Arc<MappedMemory>,
    size: (u32, u32, u32, wl_shm::Format),
    _pool: WlShmPool,
    buffer: WlBuffer,
    _fd: std::os::fd::OwnedFd,
}

impl Drop for CaptureBuffer {
    fn drop(&mut self) {
        self.buffer.destroy();
        // The pool too: a proxy dropped is not destroyed, and the compositor kept every pool's memory (and its
        // file) for as long as we were connected: one more with each change of a glass's size, until it ran out of files.
        self._pool.destroy();
    }
}

/// A capture's memory, as seen from this process. It travels to the render without
/// being copied: the compositor doesn't write to it again until it's asked for
/// another capture, and the render only asks for it after having uploaded it to the card.
struct MappedMemory {
    ptr: *mut u8,
    len: usize,
}
unsafe impl Send for MappedMemory {}
unsafe impl Sync for MappedMemory {}
impl AsRef<[u8]> for MappedMemory {
    fn as_ref(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}
impl Drop for MappedMemory {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.ptr as *mut libc::c_void, self.len) };
    }
}

impl CaptureFor {
    /// Every capture of this surface still on the way is forgotten, this one among them, and a new one may be asked for.
    fn finish(&self) {
        for f in self.target.frames.lock().unwrap_or_else(std::sync::PoisonError::into_inner).drain(..) {
            f.destroy();
        }
        self.target.in_flight.store(false, Ordering::Relaxed);
    }

    fn failed(&self, e: &State) {
        let _ = e.to_render.send(ToRender::Backdrop(Box::new(super::Backdrop { sheet: self.target.id, width: 0, height: 0, stride: 0, opacity: 1.0, data: None, rects: Vec::new(), card: None, offer: None })));
    }
}

impl Dispatch2<ZwlrScreencopyFrameV1, State> for CaptureFor {
    fn event(&self, e: &mut State, frame: &ZwlrScreencopyFrameV1, ev: zwlr_screencopy_frame_v1::Event, _: &Connection, qh: &QueueHandle<State>) {
        use zwlr_screencopy_frame_v1::Event as E;
        let part = self.part.as_ref().map_or(0, |p| p.1);
        match ev {
            // Only in the usual format: four bytes, blue first, and the buffer
            // in the very format offered (only its colours are read: the
            // fourth byte does not matter). Made always as ARGB, niri, which
            // offers XRGB, called it an invalid buffer and closed the program
            // (issue 50).
            E::Buffer { format: wayland_client::WEnum::Value(f), width, height, stride } if matches!(f, wl_shm::Format::Argb8888 | wl_shm::Format::Xrgb8888) => {
                *self.format.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((width, height, stride, f));
            }
            E::LinuxDmabuf { format, width, height } if matches!(format, crate::dmabuf::ARGB | crate::dmabuf::XRGB) => {
                *self.dmabuf.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((format, width, height));
                CARD_OFFERED.store(true, Ordering::Relaxed);
            }
            E::Flags { flags } => {
                let bits = match flags {
                    wayland_client::WEnum::Value(f) => f.bits(),
                    wayland_client::WEnum::Unknown(v) => v,
                };
                self.without_us.store(bits & WITHOUT_YOU != 0, Ordering::Relaxed);
            }
            E::BufferDone => {
                let id = self.target.id;
                // On the card, if the render has made a buffer of the very size and format offered:
                // the compositor copies straight into it, and the processor never sees the pixels.
                // Only a capture of the whole box: one of parts is put together by the processor.
                if self.part.is_none()
                    && let (Some(offer), Some(d)) = (*self.dmabuf.lock().unwrap_or_else(std::sync::PoisonError::into_inner), DMABUFS.get())
                    && super::card_backdrops_allowed()
                    && let Some(card) = super::CARD_BACKDROPS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().and_then(|m| m.get(&id).cloned())
                    && card.fourcc == offer.0
                    && card.size == (offer.1, offer.2)
                {
                    if e.card_buffers.get(&id).is_none_or(|(c, _)| !Arc::ptr_eq(c, &card)) {
                        let params = d.global.create_params(&d.qh, Silent);
                        for (k, (offset, stride)) in card.planes.iter().enumerate() {
                            params.add(std::os::fd::AsFd::as_fd(&card.fd), k as u32, *offset, *stride, (card.modifier >> 32) as u32, card.modifier as u32);
                        }
                        let buffer = params.create_immed(offer.1 as i32, offer.2 as i32, offer.0, zwp_linux_buffer_params_v1::Flags::empty(), &d.qh, Silent);
                        params.destroy();
                        if let Some((_, old)) = e.card_buffers.insert(id, (card.clone(), buffer)) {
                            old.destroy();
                        }
                    }
                    *self.on_card.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(card);
                    let buffer = &e.card_buffers[&id].1;
                    if self.on_change {
                        frame.copy_with_damage(buffer);
                    } else {
                        frame.copy(buffer);
                    }
                    return;
                }
                let (Some(size), Some((_, shm))) = (*self.format.lock().unwrap_or_else(std::sync::PoisonError::into_inner), SCREENCOPY.get()) else {
                    self.finish();
                    return;
                };
                let key = (self.target.id, part);
                if e.capture_buffers.get(&key).is_none_or(|f| f.size != size) {
                    e.capture_buffers.remove(&key);
                    let len = (size.2 * size.1) as usize;
                    let Some(fd) = memfd(len) else { return self.finish() };
                    let ptr = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, std::os::fd::AsRawFd::as_raw_fd(&fd), 0) };
                    if ptr == libc::MAP_FAILED {
                        return self.finish();
                    }
                    let pool = shm.create_pool(std::os::fd::AsFd::as_fd(&fd), len as i32, qh, Silent);
                    let buffer = pool.create_buffer(0, size.0 as i32, size.1 as i32, size.2 as i32, size.3, qh, Silent);
                    e.capture_buffers.insert(key, CaptureBuffer { map: Arc::new(MappedMemory { ptr: ptr as *mut u8, len }), size, _pool: pool, buffer, _fd: fd });
                }
                // When watching, it waits for something to change: with what's behind
                // standing still, nothing arrives. After presenting, it brings it the next time it's painted.
                if self.on_change {
                    frame.copy_with_damage(&e.capture_buffers[&key].buffer);
                } else {
                    frame.copy(&e.capture_buffers[&key].buffer);
                }
            }
            E::Ready { .. } => {
                let id = self.target.id;
                // Without us in it, there is nothing of ours to take out of it: as if ours were not there.
                let opacity = if self.without_us.load(Ordering::Relaxed) { 0.0 } else { *self.target.opacity.lock().unwrap_or_else(std::sync::PoisonError::into_inner) };
                let Some((parts, k)) = &self.part else {
                    if let Some(card) = self.on_card.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
                        let _ = e.to_render.send(ToRender::Backdrop(Box::new(super::Backdrop { sheet: id, width: card.size.0, height: card.size.1, stride: 0, opacity, data: None, rects: Vec::new(), card: Some(card), offer: None })));
                    } else if let Some(f) = e.capture_buffers.get(&(id, 0)) {
                        // (pleamar-wm hands them upright already: then they come the right way round.)
                        let turned = self.turn % 2 == 1 && self.asked.0 != self.asked.1 && (f.size.0 > f.size.1) != (self.asked.0 > self.asked.1);
                        if turned {
                            // Its monitor stands turned: upright, as it is seen.
                            let (px, w, h) = upright((*f.map).as_ref(), (f.size.0, f.size.1, f.size.2), self.turn);
                            let data: Arc<dyn AsRef<[u8]> + Send + Sync> = Arc::new(px);
                            let _ = e.to_render.send(ToRender::Backdrop(Box::new(super::Backdrop { sheet: id, width: w, height: h, stride: w * 4, opacity, data: Some(data), rects: Vec::new(), card: None, offer: None })));
                            return self.finish();
                        }
                        let data: Arc<dyn AsRef<[u8]> + Send + Sync> = f.map.clone();
                        // The compositor could have written on the card and nothing there was ready: the render is told.
                        let offer = (*self.dmabuf.lock().unwrap_or_else(std::sync::PoisonError::into_inner)).filter(|_| super::card_backdrops_allowed() && !super::card_refused(id));
                        let _ = e.to_render.send(ToRender::Backdrop(Box::new(super::Backdrop { sheet: id, width: f.size.0, height: f.size.1, stride: f.size.2, opacity, data: Some(data), rects: Vec::new(), card: None, offer })));
                    }
                    return self.finish();
                };
                let mut ps = parts.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if ps.over {
                    return;
                }
                let (Some(size), Some(src)) = (*self.format.lock().unwrap_or_else(std::sync::PoisonError::into_inner), e.capture_buffers.get(&(id, *k)).map(|f| f.map.clone())) else {
                    ps.over = true;
                    self.failed(e);
                    return self.finish();
                };
                // Where this part goes in the whole box, in the real pixels the compositor answered in.
                let (r, hull) = (ps.rects[*k], ps.hull);
                let scale = size.0 as f32 / r[2].max(1) as f32;
                let whole = ((hull[2] as f32 * scale).round() as u32, (hull[3] as f32 * scale).round() as u32);
                let at = (((r[0] - hull[0]) as f32 * scale).round() as u32, ((r[1] - hull[1]) as f32 * scale).round() as u32);
                if at.0 + size.0 > whole.0 || at.1 + size.1 > whole.1 || (size.1 as f32 - r[3] as f32 * scale).abs() > 1.0 {
                    eprintln!("render · the parts of a capture do not fit together ({size:?} at {at:?} in {whole:?}): capturing the whole box from now on");
                    PARTS_BROKEN.store(true, Ordering::Relaxed);
                    ps.over = true;
                    self.failed(e);
                    return self.finish();
                }
                if e.capture_hulls.get(&id).is_none_or(|h| h.size != whole) {
                    let len = whole.0 as usize * whole.1 as usize * 4;
                    // Anonymous memory, not shared with anyone: only the render reads it.
                    let ptr = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0) };
                    if ptr == libc::MAP_FAILED {
                        ps.over = true;
                        self.failed(e);
                        return self.finish();
                    }
                    e.capture_hulls.insert(id, Assembled { size: whole, map: Arc::new(MappedMemory { ptr: ptr as *mut u8, len }) });
                }
                let hull_map = e.capture_hulls[&id].map.clone();
                let (row, to) = (size.0 as usize * 4, whole.0 as usize * 4);
                for y in 0..size.1 as usize {
                    // SAFETY: inside both buffers (checked above); the render does not read the whole one while a capture is on the way.
                    unsafe { std::ptr::copy_nonoverlapping(src.ptr.add(y * size.2 as usize), hull_map.ptr.add((at.1 as usize + y) * to + at.0 as usize * 4), row) };
                }
                ps.valid.push([at.0, at.1, size.0, size.1]);
                // Watching, the first part that changed is enough: the others are forgotten, and the render, which paints
                // again for it, asks for everything right after presenting.
                if self.on_change || ps.valid.len() == ps.rects.len() {
                    ps.over = true;
                    let data: Arc<dyn AsRef<[u8]> + Send + Sync> = hull_map;
                    let _ = e.to_render.send(ToRender::Backdrop(Box::new(super::Backdrop { sheet: id, width: whole.0, height: whole.1, stride: whole.0 * 4, opacity, data: Some(data), rects: ps.valid.clone(), card: None, offer: None })));
                    drop(ps);
                    self.finish();
                }
            }
            // So the render doesn't stay waiting for it.
            E::Failed => {
                // A copy on the card that failed (another card, a layout it will not write): shared memory from now on.
                if self.on_card.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take().is_some() {
                    super::CARD_REFUSED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((self.target.id, std::time::Instant::now()));
                    if let Some(m) = super::CARD_BACKDROPS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_mut() {
                        m.remove(&self.target.id);
                    }
                    println!("render · the compositor would not copy a capture onto the card: shared memory for this glass");
                }
                if let Some((parts, _)) = &self.part {
                    let mut ps = parts.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    if ps.over {
                        return;
                    }
                    ps.over = true;
                }
                self.failed(e);
                self.finish()
            }
            _ => {}
        }
    }
}

fn memfd(len: usize) -> Option<std::os::fd::OwnedFd> {
    unsafe {
        let fd = libc::memfd_create(c"pleamar-backdrop".as_ptr(), libc::MFD_CLOEXEC);
        if fd < 0 || libc::ftruncate(fd, len as i64) != 0 {
            return None;
        }
        Some(std::os::fd::FromRawFd::from_raw_fd(fd))
    }
}
use wayland_client::protocol::wl_data_device_manager::DndAction;
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_output, wl_pointer, wl_seat, wl_surface},
    Connection, Proxy, QueueHandle,
};


/// What the render needs from a Wayland surface, and nothing else.
/// Every surface's number —layers, popups, lock faces— from one counter:
/// three counters in ranges of a thousand met after the thousandth popup, and
/// the render could not tell which surface a message was for.
static SURFACE_IDS: AtomicU32 = AtomicU32::new(0);

fn next_surface_id() -> u32 {
    SURFACE_IDS.fetch_add(1, Ordering::Relaxed)
}

struct WaylandWindow {
    wl: wl_surface::WlSurface,
    compositor: CompositorState,
    /// To change the cursor you need the pointer's "device" and the serial
    /// number of the last time it entered: both are set by the Wayland thread.
    cursors: Arc<Mutex<Option<WpCursorShapeDeviceV1>>>,
    serial: Arc<AtomicU32>,
    /// A popup doesn't have one: the keyboard is its parent's business.
    layer: Option<LayerSurface>,
    /// A window's toplevel: what is asked to be carried or stretched (`handle: self`).
    toplevel: Option<wayland_protocols::xdg::shell::client::xdg_toplevel::XdgToplevel>,
    /// To ask for the "you can paint another one now" notice: with which queue, and whose it is.
    qh: QueueHandle<State>,
    id: u32,
    /// Its blur, which is requested the first time it has glass: requesting it twice
    /// for the same surface is a protocol error.
    effect: Mutex<Option<ExtBackgroundEffectSurfaceV1>>,
    /// To see what it has behind. Only layers: for a window it's not known where it is.
    backdrop: Option<Arc<BackdropTarget>>,
    /// A lock surface: nothing is behind it (`nothing_behind`).
    lock: bool,
    /// With frames of its own, the queue that hands them to the compositor:
    /// its other commits go through it too, after the frames asked before.
    /// Committed straight away, the input region's first commit overtook the
    /// first frame, still waiting for the card, and a lock screen with no
    /// buffer was killed by Hyprland (`Null buffer attached`, issue 49).
    shown: Arc<Mutex<Option<Sender<Show>>>>,
    /// Whether it has a viewport that sets its size (see `OwnFrames::rest`).
    viewport: bool,
    /// Whether a "you can paint another one now" notice is asked and not yet answered.
    frame: OneFrame,
}

impl WaylandWindow {
    /// What it has changed, committed: in its turn after the frames, if it has frames of its own.
    fn commit(&self) {
        match self.shown.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref() {
            Some(tx) => {
                let _ = tx.send(Show::Commit);
            }
            None => {
                self.wl.commit();
                if let Some(c) = MOVABLE_LAYERS.get() {
                    let _ = c.connection.flush();
                }
            }
        }
    }
}

fn keyboard_interactivity(t: Keyboard) -> KeyboardInteractivity {
    match t {
        Keyboard::Never => KeyboardInteractivity::None,
        Keyboard::OnDemand => KeyboardInteractivity::OnDemand,
        Keyboard::Always => KeyboardInteractivity::Exclusive,
    }
}

impl PlatformWindow for WaylandWindow {
    fn nothing_behind(&self) -> bool {
        self.lock
    }

    /// A window's smallest, from now on (`min_size:` under a `zoom:`): the compositor keeps to it
    /// from its next stretch.
    fn set_min_size(&self, size: (u32, u32)) {
        if let Some(t) = &self.toplevel {
            t.set_min_size(size.0 as i32, size.1 as i32);
            self.commit();
        }
    }

    fn update_input_region(&self, boxes: &[[i32; 4]]) {
        if let Ok(region) = Region::new(&self.compositor) {
            for c in boxes {
                region.add(c[0], c[1], c[2] - c[0], c[3] - c[1]);
            }
            // Committed now, not with the next frame: a surface that has just
            // closed paints no more frames, and its old region stayed on for
            // ever —a transparent wall taking every click—. A commit without a
            // new buffer only applies the pending state.
            self.wl.set_input_region(Some(region.wl_region()));
            self.commit();
        }
    }

    /// Takes effect with the next frame presented, like the input region.
    /// Committed now, like the input region: a surface that has just closed
    /// paints no more frames, and a keyboard it was lent stayed lent —what
    /// was typed after closing Marea's calendar kept going to her—.
    fn keyboard(&self, t: Keyboard) {
        if let Some(layer) = &self.layer {
            layer.set_keyboard_interactivity(keyboard_interactivity(t));
            self.commit();
        }
    }

    /// It applies with the `commit` the driver itself does when presenting, like
    /// the input region: the notice arrives when the compositor wants another one.
    fn request_frame(&self) {
        if self.frame.take() {
            self.wl.frame(&self.qh, FrameFor(self.id, self.frame.clone()));
        }
        // And when it is seen: the springs are worked out for that moment.
        if let Some(p) = PRESENTATION.get() {
            p.feedback(&self.wl, &self.qh, ShownFor(self.id));
        }
    }

    fn own_frames(&self) -> Option<Box<dyn gpu::Frames>> {
        (DMABUFS.get().is_some() && !ARGB_LAYOUTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_empty()).then(|| Box::new(OwnFrames { wl: self.wl.clone(), px: (0, 0), frames: Vec::new(), latest: None, failed: false, to_show: None, shared: self.shown.clone(), viewport: self.viewport, empty: None, made_before: false }) as Box<dyn gpu::Frames>)
    }

    fn desktop_place(&self) -> Option<(String, (i32, i32))> {
        let d = self.backdrop.as_ref()?;
        let (_, at) = d.output_and_position()?;
        let name = d.output.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref()?.1.clone();
        Some((name, at))
    }

    fn capture_backdrop(&self, bounds: [i32; 4], rects: &[[i32; 4]], on_change: bool) -> bool {
        let (Some(d), Some(_)) = (&self.backdrop, SCREENCOPY.get()) else { return false };
        if d.in_flight.load(Ordering::Relaxed) {
            crate::lens::log_not_asked(d.id, "one is still on the way");
            return false;
        }
        let Some((output, (x, y))) = d.output_and_position() else {
            crate::lens::log_not_asked(d.id, "its monitor or its place on it is not known");
            return false;
        };
        // A monitor that went away (sleep, unplugged) leaves its handle behind, and asking
        // the compositor to photograph it is a fatal protocol error ("invalid output").
        if !output.is_alive() || !OUTPUTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).values().any(|o| o == &output) {
            crate::lens::log_not_asked(d.id, "its monitor is gone");
            return false;
        }
        // Not while monitors are coming and going: the one it is on may already be gone over there.
        if OUTPUTS_CHANGED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_some_and(|t| t.elapsed() < OUTPUTS_SETTLE) {
            crate::lens::log_not_asked(d.id, "monitors are coming and going");
            return false;
        }
        if d.in_flight.swap(true, Ordering::Relaxed) {
            return false;
        }
        // Without the cursor: the glass doesn't refract it, it goes on top.
        let target = d.clone();
        let (d, qh, rects) = (d.clone(), self.qh.clone(), rects.to_vec());
        let this = d.asked.load(Ordering::Relaxed);
        let ask = move || {
            // Forgotten (`cancel_backdrop`) before its turn came: not asked at all. Not even if `in_flight` is
            // set again: that is a newer capture's, which is behind this one in the queue and goes itself.
            if d.asked.load(Ordering::Relaxed) != this {
                return;
            }
            // From here the compositor has it (or it is not asked at all): its time to arrive counts from now.
            *d.sent.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(std::time::Instant::now());
            if !d.in_flight.load(Ordering::Relaxed) || !output.is_alive() {
                return;
            }
            let Some((manager, _)) = SCREENCOPY.get() else { return };
            let mut frames = d.frames.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            // (Again under the lock `cancel_backdrop` takes: forgotten while on its way here, none of it is asked.)
            if d.asked.load(Ordering::Relaxed) != this {
                return;
            }
            // A glass whose captures go onto the card is captured whole: the compositor copies it card to card,
            // and the parts are only worth it when the processor reads them back.
            // On a monitor that stands turned the picture comes turned: whole, and through the processor, which stands it upright.
            let turn = TURNS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&output.id()).copied().unwrap_or(0);
            let on_card = CARD_OFFERED.load(Ordering::Relaxed) && DMABUFS.get().is_some() && super::card_backdrops_allowed() && !super::card_refused(d.id);
            if rects.len() >= 2 && !PARTS_BROKEN.load(Ordering::Relaxed) && !on_card && turn % 2 == 0 {
                let parts = Arc::new(Mutex::new(Parts { hull: bounds, rects: rects.clone(), valid: Vec::new(), over: false }));
                for (k, r) in rects.iter().enumerate() {
                    frames.push(manager.capture_output_region(0, &output, x + r[0], y + r[1], r[2], r[3], &qh, CaptureFor { asked: (r[2], r[3]), target: d.clone(), on_change, format: Mutex::new(None), part: Some((parts.clone(), k)), dmabuf: Mutex::new(None), on_card: Mutex::new(None), without_us: std::sync::atomic::AtomicBool::new(false), turn }));
                }
            } else {
                frames.push(manager.capture_output_region(0, &output, x + bounds[0], y + bounds[1], bounds[2], bounds[3], &qh, CaptureFor { asked: (bounds[2], bounds[3]), target: d.clone(), on_change, format: Mutex::new(None), part: None, dmabuf: Mutex::new(None), on_card: Mutex::new(None), without_us: std::sync::atomic::AtomicBool::new(false), turn }));
            }
        };
        // With frames of its own, after the frame just handed over, from the thread that hands
        // it over once the card has finished it: asked before that, it would see the frame before.
        if DEFERRED_CAPTURE.load(Ordering::Relaxed) {
            if let Some(tx) = self.shown.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref() {
                *target.sent.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                if tx.send(Show::Run(Box::new(ask))).is_ok() {
                    return true;
                }
                *target.sent.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(std::time::Instant::now());
                target.in_flight.store(false, Ordering::Relaxed);
                return false;
            }
        }
        ask();
        true
    }

    fn capture_sent(&self) -> Option<Option<std::time::Instant>> {
        Some(*self.backdrop.as_ref()?.sent.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    fn cancel_backdrop(&self) {
        let Some(d) = &self.backdrop else { return };
        let mut frames = d.frames.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // One still in the queue stays there unsent; nothing is on the way any more.
        d.asked.fetch_add(1, Ordering::Relaxed);
        for m in frames.drain(..) {
            m.destroy();
        }
        drop(frames);
        *d.sent.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(std::time::Instant::now());
        d.in_flight.store(false, Ordering::Relaxed);
    }

    /// Like the input region, it takes effect with the next frame presented.
    fn begin_move(&self, edges: u32) {
        use wayland_protocols::xdg::shell::client::xdg_toplevel::ResizeEdge;
        let (Some(top), Some(pp)) = (&self.toplevel, POPUPS.get()) else { return };
        let Some((serial, when, from)) = pp.last_press.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone() else { return };
        let Some(seat) = from.or_else(|| pp.seat.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()) else { return };
        let seat = &seat;
        // Only from a press still held (the render asks only then; a carry starts once the pointer
        // moves): an old one the compositor refuses anyway. A minute is a hand that waits before moving.
        if when.elapsed() > std::time::Duration::from_secs(60) {
            return;
        }
        if edges == 0 {
            top._move(seat, serial);
        } else {
            let edge = match edges {
                1 => ResizeEdge::Top,
                2 => ResizeEdge::Bottom,
                4 => ResizeEdge::Left,
                8 => ResizeEdge::Right,
                5 => ResizeEdge::TopLeft,
                9 => ResizeEdge::TopRight,
                6 => ResizeEdge::BottomLeft,
                _ => ResizeEdge::BottomRight,
            };
            top.resize(seat, serial, edge);
        }
        flush_now(&self.wl);
    }

    fn own_window(&self, what: crate::scene::OwnWindow, maximized: bool, fullscreen: bool) -> bool {
        use crate::scene::OwnWindow as W;
        let Some(top) = &self.toplevel else { return false };
        match what {
            W::Minimize => top.set_minimized(),
            W::Maximize => top.set_maximized(),
            W::Fullscreen => top.set_fullscreen(None),
            W::Restore if fullscreen => top.unset_fullscreen(),
            W::Restore => top.unset_maximized(),
            W::ToggleMaximize if maximized => top.unset_maximized(),
            W::ToggleMaximize => top.set_maximized(),
            W::ToggleFullscreen if fullscreen => top.unset_fullscreen(),
            W::ToggleFullscreen => top.set_fullscreen(None),
        }
        // Out now: what is asked from a key (F11, Escape) changes nothing on screen, so no frame
        // would carry it, and the window waited for the next thing to move (Proeasy, Fhinder).
        flush_now(&self.wl);
        true
    }

    fn update_blur_region(&self, boxes: &[[i32; 4]]) {
        let Some(effects) = BACKGROUND_EFFECTS.get() else { return };
        let mut effect = self.effect.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if effect.is_none() && boxes.is_empty() {
            return;
        }
        let effect = effect.get_or_insert_with(|| effects.get_background_effect(&self.wl, &self.qh, Silent));
        if boxes.is_empty() {
            effect.set_blur_region(None);
        } else if let Ok(region) = Region::new(&self.compositor) {
            for c in boxes {
                region.add(c[0], c[1], c[2] - c[0], c[3] - c[1]);
            }
            effect.set_blur_region(Some(region.wl_region()));
        }
    }

    fn cursor(&self, c: Cursor) {
        let shape = shape_of(c);
        CURSOR_SHAPE.store(c.code(), Ordering::Relaxed);
        if let Some(d) = self.cursors.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref() {
            d.set_shape(self.serial.load(Ordering::Relaxed), shape);
        }
    }
}

/// The cursor the scene last asked for. A client has to say which cursor it
/// wants every time the pointer ENTERS one of its surfaces, or the compositor
/// draws none: over a transparent full-screen surface that is a mouse that has
/// vanished. So it is kept here and said again on every entry.
static CURSOR_SHAPE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

fn shape_of(c: Cursor) -> Shape {
    match c {
        Cursor::Normal => Shape::Default,
        Cursor::Hand => Shape::Pointer,
        Cursor::Text => Shape::Text,
        Cursor::Grab => Shape::Grab,
        Cursor::Grabbing => Shape::Grabbing,
        Cursor::EwResize => Shape::EwResize,
        Cursor::NsResize => Shape::NsResize,
        Cursor::NwseResize => Shape::NwseResize,
        Cursor::NeswResize => Shape::NeswResize,
        Cursor::Move => Shape::Move,
        Cursor::NotAllowed => Shape::NotAllowed,
        Cursor::Crosshair => Shape::Crosshair,
        // the protocol numbers its shapes in the order of the names, from 1
        Cursor::Named(i) => Shape::try_from(i as u32 + 1).unwrap_or(Shape::Default),
    }
}

/// How a surface asks for its place: stuck to an edge of the monitor, or as a
/// normal window, which the compositor decorates and places.
#[derive(Clone)]
enum Role {
    Layer(LayerSurface),
    Window(Window),
}

impl Role {
    fn wl(&self) -> &wl_surface::WlSurface {
        match self {
            Role::Layer(c) => c.wl_surface(),
            Role::Window(v) => v.wl_surface(),
        }
    }
    fn layer(&self) -> Option<&LayerSurface> {
        match self {
            Role::Layer(c) => Some(c),
            Role::Window(_) => None,
        }
    }
    fn toplevel(&self) -> Option<wayland_protocols::xdg::shell::client::xdg_toplevel::XdgToplevel> {
        match self {
            Role::Layer(_) => None,
            Role::Window(w) => Some(w.xdg_toplevel().clone()),
        }
    }
}

/// A surface placed on a monitor.
struct Placed {
    id: u32,
    /// Which surface of the scene it is.
    which: usize,
    role: Role,
    output: wl_output::WlOutput,
    /// To paint at a scale that isn't whole.
    viewport: Option<WpViewport>,
    _fractional_scale: Option<WpFractionalScaleV1>,
    /// The last scale the compositor said. It usually arrives BEFORE the
    /// surface is configured, when the render doesn't know about it yet.
    scale: f32,
    /// It's handed to the render when the compositor configures it.
    pending: Option<(wgpu::Surface<'static>, String, i32)>,
    /// Its current size: anyone can stretch a window.
    size: (u32, u32),
    /// A layer: which edges it's stuck to and with what margins, to know
    /// where it lands on its monitor; and what's needed to see what's behind.
    backdrop: Option<Arc<BackdropTarget>>,
}

struct State {
    registry: RegistryState,
    seats: SeatState,
    outputs: OutputState,
    compositor: CompositorState,
    layers: LayerShell,
    viewporter: Option<WpViewporter>,
    fractional_scales: Option<WpFractionalScaleManagerV1>,
    connection: Connection,
    instance: wgpu::Instance,
    wanted: Vec<Surface>,
    extra_height: u32,
    placed: Vec<Placed>,
    /// The monitors the compositor has finished telling about (`new_output`): only these are placed on again when
    /// another comes or goes. One still being told about has no size yet, and a surface as big as the monitor that
    /// keeps a reserve, placed on it then, stuck to its four edges, where layer-shell ignores the reserve: Calima's
    /// bar kept no room on the second monitor, over its windows.
    announced: Vec<wl_output::WlOutput>,
    pointer: Option<wl_pointer::WlPointer>,
    /// Every pointer it listens to, with its seat: the user's, and an agent's
    /// own (pleamar-wm's `cua-agent`), whose presses on what a scene keeps for
    /// a person's hand (`agent: no`) are not let through.
    pointer_seats: Vec<(wl_pointer::WlPointer, wl_seat::WlSeat)>,
    keyboard: Option<wayland_client::protocol::wl_keyboard::WlKeyboard>,
    cursor_shapes: Option<CursorShapeManager>,
    /// Touchpad gestures (zwp_pointer_gestures_v1): the pinch of your pointer,
    /// and how far it has opened since it began.
    pointer_gestures: Option<ZwpPointerGesturesV1>,
    pinch: Option<ZwpPointerGesturePinchV1>,
    pinch_scale: f64,
    cursors: Arc<Mutex<Option<WpCursorShapeDeviceV1>>>,
    serial: Arc<AtomicU32>,
    mods: Mods,
    /// To receive what gets dragged from another application.
    drag_and_drop: Option<DataDeviceManagerState>,
    data_device: Option<DataDevice>,
    /// Where something dragged from another application is now: the piece of the plane its
    /// surface shows, added to where the compositor says it is in that surface (#180).
    drag_origin: (f32, f32),
    quit: bool,
    to_render: Sender<ToRender>,
    qh: QueueHandle<State>,
    /// The memory for the captures of what's behind, one per surface.
    /// (and one for each part, when a capture is made of several).
    capture_buffers: std::collections::HashMap<(u32, usize), CaptureBuffer>,
    /// What the parts are copied into, one per surface.
    capture_hulls: std::collections::HashMap<u32, Assembled>,
    /// The buffers on the card the compositor copies captures into, by sheet.
    card_buffers: std::collections::HashMap<u32, (Arc<super::CardBackdrop>, WlBuffer)>,
    /// What was last said of the scene's own window (`own_state`): none yet, the scene's defaults.
    own_said: Option<[bool; 6]>,
}

/// The Wayland objects that tell us nothing.
/// Writing through an input method (zwp_text_input_v3): Japanese, Chinese,
/// a compose key of fcitx or ibus. The compositor says when the input enters a
/// surface (the one with the keyboard); the render says which field is being
/// written in and where its cursor is; and while both hold, the input is on,
/// and what the method composes and writes goes to the render.
struct Ime {
    connection: Connection,
    manager: ZwpTextInputManagerV3,
    input: Mutex<Option<ZwpTextInputV3>>,
    state: Mutex<ImeState>,
}

#[derive(Default)]
struct ImeState {
    /// The input is on one of these surfaces: it has the keyboard.
    entered: bool,
    enabled: bool,
    /// The field the render says, and what was last told of it.
    want: Option<super::ImeField>,
    sent: Option<super::ImeField>,
    /// What has come since the last `done`, which says to apply it.
    pending: super::ImeInput,
}

static IME: std::sync::OnceLock<Ime> = std::sync::OnceLock::new();

/// Said by the render: the field being written in, or none.
pub fn ime_field(field: Option<super::ImeField>) {
    let Some(ime) = IME.get() else { return };
    let mut st = ime.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    st.want = field;
    ime_apply(ime, &mut st);
}

/// On, off, or told again where the field is: whatever the input lacks of
/// what the render wants, while it is on a surface of ours.
fn ime_apply(ime: &Ime, st: &mut ImeState) {
    if std::env::var_os("PLEAMAR_DEBUG_IME").is_some() {
        eprintln!("ime    · input {} · entered {} · enabled {} · wanted {:?}", ime.input.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_some(), st.entered, st.enabled, st.want);
    }
    let Some(input) = ime.input.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone() else { return };
    if !st.entered {
        return;
    }
    match st.want.clone() {
        None if st.enabled => {
            input.disable();
            input.commit();
            st.enabled = false;
            st.sent = None;
        }
        None => return,
        Some(w) => {
            if st.sent.as_ref() == Some(&w) {
                return;
            }
            // Turning it on forgets what it had been told: everything goes again.
            if !st.enabled {
                input.enable();
                st.enabled = true;
            }
            if let Some((text, cursor, anchor)) = &w.around {
                // The protocol's limit is 4000 bytes; a field longer than that is not told.
                if text.len() < 4000 {
                    input.set_surrounding_text(text.clone(), *cursor as i32, *anchor as i32);
                }
            }
            use zwp_text_input_v3::{ContentHint, ContentPurpose};
            let (hint, purpose) = if w.secret { (ContentHint::SensitiveData | ContentHint::HiddenText, ContentPurpose::Password) } else { (ContentHint::None, ContentPurpose::Normal) };
            input.set_content_type(hint, purpose);
            input.set_cursor_rectangle(w.caret[0], w.caret[1], w.caret[2], w.caret[3]);
            input.commit();
            st.sent = Some(w);
        }
    }
    let _ = ime.connection.flush();
}

struct ImeFor;
impl Dispatch2<ZwpTextInputV3, State> for ImeFor {
    fn event(&self, state: &mut State, _: &ZwpTextInputV3, event: zwp_text_input_v3::Event, _: &Connection, _: &QueueHandle<State>) {
        let Some(ime) = IME.get() else { return };
        if std::env::var_os("PLEAMAR_DEBUG_IME").is_some() {
            eprintln!("ime    · {event:?}");
        }
        let mut st = ime.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match event {
            zwp_text_input_v3::Event::Enter { .. } => {
                st.entered = true;
                st.enabled = false;
                st.sent = None;
                ime_apply(ime, &mut st);
            }
            // Gone to another program: off, and what was being composed is no longer shown.
            zwp_text_input_v3::Event::Leave { .. } => {
                st.entered = false;
                st.enabled = false;
                st.sent = None;
                st.pending = Default::default();
                let _ = state.to_render.send(ToRender::Ime(super::ImeInput::default()));
            }
            zwp_text_input_v3::Event::PreeditString { text, cursor_begin, cursor_end } => {
                // -1 for both: no cursor of its own inside it.
                let at = (cursor_begin >= 0 && cursor_end >= 0).then(|| (cursor_begin as usize, cursor_end as usize));
                st.pending.preedit = text.filter(|t| !t.is_empty()).map(|t| (t, at));
            }
            zwp_text_input_v3::Event::CommitString { text } => st.pending.commit = text.filter(|t| !t.is_empty()),
            zwp_text_input_v3::Event::DeleteSurroundingText { before_length, after_length } => st.pending.delete = (before_length as usize, after_length as usize),
            zwp_text_input_v3::Event::Done { .. } => {
                let input = std::mem::take(&mut st.pending);
                // What it writes changes the field: what it was told of it no longer holds.
                if input.commit.is_some() || input.delete != (0, 0) {
                    st.sent = None;
                }
                let _ = state.to_render.send(ToRender::Ime(input));
            }
            _ => {}
        }
    }
}

/// `wp_presentation`: when the compositor shows each frame. Only with the
/// monotonic clock, which is the one `Instant` keeps.
static PRESENTATION: std::sync::OnceLock<WpPresentation> = std::sync::OnceLock::new();
static MONOTONIC: AtomicBool = AtomicBool::new(false);

struct PresentationClock;
impl Dispatch2<WpPresentation, State> for PresentationClock {
    fn event(&self, _: &mut State, _: &WpPresentation, ev: wp_presentation::Event, _: &Connection, _: &QueueHandle<State>) {
        if let wp_presentation::Event::ClockId { clk_id } = ev {
            MONOTONIC.store(clk_id == libc::CLOCK_MONOTONIC as u32, Ordering::Relaxed);
        }
    }
}

/// That sheet's frame was seen at this moment, and the screen refreshes
/// every so often (0: it does not say).
struct ShownFor(u32);
impl Dispatch2<WpPresentationFeedback, State> for ShownFor {
    fn event(&self, e: &mut State, _: &WpPresentationFeedback, ev: wp_presentation_feedback::Event, _: &Connection, _: &QueueHandle<State>) {
        if let wp_presentation_feedback::Event::Presented { tv_sec_hi, tv_sec_lo, tv_nsec, refresh, .. } = ev {
            if !MONOTONIC.load(Ordering::Relaxed) {
                return;
            }
            let ns = (((tv_sec_hi as u64) << 32) | tv_sec_lo as u64).saturating_mul(1_000_000_000).saturating_add(tv_nsec as u64);
            // From the clock's nanoseconds to an `Instant`: how long ago, by the same clock now.
            let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            let (here, now) = (std::time::Instant::now(), unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) });
            if now != 0 {
                return;
            }
            let now_ns = (t.tv_sec as u64).saturating_mul(1_000_000_000).saturating_add(t.tv_nsec as u64);
            let Some(at) = here.checked_sub(std::time::Duration::from_nanos(now_ns.saturating_sub(ns))) else { return };
            let _ = e.to_render.send(ToRender::Shown(self.0, at, std::time::Duration::from_nanos(refresh as u64)));
        }
    }
}

/// What names the scene's windows to other programs (`xdg_foreign`), if the compositor has it.
static EXPORTER: std::sync::OnceLock<ZxdgExporterV2> = std::sync::OnceLock::new();
/// The exports made, kept while the windows live.
static EXPORTS: Mutex<Vec<ZxdgExportedV2>> = Mutex::new(Vec::new());

/// The handle the compositor gives a window of the scene's, by its surface's number.
struct ExportFor(u32);
impl Dispatch2<ZxdgExportedV2, State> for ExportFor {
    fn event(&self, _: &mut State, _: &ZxdgExportedV2, ev: zxdg_exported_v2::Event, _: &Connection, _: &QueueHandle<State>) {
        if let zxdg_exported_v2::Event::Handle { handle } = ev {
            let mut all = super::EXPORTED_WINDOWS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            all.retain(|(id, _)| *id != self.0);
            all.push((self.0, handle));
        }
    }
}

/// A pinch on the touchpad: what it says is how far it has opened since it
/// began; the render is told by how much since the last time.
struct PinchFor;
impl Dispatch2<ZwpPointerGesturePinchV1, State> for PinchFor {
    fn event(&self, state: &mut State, _: &ZwpPointerGesturePinchV1, event: zwp_pointer_gesture_pinch_v1::Event, _: &Connection, _: &QueueHandle<State>) {
        match event {
            zwp_pointer_gesture_pinch_v1::Event::Begin { .. } => state.pinch_scale = 1.0,
            zwp_pointer_gesture_pinch_v1::Event::Update { scale, .. } if scale > 0.0 => {
                let by = scale / state.pinch_scale;
                state.pinch_scale = scale;
                if by != 1.0 {
                    let _ = state.to_render.send(ToRender::Pinch(by as f32));
                }
            }
            _ => {}
        }
    }
}

struct Silent;
impl<I: Proxy> Dispatch2<I, State> for Silent {
    fn event(&self, _: &mut State, _: &I, _: I::Event, _: &Connection, _: &QueueHandle<State>) {}
}

/// The compositor has already shown that sheet's last frame and wants another.
/// What isn't seen —a monitor that's off— doesn't get notified: that silence is what
/// lets the render stop painting for nobody.
struct FrameFor(u32, OneFrame);
impl Dispatch2<wayland_client::protocol::wl_callback::WlCallback, State> for FrameFor {
    fn event(&self, e: &mut State, _: &wayland_client::protocol::wl_callback::WlCallback, ev: wayland_client::protocol::wl_callback::Event, _: &Connection, _: &QueueHandle<State>) {
        if let wayland_client::protocol::wl_callback::Event::Done { .. } = ev {
            self.1.answered();
            let _ = e.to_render.send(ToRender::Frame(self.0));
        }
    }
}

/// One notice asked per surface at a time. The compositor answers all of a surface's
/// notices together when it next shows it, so a second one adds nothing; and while it
/// does not show it (under the lock screen, a fullscreen window) it answers none, so
/// each one asked meanwhile was kept until then: after a night locked, hundreds of
/// thousands answered at once, more than the compositor would queue for us, and it hung up.
#[derive(Clone, Default)]
struct OneFrame(Arc<std::sync::atomic::AtomicBool>);

impl OneFrame {
    /// Whether to ask for one now: none was pending, and from now one is.
    fn take(&self) -> bool {
        !self.0.swap(true, Ordering::AcqRel)
    }

    fn answered(&self) {
        self.0.store(false, Ordering::Release);
    }
}

/// The scale the compositor prefers for a surface, in 120ths.
struct ScaleFor(u32);
impl Dispatch2<WpFractionalScaleV1, State> for ScaleFor {
    fn event(&self, e: &mut State, _: &WpFractionalScaleV1, ev: wp_fractional_scale_v1::Event, _: &Connection, _: &QueueHandle<State>) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = ev {
            let scale = scale as f32 / 120.0;
            if let Some(p) = e.placed.iter_mut().find(|p| p.id == self.0) {
                p.scale = scale;
            }
            let _ = e.to_render.send(ToRender::Scale(self.0, scale));
        }
    }
}

impl State {
    /// How many surfaces of this kind go on this monitor. `k` is the monitor's
    /// number, in order of appearance: it's what `screens: each` hands out.
    /// The wgpu surface that paints on a Wayland one.
    fn wgpu_surface_for(&self, wl: &wl_surface::WlSurface) -> wgpu::Surface<'static> {
        unsafe {
            self.instance
                .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                    raw_display_handle: Some(RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
                        NonNull::new(self.connection.backend().display_ptr() as *mut _).unwrap(),
                    ))),
                    raw_window_handle: RawWindowHandle::Wayland(WaylandWindowHandle::new(NonNull::new(wl.id().as_ptr() as *mut _).unwrap())),
                })
                .expect("the graphics surface could not be created: no Vulkan or OpenGL driver took it (install your card's Vulkan driver and the Vulkan loader, vulkan-icd-loader)")
        }
    }

    fn copies_wanted_on(s: &Surface, name: &str, k: usize) -> usize {
        match &s.screens {
            Screens::All => 1,
            Screens::Named(n) => n.iter().filter(|x| x.as_str() == name).count(),
            Screens::Number(x) => (*x == k) as usize,
        }
    }

    /// Puts on a monitor the surfaces the scene asks for it.
    fn place_on(&mut self, output: &wl_output::WlOutput, qh: &QueueHandle<State>) {
        let Some(info) = self.outputs.info(output) else { return };
        let name = info.name.clone().unwrap_or_default();
        OUTPUTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(name.clone(), output.clone());
        // Which monitor number it is: the order in which the compositor counts them.
        let number = self.outputs.outputs().position(|o| &o == output).unwrap_or(0);
        let mhz = info.modes.iter().find(|m| m.current).map_or(0, |m| m.refresh_rate);
        if let Some(c) = LOCKS.get() {
            let mut m = c.monitors.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if !m.iter().any(|(s, _, _)| s == output) {
                m.push((output.clone(), name.clone(), mhz));
            }
        }
        lock_face_for_new_monitor(output, &name, number, mhz);
        self.drop_moved_copies(output, number);
        for which in 0..self.wanted.len() {
            // The lock one isn't placed: it's engaged, when the scene says so.
            if self.wanted[which].lock_screen {
                continue;
            }
            let already = self.placed.iter().filter(|p| &p.output == output && p.which == which).count();
            let wants = Self::copies_wanted_on(&self.wanted[which], &name, number);
            for k in already..wants {
            let p = &self.wanted[which];
            // The HUD only goes below the main one.
            let height = p.height + if which == 0 { self.extra_height } else { 0 };
            // A normal window isn't placed per monitor: the compositor places it.
            if p.window.is_some() && self.placed.iter().any(|x| x.which == which) {
                continue;
            }
            let wl = self.compositor.create_surface(qh);
            let said = said_of(which);
            let level = layer_of(said.level.unwrap_or(p.level));
            // `kind: window`: one of the normal windows, with its title and its frame.
            if let (Some(title), Some(pp)) = (&p.window, POPUPS.get()) {
                // `decorations: none`: no frame of the compositor's; the scene draws its own.
                let window = pp.xdg.create_window(wl, if p.frameless { WindowDecorations::None } else { WindowDecorations::RequestServer }, qh);
                window.set_title(if title.is_empty() { "pleamar" } else { title });
                window.set_app_id(p.app_id.as_deref().unwrap_or("pleamar"));
                // No smaller than what it says (`min_size:`), or than it opens at.
                let (min_w, min_h) = p.min_size.unwrap_or((p.width, p.height));
                window.set_min_size(Some((min_w, min_h + height - p.height)));
                let id = next_surface_id();
                window.commit();
                // A name for it that other programs can be given: a system dialog then belongs to it.
                if let Some(x) = EXPORTER.get() {
                    EXPORTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(x.export_toplevel(window.wl_surface(), qh, ExportFor(id)));
                }
                let role = Role::Window(window);
                let viewport = self.viewporter.as_ref().map(|v| v.get_viewport(role.wl(), qh, Silent));
                let fractional_scale = self.fractional_scales.as_ref().map(|m| m.get_fractional_scale(role.wl(), qh, ScaleFor(id)));
                let surface = self.wgpu_surface_for(role.wl());
                let output_name = self.outputs.info(output).and_then(|i| i.name).unwrap_or_default();
                let backdrop = Some(BackdropTarget::new(id, Some((output.clone(), output_name)), BackdropKind::Window));
                self.placed.push(Placed { id, which, role, output: output.clone(), viewport, _fractional_scale: fractional_scale, scale: 1.0, size: (0, 0), pending: Some((surface, name.clone(), mhz)), backdrop });
                continue;
            }
            let layer = self.layers.create_layer_surface(qh, wl, level, Some("pleamar"), Some(output));
            let reserves = p.exclusive_zone > 0 || p.reserve_while.is_some();
            let mut stretch = Stretch { width: p.width == 0, height: p.height == 0, monitor: if reserves { info.logical_size } else { None }, edges: Anchor::empty(), screen: info.logical_size, extra_height: height - p.height };
            let (edges, size) = placement(said.anchor.unwrap_or(p.anchor), stretch, (p.width, height));
            stretch.edges = edges;
            layer.set_anchor(edges);
            // The second one on the same monitor, below the first: it's for trying things out.
            let m = said.margin.unwrap_or(p.margin);
            let margin = [m[0] + k as i32 * (height as i32 + 12), m[1], m[2], m[3]];
            layer.set_margin(margin[0], margin[1], margin[2], margin[3]);
            let id = next_surface_id();
            let output_name = self.outputs.info(output).and_then(|i| i.name).unwrap_or_default();
            let backdrop = BackdropTarget::new(id, Some((output.clone(), output_name)), BackdropKind::Layer);
            backdrop.place(edges, margin);
            // One whose margins move: the pointer on it is said with how far they have taken it, from its first press.
            if p.margin_from.is_some() {
                CARRIED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(which, carried_by(edges, margin));
            }
            // Noted down, in case the scene moves it to another edge while running,
            // or a reload gives it another size, edge, margin, room or level.
            if let Some(c) = MOVABLE_LAYERS.get() {
                c.placed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((which, layer.clone(), margin, stretch, backdrop.clone()));
            }
            layer.set_size(size.0, size.1);
            // With a condition, none until the render says it holds (or what it last said, for a copy placed later).
            layer.set_exclusive_zone(if p.reserve_while.is_some() { said.zone.unwrap_or(0) } else { p.exclusive_zone });
            // If the keyboard depends on something (`exclusive while open`), it's born without it.
            layer.set_keyboard_interactivity(keyboard_interactivity(if p.keyboard_while { Keyboard::Never } else { p.keyboard }));
            // With a viewport, the logical size is fixed and the real pixels are
            // decided by the scale: that way a scale that isn't whole also works.
            // Width 0 is "the whole monitor": how much that is, the compositor will say when configuring it.
            let viewport = self.viewporter.as_ref().map(|v| v.get_viewport(layer.wl_surface(), qh, Silent));
            let fractional_scale = self.fractional_scales.as_ref().map(|m| m.get_fractional_scale(layer.wl_surface(), qh, ScaleFor(id)));
            layer.commit();
            let surface = self.wgpu_surface_for(layer.wl_surface());
            let backdrop = Some(backdrop);
            self.placed.push(Placed { id, which, role: Role::Layer(layer), output: output.clone(), viewport, _fractional_scale: fractional_scale, scale: 1.0, size: (0, 0), pending: Some((surface, name.clone(), mhz)), backdrop });
            LAYERS_PLACED.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// A copy handed out by number (`screens: each`, copy k on monitor k) that this monitor's number no longer gives it goes away. The monitors
    /// are numbered in the order the compositor lists them, and that order changes when one comes or goes: one switched on after the session
    /// started, or woken from standby, is listed again, last, and the others move up. Each was given the copy of its new number, and kept the
    /// one of its old number too: the same copy on two monitors, so the bar and the desktop widgets showed twice and the panels opened on the
    /// wrong one, until the program was started again. The copy itself (its springs, its facts) lives on in the render, and shows again where
    /// its number now is.
    fn drop_moved_copies(&mut self, output: &wl_output::WlOutput, number: usize) {
        let moved = |p: &Placed, wanted: &[Surface]| {
            &p.output == output
                && matches!(p.role, Role::Layer(_))
                && wanted.get(p.which).is_some_and(|s| matches!(s.screens, Screens::Number(x) if x != number))
        };
        let wanted = &self.wanted;
        for p in self.placed.iter().filter(|p| moved(p, wanted)) {
            let _ = self.to_render.send(ToRender::SheetGone(p.id));
            if let Some(c) = MOVABLE_LAYERS.get() {
                c.placed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(|(_, layer, _, _, _)| layer.wl_surface() != p.role.wl());
            }
        }
        self.placed.retain(|p| !moved(p, wanted));
    }

    /// Every monitor gets again what its number gives it: when one comes or goes the others' numbers change, and the compositor need not say
    /// anything else about them.
    fn place_on_all(&mut self, qh: &QueueHandle<State>, except: Option<&wl_output::WlOutput>) {
        let all: Vec<wl_output::WlOutput> = self.outputs.outputs().filter(|o| Some(o) != except && self.announced.contains(o)).collect();
        for o in &all {
            self.place_on(o, qh);
        }
    }

    /// What the render asked to move (`rescreen`): each surface's layers off
    /// the monitors it no longer names, and onto the one it does. The render
    /// keeps its sheet's state, as for a monitor that comes back.
    fn rescreen(&mut self, qh: &QueueHandle<State>) {
        let asked = std::mem::take(&mut *RESCREENS.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        if asked.is_empty() {
            return;
        }
        for (which, screen) in asked {
            let Some(s) = self.wanted.get_mut(which) else { continue };
            let names = crate::scene::monitor_names(&screen);
            if s.screens == Screens::Named(names.clone()) && self.placed.iter().any(|p| p.which == which) {
                continue;
            }
            s.screens = Screens::Named(names.clone());
            let outputs = &self.outputs;
            let leaves = |p: &Placed| p.which == which && matches!(p.role, Role::Layer(_)) && !outputs.info(&p.output).and_then(|i| i.name).is_some_and(|n| names.contains(&n));
            for p in self.placed.iter().filter(|p| leaves(p)) {
                let _ = self.to_render.send(ToRender::SheetGone(p.id));
                forget_parent(p.role.wl());
                if let Some(c) = MOVABLE_LAYERS.get() {
                    c.placed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(|(_, layer, _, _, _)| layer.wl_surface() != p.role.wl());
                }
            }
            self.placed.retain(|p| !leaves(p));
            let here: Vec<String> = self.outputs.outputs().filter_map(|o| self.outputs.info(&o).and_then(|i| i.name)).collect();
            let away: Vec<&String> = names.iter().filter(|n| !here.contains(n)).collect();
            let said = if names.is_empty() { "no monitor".to_owned() } else { screen.clone() };
            if away.is_empty() {
                println!("wayland · surface {which} to {said}");
            } else {
                let away: Vec<&str> = away.iter().map(|n| n.as_str()).collect();
                println!("wayland · surface {which} to {said} ({} not plugged in: there once it is)", away.join(", "));
            }
        }
        self.place_on_all(qh, None);
    }

    fn remove_from(&mut self, output: &wl_output::WlOutput) {
        OUTPUTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(|_, o| o != output);
        if let Some(c) = LOCKS.get() {
            c.monitors.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(|(s, _, _)| s != output);
        }
        for id in lock_face_for_gone_monitor(output) {
            let _ = self.to_render.send(ToRender::SheetGone(id));
        }
        for p in self.placed.iter().filter(|p| &p.output == output) {
            let _ = self.to_render.send(ToRender::SheetGone(p.id));
            forget_parent(p.role.wl());
            if let Some(c) = MOVABLE_LAYERS.get() {
                c.placed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(|(_, layer, _, _, _)| layer.wl_surface() != p.role.wl());
            }
        }
        self.placed.retain(|p| &p.output != output);
    }
}

// ── popups ────────────────────────────────────────────────────────

/// What's needed to open a popup from the render thread, which is the one
/// that knows when it's time. Wayland objects can be used from any
/// thread; what happens to them afterwards arrives on the usual one, through `PopupHandler`.
struct Popups {
    qh: QueueHandle<State>,
    compositor: CompositorState,
    xdg: XdgShell,
    connection: Connection,
    instance: wgpu::Instance,
    viewporter: Option<WpViewporter>,
    fractional_scales: Option<WpFractionalScaleManagerV1>,
    cursors: Arc<Mutex<Option<WpCursorShapeDeviceV1>>>,
    serial: Arc<AtomicU32>,
    /// What the next one hangs from: the surface where the mouse was last seen.
    parent: Mutex<Option<Parent>>,
    seat: Mutex<Option<wl_seat::WlSeat>>,
    /// The last press: with it one can ask for a click outside to close it.
    /// The last press (or key): its serial, when, and the seat it came from —an agent's
    /// hands are a seat of their own—. A grab or a move asked with another seat's serial
    /// is refused: clicking outside a popup an agent opened did not close it.
    last_press: Mutex<Option<(u32, std::time::Instant, Option<wl_seat::WlSeat>)>>,
    open: Mutex<Vec<OpenPopup>>,
}

/// What a popup hangs from: a layer (a panel) or a normal window (`kind: window`).
#[derive(Clone)]
enum ParentSurface {
    Layer(LayerSurface),
    Window(Window),
}

impl ParentSurface {
    fn wl(&self) -> &wl_surface::WlSurface {
        match self {
            ParentSurface::Layer(l) => l.wl_surface(),
            ParentSurface::Window(w) => w.wl_surface(),
        }
    }

    fn of(role: &Role) -> ParentSurface {
        match role {
            Role::Layer(l) => ParentSurface::Layer(l.clone()),
            Role::Window(w) => ParentSurface::Window(w.clone()),
        }
    }
}

#[derive(Clone)]
struct Parent {
    surface: ParentSurface,
    /// Where it is: a popup is where its parent is, plus whatever the compositor says.
    backdrop: Option<Arc<BackdropTarget>>,
    scale: f32,
    name: String,
    mhz: i32,
}

struct OpenPopup {
    k: usize,
    id: u32,
    backdrop: Option<Arc<BackdropTarget>>,
    origin: (f32, f32),
    size: (u32, u32),
    // In order: first what paints is released, then the surface.
    pending: Option<wgpu::Surface<'static>>,
    viewport: Option<WpViewport>,
    _fractional_scale: Option<WpFractionalScaleV1>,
    parent: Parent,
    popup: Popup,
}

// ── the lock ──────────────────────────────────────────────────────

/// The lock screen (`kind: lock`). It's not a surface painted
/// on top of everything: it's the `ext-session-lock` protocol, with which the COMPOSITOR
/// guarantees that while it lasts nothing else is seen or touched, on any
/// monitor. That's why it doesn't exist until it's engaged, and that's why the render opens it
/// —it's the one that knows when the scene's `open:` becomes true— just like
/// a popup. What happens afterwards arrives on the usual thread.
///
/// And one thing you need to know before using it: if whoever locks dies with
/// the lock engaged, the session STAYS locked. It's on purpose —the opposite
/// would be that killing the locker unlocked it— and it's what forces this to
/// never fail halfway.
struct Locks {
    qh: QueueHandle<State>,
    compositor: CompositorState,
    manager: smithay_client_toolkit::session_lock::SessionLockState,
    connection: Connection,
    instance: wgpu::Instance,
    viewporter: Option<WpViewporter>,
    fractional_scales: Option<WpFractionalScaleManagerV1>,
    /// The monitors there are now, with their name and their refresh rate: the
    /// Wayland thread keeps them up to date, and one is needed per face.
    monitors: Mutex<Vec<(wl_output::WlOutput, String, i32)>>,
    engaged: Mutex<Option<Engaged>>,
    /// For the plain covers of the monitors the scene is not on.
    shm: Option<WlShm>,
    /// What a face needs to be handed to the render outside a configure (a
    /// cover that becomes the scene: see `promote_first_cover`).
    to_render: Sender<ToRender>,
    cursors: Arc<Mutex<Option<WpCursorShapeDeviceV1>>>,
    serial: Arc<AtomicU32>,
}

struct Engaged {
    /// The lock surface, or its copies (`screens: each`: copy k on monitor k): each one asked
    /// by the render, one after another. A monitor shows the first copy whose `screens:` takes it.
    copies: Vec<LockCopy>,
    lock: smithay_client_toolkit::session_lock::SessionLock,
    faces: Vec<LockFace>,
    /// Faces whose monitor has gone but that the render still paints: they are
    /// destroyed only once it has let go of them (`sheet_released`). Destroying
    /// the surface under a swapchain that still uses it is a protocol error, and
    /// the compositor ends the locker for it.
    retiring: Vec<LockFace>,
}

/// One copy of the lock surface: which one of the scene's, the box it declares (`size:`),
/// which gets centred on each monitor, where its piece of the plane lands, and which
/// monitors show it (`screens:`; a monitor that arrives while locked follows the same rule).
#[derive(Clone)]
struct LockCopy {
    which: usize,
    bounds: (u32, u32),
    origin: (f32, f32),
    screens: Screens,
}

impl Engaged {
    /// The copy a monitor shows, if any does.
    fn copy_for(&self, name: &str, number: usize) -> Option<LockCopy> {
        self.copies.iter().find(|k| lock_shows(&k.screens, name, number)).cloned()
    }
}

/// The lock surface of ONE monitor.
struct LockFace {
    /// The copy of the scene it shows (none for a black cover).
    copy: Option<LockCopy>,
    id: u32,
    // In order: first what paints is released, then the surface.
    pending: Option<wgpu::Surface<'static>>,
    viewport: Option<WpViewport>,
    _fractional_scale: Option<WpFractionalScaleV1>,
    name: String,
    mhz: i32,
    /// Where it looks on the plane: the scene's origin minus whatever is needed
    /// for its box to end up centred. It's known when configuring it.
    view_origin: (f32, f32),
    /// A monitor the scene is not on (`screens:`): it gets a black cover, and
    /// this is its buffer once configured.
    cover: Option<Option<(WlShmPool, WlBuffer, std::os::fd::OwnedFd, (u32, u32))>>,
    /// The monitor it covers: when that one goes, so does the face.
    output: wl_output::WlOutput,
    surface: smithay_client_toolkit::session_lock::SessionLockSurface,
}

static LOCKS: std::sync::OnceLock<Locks> = std::sync::OnceLock::new();

/// Engages the lock with the lock surface, or all its copies at once (`screens: each`: copy k
/// on monitor k), each `(which, (bounds, origin, screens))`; an empty list releases it. The
/// render calls it, having already released what it painted before releasing it. Every monitor
/// gets its face when it is engaged: the first copy whose `screens:` takes it, or a black cover.
/// (Changing a monitor's face once the lock holds it is refused by compositors.)
/// `false`: it could not be asked yet (the Wayland side is not ready): ask again.
pub fn lock_screen(copies: Vec<(usize, ((u32, u32), (f32, f32), Screens))>) -> bool {
    let Some(c) = LOCKS.get() else { return false };
    let mut engaged = c.engaged.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if copies.is_empty() {
        if let Some(e) = engaged.take() {
            e.lock.unlock();
            drop(e);
            let _ = c.connection.flush();
            println!("lock   · unlocked");
        }
        return true;
    }
    if engaged.is_some() {
        return true;
    }
    let copies: Vec<LockCopy> = copies.into_iter().map(|(which, (bounds, origin, screens))| LockCopy { which, bounds, origin, screens }).collect();
    let lock = match c.manager.lock(&c.qh) {
        Ok(l) => l,
        Err(_) => {
            eprintln!("lock   · this compositor has no ext-session-lock: the session cannot be locked from here");
            return true;
        }
    };
    // One face per monitor, and all at once: until they're all there, the
    // compositor doesn't consider the session locked. The monitors the scene is
    // not on (`screens:`) are covered all the same, in black.
    let monitors = c.monitors.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let names: Vec<&str> = monitors.iter().map(|(_, name, _)| name.as_str()).collect();
    let screens: Vec<&Screens> = copies.iter().map(|k| &k.screens).collect();
    let chosen = lock_faces(&screens, &names);
    let first = copies[0].clone();
    let faces = monitors
        .iter()
        .zip(chosen)
        .map(|((output, name, mhz), copy)| lock_face(c, &lock, output, name, *mhz, copy.map(|k| copies[k].clone()), &first))
        .collect();
    drop(monitors);
    *engaged = Some(Engaged { copies, lock, faces, retiring: Vec::new() });
    let _ = c.connection.flush();
    true
}

/// The lock face of one monitor: the scene, if `shows`, or else a plain black
/// cover, far from anything of the scene so that the mouse over it touches nothing.
fn lock_face(c: &Locks, lock: &smithay_client_toolkit::session_lock::SessionLock, output: &wl_output::WlOutput, name: &str, mhz: i32, copy: Option<LockCopy>, first: &LockCopy) -> LockFace {
    let wl = c.compositor.create_surface(&c.qh);
    let id = next_surface_id();
    let surface = lock.create_lock_surface(wl, output, &c.qh);
    // Without shared memory there is no black cover: the first copy is shown instead.
    let copy = match copy {
        Some(k) => k,
        None if c.shm.is_none() => first.clone(),
        None => return LockFace { copy: None, id, pending: None, viewport: None, _fractional_scale: None, name: name.to_string(), mhz, view_origin: (-1e7, -1e7), cover: Some(None), output: output.clone(), surface },
    };
    let (viewport, fractional_scale, paints) = lock_scene_parts(c, surface.wl_surface(), id);
    let origin = copy.origin;
    LockFace { copy: Some(copy), id, pending: paints, viewport, _fractional_scale: fractional_scale, name: name.to_string(), mhz, view_origin: origin, cover: None, output: output.clone(), surface }
}

/// What a face that shows the scene paints with, on its surface: its viewport, its
/// fractional scale and the surface the render presents to.
fn lock_scene_parts(c: &Locks, wl: &wl_surface::WlSurface, id: u32) -> (Option<WpViewport>, Option<WpFractionalScaleV1>, Option<wgpu::Surface<'static>>) {
    let viewport = c.viewporter.as_ref().map(|v| v.get_viewport(wl, &c.qh, Silent));
    let fractional_scale = c.fractional_scales.as_ref().map(|m| m.get_fractional_scale(wl, &c.qh, ScaleFor(id)));
    let paints = unsafe {
        c.instance
            .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: Some(RawDisplayHandle::Wayland(WaylandDisplayHandle::new(NonNull::new(c.connection.backend().display_ptr() as *mut _).unwrap()))),
                raw_window_handle: RawWindowHandle::Wayland(WaylandWindowHandle::new(NonNull::new(wl.id().as_ptr() as *mut _).unwrap())),
            })
            .ok()
    };
    (viewport, fractional_scale, paints)
}

/// A face that shows the scene, configured at `size`: placed (its box centred on its
/// monitor) and handed to the render, once, with the surface it presents to.
fn lock_face_to_render(c: &Locks, face: &mut LockFace, size: (u32, u32)) {
    let (which, bounds, origin) = face.copy.as_ref().map_or((0, (0, 0), (0.0, 0.0)), |k| (k.which, k.bounds, k.origin));
    if let Some(v) = &face.viewport {
        v.set_destination(size.0 as i32, size.1 as i32);
    }
    // Its box, centred on THIS monitor: what's left over around it is also
    // seen, so the background is painted large and each monitor shows its own part.
    face.view_origin = (origin.0 - (size.0 as f32 - bounds.0 as f32) / 2.0, origin.1 - (size.1 as f32 - bounds.1 as f32) / 2.0);
    if let Some(paints) = face.pending.take() {
        let _ = c.to_render.send(ToRender::Sheet(Box::new(gpu::NewSheet {
            id: face.id,
            target: gpu::Target::Surface(paints),
            window: Box::new(WaylandWindow { wl: face.surface.wl_surface().clone(), compositor: c.compositor.clone(), cursors: c.cursors.clone(), serial: c.serial.clone(), layer: None, toplevel: None, qh: c.qh.clone(), id: face.id, effect: Mutex::new(None), backdrop: None, lock: true, shown: Default::default(), viewport: face.viewport.is_some(), frame: Default::default() }),
            scale: 1.0,
            size,
            mhz: face.mhz,
            name: format!("{} (lock)", face.name),
            view: gpu::View { surface: which, popup: None, origin: face.view_origin, size: (size.0 as f32, size.1 as f32) },
        })));
    }
}

/// Which copy of the lock each monitor shows (`None`: a black cover): the first whose `screens:`
/// takes it. With `screens: each`, copy k on monitor k. On none of them (the monitors it names
/// are unplugged), the first copy on all: a lock with nowhere to type the password would be no way back.
fn lock_faces(copies: &[&Screens], monitors: &[&str]) -> Vec<Option<usize>> {
    let chosen: Vec<Option<usize>> = monitors.iter().enumerate().map(|(number, name)| copies.iter().position(|s| lock_shows(s, name, number))).collect();
    if chosen.iter().all(Option::is_none) && !copies.is_empty() {
        return vec![Some(0); monitors.len()];
    }
    chosen
}

/// Which monitors show the scene, by the lock's `screens:`.
fn lock_shows(screens: &Screens, name: &str, number: usize) -> bool {
    match screens {
        Screens::All => true,
        Screens::Named(n) => n.iter().any(|x| x == name),
        Screens::Number(x) => *x == number,
    }
}

/// A monitor that arrives while the session is locked —one that slept so deep
/// it was unplugged, and woke up— gets a face of its own. Without it the
/// compositor shows its own fallback there: still locked, but not our lock.
///
/// It shows the scene only if `screens:` names it. When none of the faces shows
/// the scene (the monitors of `screens:` are still away: on waking, the
/// compositor's stand-in FALLBACK and the first real monitor come before the
/// one the lock is meant for), the black cover waits `LOCK_GRACE` and then, if
/// still nothing shows it, becomes the scene: a lock with nowhere to type the
/// password would be no way back. Waiting is what keeps the lock off the
/// monitors that were not chosen: a face that paints is only let go of by the
/// render, so one that showed the scene at once would stay on the wrong monitor.
fn lock_face_for_new_monitor(output: &wl_output::WlOutput, name: &str, number: usize, mhz: i32) {
    let Some(c) = LOCKS.get() else { return };
    let mut engaged = c.engaged.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(e) = engaged.as_mut() else { return };
    if e.faces.iter().any(|f| &f.output == output) {
        return;
    }
    let copy = e.copy_for(name, number);
    let Some(first) = e.copies.first().cloned() else { return };
    let face = lock_face(c, &e.lock, output, name, mhz, copy, &first);
    let covered = face.cover.is_some();
    e.faces.push(face);
    let _ = c.connection.flush();
    println!("lock   · {name} arrived while locked: it has its face");
    if covered && e.faces.iter().all(|f| f.cover.is_some()) {
        std::thread::spawn(|| {
            std::thread::sleep(LOCK_GRACE);
            let Some(c) = LOCKS.get() else { return };
            let mut engaged = c.engaged.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(e) = engaged.as_mut() {
                promote_first_cover(c, e);
            }
        });
    }
}

/// How long the monitors of `screens:` are waited for before a cover shows the scene.
const LOCK_GRACE: std::time::Duration = std::time::Duration::from_secs(4);

/// If what there is are only black covers, the first of them becomes the scene.
/// It becomes it in place, on its own lock surface: a monitor may have only one,
/// and destroying the cover to make another is not enough everywhere —smithay
/// (pleamar-wm) remembers every monitor that ever had one, until the unlock, and
/// ended the locker for the second one with `Output is already locked`—.
fn promote_first_cover(c: &Locks, e: &mut Engaged) {
    if e.faces.is_empty() || !e.faces.iter().all(|f| f.cover.is_some()) {
        return;
    }
    let Some(first) = e.copies.first().cloned() else { return };
    let face = &mut e.faces[0];
    let (viewport, fractional_scale, paints) = lock_scene_parts(c, face.surface.wl_surface(), face.id);
    face.viewport = viewport;
    face._fractional_scale = fractional_scale;
    face.pending = paints;
    face.view_origin = first.origin;
    face.copy = Some(first);
    // The black buffer goes (what it showed stays until the render's first frame
    // replaces it). Configured already, the face is handed to the render now: no
    // other configure need come. If not, its first configure does it.
    if let Some((pool, buffer, _fd, size)) = face.cover.take().flatten() {
        buffer.destroy();
        pool.destroy();
        lock_face_to_render(c, face, size);
    }
    let name = face.name.clone();
    let _ = c.connection.flush();
    println!("lock   · {name} shows the lock: the monitors it was meant for are not here");
}

/// A monitor that goes while the session is locked takes its face with it. A
/// face the render paints waits in `retiring` until the render has let go of it,
/// as on unlock; a cover, or a face not yet configured, is destroyed here. If
/// what is left are only black covers, the first of them becomes the scene: a
/// cover paints nothing, so it can be destroyed here, and it is destroyed before
/// the new face is made, since a monitor can only have one. Gives back the ids
/// the render has to let go of.
fn lock_face_for_gone_monitor(output: &wl_output::WlOutput) -> Vec<u32> {
    let Some(c) = LOCKS.get() else { return Vec::new() };
    let mut engaged = c.engaged.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(e) = engaged.as_mut() else { return Vec::new() };
    let mut gone = Vec::new();
    let (going, staying): (Vec<LockFace>, Vec<LockFace>) = std::mem::take(&mut e.faces).into_iter().partition(|f| &f.output == output);
    e.faces = staying;
    for f in going {
        if f.cover.is_none() && f.pending.is_none() {
            gone.push(f.id);
            e.retiring.push(f);
        }
    }
    promote_first_cover(c, e);
    let _ = c.connection.flush();
    gone
}

/// The render has let go of surface `id`: if it was the face of a monitor that
/// went while locked, it can be destroyed now.
pub fn sheet_released(id: u32) {
    let Some(c) = LOCKS.get() else { return };
    let mut engaged = c.engaged.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(e) = engaged.as_mut() else { return };
    let before = e.retiring.len();
    e.retiring.retain(|f| f.id != id);
    if e.retiring.len() != before {
        let _ = c.connection.flush();
    }
}

/// The edges it sticks to, as protocol flags. With width 0 it also
/// sticks to left and right: that's what stretches it from side to side; with
/// height 0, to the top and the bottom.
fn anchor_edges(anchor: SurfaceAnchor, full_width: bool, full_height: bool) -> Anchor {
    (match anchor {
        SurfaceAnchor::Top => Anchor::TOP,
        SurfaceAnchor::Bottom => Anchor::BOTTOM,
        SurfaceAnchor::Left => Anchor::LEFT,
        SurfaceAnchor::Right => Anchor::RIGHT,
        SurfaceAnchor::TopLeft => Anchor::TOP | Anchor::LEFT,
        SurfaceAnchor::TopRight => Anchor::TOP | Anchor::RIGHT,
        SurfaceAnchor::BottomLeft => Anchor::BOTTOM | Anchor::LEFT,
        SurfaceAnchor::BottomRight => Anchor::BOTTOM | Anchor::RIGHT,
        SurfaceAnchor::Center => Anchor::empty(),
    }) | if full_width { Anchor::LEFT | Anchor::RIGHT } else { Anchor::empty() }
        | if full_height { Anchor::TOP | Anchor::BOTTOM } else { Anchor::empty() }
}

/// How a surface stretches: the whole width, the whole height of its monitor,
/// and —for one that is both and keeps a reserve— the monitor's logical size.
#[derive(Clone, Copy)]
struct Stretch {
    width: bool,
    height: bool,
    monitor: Option<(i32, i32)>,
    /// The edges it holds now, to know along which one it asked for the monitor's size when the monitor changes (`update_output`).
    edges: Anchor,
    /// Its monitor's size even when it keeps no room, and what the HUD adds
    /// below the main one: for `reshape`, when a reload asks it to keep some.
    screen: Option<(i32, i32)>,
    extra_height: u32,
}

/// The edges it sticks to, and the size to ask for. A surface as big as the
/// monitor that keeps a reserve (`size: full, full; anchor: left; reserve: 68`)
/// cannot stick to all four edges, where layer-shell ignores any reserve: it
/// sticks to its own edge and the two across it, and asks for the monitor's
/// size along the fourth.
fn placement(anchor: SurfaceAnchor, s: Stretch, asked: (u32, u32)) -> (Anchor, (u32, u32)) {
    if let (true, true, Some((w, h))) = (s.width, s.height, s.monitor) {
        let (w, h) = (w.max(0) as u32, h.max(0) as u32);
        match anchor {
            SurfaceAnchor::Left => return (Anchor::LEFT | Anchor::TOP | Anchor::BOTTOM, (w, 0)),
            SurfaceAnchor::Right => return (Anchor::RIGHT | Anchor::TOP | Anchor::BOTTOM, (w, 0)),
            SurfaceAnchor::Top => return (Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, h)),
            SurfaceAnchor::Bottom => return (Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT, (0, h)),
            _ => {}
        }
    }
    (anchor_edges(anchor, s.width, s.height), asked)
}

/// The layers that can change edge, to reach them without going through the
/// Wayland thread. `set_anchor` and `set_margin` are requests and work while
/// running: there's no need to create the surface again, which is what left
/// Marea unable to choose a corner while recording.
struct MovableLayers {
    connection: Connection,
    /// For a round trip that wakes the event loop (`rescreen`).
    qh: QueueHandle<State>,
    placed: Mutex<Vec<(usize, LayerSurface, [i32; 4], Stretch, Arc<BackdropTarget>)>>,
    /// What the render last said of each surface while running —its room, its edge, its level—: a copy placed
    /// afterwards (a monitor that comes, or one whose number changed) is born with it. The render says each only
    /// when it changes, so a copy placed after it was said kept the scene's first values: a bar keeping no room
    /// on the second monitor, over the windows there.
    said: Mutex<std::collections::HashMap<usize, Said>>,
}

#[derive(Clone, Copy, Default)]
struct Said {
    zone: Option<i32>,
    anchor: Option<SurfaceAnchor>,
    level: Option<Level>,
    margin: Option<[i32; 4]>,
}

/// What the render last said of surface `which` (see `MovableLayers::said`).
fn said_of(which: usize) -> Said {
    MOVABLE_LAYERS.get().and_then(|c| c.said.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&which).copied()).unwrap_or_default()
}
static MOVABLE_LAYERS: std::sync::OnceLock<MovableLayers> = std::sync::OnceLock::new();
/// Surfaces the render asked to go to another monitor (`rescreen`), for the
/// event loop: it owns what each surface wants and what is placed.
static RESCREENS: Mutex<Vec<(usize, String)>> = Mutex::new(Vec::new());

/// Surface `which` to monitor `screen` (empty: none). Said to the event loop
/// with a round trip of its own, which wakes it.
pub fn rescreen(which: usize, screen: &str) {
    let Some(c) = MOVABLE_LAYERS.get() else { return };
    RESCREENS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((which, screen.to_owned()));
    c.connection.display().sync(&c.qh, Rescreen);
    let _ = c.connection.flush();
}

struct Rescreen;
impl Dispatch2<wayland_client::protocol::wl_callback::WlCallback, State> for Rescreen {
    fn event(&self, e: &mut State, _: &wayland_client::protocol::wl_callback::WlCallback, ev: wayland_client::protocol::wl_callback::Event, _: &Connection, qh: &QueueHandle<State>) {
        if let wayland_client::protocol::wl_callback::Event::Done { .. } = ev {
            e.rescreen(qh);
        }
    }
}
static LAYERS_PLACED: AtomicU64 = AtomicU64::new(0);

/// How many layers have been put on a monitor so far (see `platform::layers_placed`).
pub fn layers_placed() -> u64 {
    LAYERS_PLACED.load(Ordering::Relaxed)
}

fn layer_of(level: Level) -> Layer {
    match level {
        Level::Background => Layer::Background,
        Level::Below => Layer::Bottom,
        Level::Above => Layer::Top,
        Level::Overlay => Layer::Overlay,
    }
}

pub fn relayer(which: usize, level: Level) {
    let Some(c) = MOVABLE_LAYERS.get() else { return };
    c.said.lock().unwrap_or_else(std::sync::PoisonError::into_inner).entry(which).or_default().level = Some(level);
    let mut any = false;
    for (k, layer, _, _, _) in c.placed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter() {
        if *k == which {
            layer.set_layer(layer_of(level));
            layer.commit();
            any = true;
        }
    }
    if any {
        let _ = c.connection.flush();
    }
}

/// How far each surface whose margins move is from where they start counting, as the compositor
/// has it now: what the pointer's place on it has to be read against (see `ToRender::PointerOn`).
static CARRIED: std::sync::LazyLock<Mutex<std::collections::HashMap<usize, (f32, f32)>>> = std::sync::LazyLock::new(Default::default);

/// Where its margins put a layer stuck to those edges, from where it would be without them.
fn carried_by(edges: Anchor, m: [i32; 4]) -> (f32, f32) {
    let along = |near: bool, far: bool, a: i32, b: i32| match (near, far) {
        (true, true) => (a - b) as f32 / 2.0,
        (true, false) => a as f32,
        (false, true) => -b as f32,
        (false, false) => 0.0,
    };
    (along(edges.contains(Anchor::LEFT), edges.contains(Anchor::RIGHT), m[3], m[1]), along(edges.contains(Anchor::TOP), edges.contains(Anchor::BOTTOM), m[0], m[2]))
}

/// A layer's margins while running: `margin:` with facts in it.
pub fn remargin(which: usize, new: [i32; 4]) {
    let Some(c) = MOVABLE_LAYERS.get() else { return };
    c.said.lock().unwrap_or_else(std::sync::PoisonError::into_inner).entry(which).or_default().margin = Some(new);
    let mut goes = None;
    for (k, layer, margin, stretch, backdrop) in c.placed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter_mut() {
        if *k != which {
            continue;
        }
        CARRIED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).entry(which).or_insert_with(|| carried_by(stretch.edges, *margin));
        *margin = new;
        layer.set_margin(new[0], new[1], new[2], new[3]);
        backdrop.place(stretch.edges, new);
        layer.commit();
        goes = Some(carried_by(stretch.edges, new));
    }
    if let Some(to) = goes {
        // The pointer's events that come before this answer were still on the old place.
        c.connection.display().sync(&c.qh, Remargined(which, to));
        let _ = c.connection.flush();
    }
}

struct Remargined(usize, (f32, f32));
impl Dispatch2<wayland_client::protocol::wl_callback::WlCallback, State> for Remargined {
    fn event(&self, _: &mut State, _: &wayland_client::protocol::wl_callback::WlCallback, ev: wayland_client::protocol::wl_callback::Event, _: &Connection, _: &QueueHandle<State>) {
        if let wayland_client::protocol::wl_callback::Event::Done { .. } = ev {
            CARRIED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(self.0, self.1);
        }
    }
}

pub fn rezone(which: usize, zone: i32) {
    let Some(c) = MOVABLE_LAYERS.get() else { return };
    c.said.lock().unwrap_or_else(std::sync::PoisonError::into_inner).entry(which).or_default().zone = Some(zone);
    let mut any = false;
    for (k, layer, _, _, _) in c.placed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter() {
        if *k == which {
            layer.set_exclusive_zone(zone);
            layer.commit();
            any = true;
        }
    }
    if any {
        let _ = c.connection.flush();
    }
}

pub fn reanchor(which: usize, anchor: SurfaceAnchor) {
    let Some(c) = MOVABLE_LAYERS.get() else { return };
    c.said.lock().unwrap_or_else(std::sync::PoisonError::into_inner).entry(which).or_default().anchor = Some(anchor);
    let mut any = false;
    for (k, layer, margin, stretch, backdrop) in c.placed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter_mut() {
        if *k != which {
            continue;
        }
        let (edges, size) = placement(anchor, *stretch, (0, 0));
        stretch.edges = edges;
        layer.set_anchor(edges);
        backdrop.place(edges, *margin);
        // As big as the monitor: from one edge to another, the size along the fourth changes too.
        if stretch.width && stretch.height {
            layer.set_size(size.0, size.1);
        }
        layer.set_margin(margin[0], margin[1], margin[2], margin[3]);
        layer.commit();
        any = true;
    }
    if any {
        let _ = c.connection.flush();
    }
}

/// A surface its scene was saved with at another size, edge, margin, room or
/// level: changed on the live layer, as layer-shell allows, without creating
/// it again. The compositor answers with the new size, which the surface takes
/// as it takes any other.
pub fn reshape(which: usize, p: &crate::scene::Surface) {
    let Some(c) = MOVABLE_LAYERS.get() else { return };
    // Its edge and level are the reloaded scene's now (the render says them again if they still depend on something).
    if let Some(said) = c.said.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get_mut(&which) {
        said.anchor = None;
        said.level = None;
        said.margin = None;
    }
    let mut any = false;
    for (k, layer, margin, stretch, backdrop) in c.placed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter_mut() {
        if *k != which {
            continue;
        }
        let reserves = p.exclusive_zone > 0 || p.reserve_while.is_some();
        stretch.width = p.width == 0;
        stretch.height = p.height == 0;
        stretch.monitor = if reserves { stretch.screen } else { None };
        let (edges, size) = placement(p.anchor, *stretch, (p.width, p.height + stretch.extra_height));
        stretch.edges = edges;
        layer.set_anchor(edges);
        *margin = p.margin;
        layer.set_margin(margin[0], margin[1], margin[2], margin[3]);
        backdrop.place(edges, *margin);
        match p.margin_from {
            Some(_) => CARRIED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(which, carried_by(edges, *margin)),
            None => CARRIED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&which),
        };
        layer.set_size(size.0, size.1);
        // With a condition, the render sets its room as it holds.
        if p.reserve_while.is_none() {
            layer.set_exclusive_zone(p.exclusive_zone);
        }
        layer.set_layer(layer_of(p.level));
        layer.commit();
        any = true;
    }
    if any {
        let _ = c.connection.flush();
    }
}

static POPUPS: std::sync::OnceLock<Popups> = std::sync::OnceLock::new();

/// A layer that goes (to another monitor, or with its monitor) must not stay
/// the popups' parent: that copy would keep it alive, mapped, with its last
/// frame still on the monitor it left.
fn forget_parent(wl: &wl_surface::WlSurface) {
    if let Some(pp) = POPUPS.get() {
        let mut parent = pp.parent.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if parent.as_ref().is_some_and(|p| p.surface.wl() == wl) {
            *parent = None;
        }
    }
}

pub fn popup(k: usize, what: Option<([i32; 4], (f32, f32))>) {
    let Some(e) = POPUPS.get() else { return };
    let Some(([x, y, w, h], origin)) = what else {
        e.open.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(|a| a.k != k);
        let _ = e.connection.flush();
        return;
    };
    // Out of another popup (`parent:`): that one's surface is its parent, and its place is inside it.
    let above = super::POPUP_PARENTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().find(|(c, _)| *c == k).map(|(_, p)| *p);
    let nested = above.and_then(|p| e.open.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().find(|a| a.k == p).map(|a| (a.popup.xdg_surface().clone(), a.parent.clone(), a.backdrop.clone())));
    if above.is_some() && nested.is_none() {
        return;
    }
    let Some(parent) = nested.as_ref().map(|n| n.1.clone()).or_else(|| e.parent.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()) else { return };
    let open = || -> Option<OpenPopup> {
        let positioner = XdgPositioner::new(&e.xdg).ok()?;
        positioner.set_size(w, h);
        positioner.set_anchor_rect(x, y, 1, 1);
        {
            use smithay_client_toolkit::reexports::protocols::xdg::shell::client::xdg_positioner::{Anchor, ConstraintAdjustment, Gravity};
            positioner.set_anchor(Anchor::TopLeft);
            positioner.set_gravity(Gravity::BottomRight);
            // If it doesn't fit on the screen, let it slide until it fits.
            positioner.set_constraint_adjustment(ConstraintAdjustment::SlideX | ConstraintAdjustment::SlideY);
        }
        let wl = e.compositor.create_surface(&e.qh);
        // Out of a popup, that popup's surface; out of a window, the window's (an xdg
        // popup's own parent); out of a layer, none, and the layer takes it.
        let from_window = match &parent.surface {
            ParentSurface::Window(w) if nested.is_none() => Some(w.xdg_surface().clone()),
            _ => None,
        };
        let popup = Popup::from_surface(nested.as_ref().map(|n| &n.0).or(from_window.as_ref()), &positioner, &e.qh, wl, &e.xdg).ok()?;
        if let (None, ParentSurface::Layer(layer)) = (&nested, &parent.surface) {
            layer.get_popup(popup.xdg_popup());
        }
        // If it opens because of a click or a key a moment ago, let a click outside close it;
        // one that takes the keyboard (`keyboard: true`) grabs it whenever it can: the
        // compositor gives it the keyboard while it is open.
        let keyboard = super::KEYBOARD_POPUPS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).contains(&k);
        // With the seat that press came from (an agent's hands are a seat of their own).
        if let Some((serial, when, from)) = e.last_press.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone() {
            if let Some(seat) = from.or_else(|| e.seat.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()) {
                if keyboard || when.elapsed() < std::time::Duration::from_millis(1500) {
                    popup.xdg_popup().grab(&seat, serial);
                }
            }
        }
        let id = next_surface_id();
        let viewport = e.viewporter.as_ref().map(|v| v.get_viewport(popup.wl_surface(), &e.qh, Silent));
        let fractional_scale = e.fractional_scales.as_ref().map(|m| m.get_fractional_scale(popup.wl_surface(), &e.qh, ScaleFor(id)));
        popup.wl_surface().commit();
        let surface = unsafe {
            e.instance
                .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                    raw_display_handle: Some(RawDisplayHandle::Wayland(WaylandDisplayHandle::new(NonNull::new(e.connection.backend().display_ptr() as *mut _).unwrap()))),
                    raw_window_handle: RawWindowHandle::Wayland(WaylandWindowHandle::new(NonNull::new(popup.wl_surface().id().as_ptr() as *mut _).unwrap())),
                })
                .ok()?
        };
        // Its place on the monitor is its parent's plus its own: out of a popup, that
        // popup's (which is its own parent's plus its own, and so on up to the layer).
        let behind = match &nested {
            Some(n) => n.2.clone(),
            None => parent.backdrop.clone(),
        };
        let backdrop = behind.map(|m| {
            let d = BackdropTarget::new(id, None, BackdropKind::Popup { parent: m, offset: Mutex::new((0, 0)) });
            *d.size.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = (w as u32, h as u32);
            d
        });
        Some(OpenPopup { k, id, backdrop, origin, size: (w as u32, h as u32), pending: Some(surface), viewport, _fractional_scale: fractional_scale, parent: parent.clone(), popup })
    };
    match open() {
        Some(a) => e.open.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(a),
        None => eprintln!("popup  · the compositor did not let it open"),
    }
    let _ = e.connection.flush();
}

/// We don't open normal windows yet (it's what's left of S7), but the
/// popup protocol comes in the same package and requires this to exist.
impl WindowHandler for State {
    /// Someone clicked the close button. That one closes; if it was the last one, it's over.
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, v: &Window) {
        self.surface_gone(&v.wl_surface().clone());
        if self.placed.is_empty() {
            self.quit = true;
        }
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, v: &Window, conf: WindowConfigure, _: u32) {
        let size = (conf.new_size.0.map_or(0, |x| x.get()), conf.new_size.1.map_or(0, |x| x.get()));
        self.own_state(v.wl_surface(), &conf);
        self.configured(&v.wl_surface().clone(), size);
    }
}

impl PopupHandler for State {
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, popup: &Popup, conf: PopupConfigure) {
        let Some(e) = POPUPS.get() else { return };
        let mut open = e.open.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(a) = open.iter_mut().find(|a| a.popup.wl_surface() == popup.wl_surface()) else { return };
        // Where the compositor has put it relative to its parent: it may have
        // flipped it so that it fits.
        if let Some(BackdropKind::Popup { offset, .. }) = a.backdrop.as_ref().map(|d| &d.kind) {
            *offset.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = conf.position;
        }
        if let Some(v) = &a.viewport {
            v.set_destination(a.size.0 as i32, a.size.1 as i32);
        }
        if let Some(surface) = a.pending.take() {
            let _ = self.to_render.send(ToRender::Sheet(Box::new(gpu::NewSheet {
                id: a.id,
                target: gpu::Target::Surface(surface),
                window: Box::new(WaylandWindow { wl: a.popup.wl_surface().clone(), compositor: self.compositor.clone(), cursors: e.cursors.clone(), serial: e.serial.clone(), layer: None, toplevel: None, qh: e.qh.clone(), id: a.id, effect: Mutex::new(None), backdrop: a.backdrop.clone(), lock: false, shown: Default::default(), viewport: a.viewport.is_some(), frame: Default::default() }),
                scale: a.parent.scale,
                size: a.size,
                mhz: a.parent.mhz,
                name: format!("{} (popup)", a.parent.name),
                view: gpu::View { surface: 0, popup: Some(a.k), origin: a.origin, size: (a.size.0 as f32, a.size.1 as f32) },
            })));
        }
    }

    /// Someone clicked outside, or the compositor removed it. The render releases its stuff and closes it.
    fn done(&mut self, _: &Connection, _: &QueueHandle<Self>, popup: &Popup) {
        let Some(e) = POPUPS.get() else { return };
        if let Some(a) = e.open.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().find(|a| a.popup.wl_surface() == popup.wl_surface()) {
            let _ = self.to_render.send(ToRender::PopupClosed(a.k));
        }
    }
}

/// Puts up the surfaces the scene asks for and attends to Wayland until
/// someone closes. It keeps the thread that calls it.
/// The session's connection, made once: the one the surfaces are put up on, and
/// the display OpenGL has to know before it can paint on them (EGL makes its
/// display from it; one made from another connection does not take its surfaces).
pub fn session_connection() -> Option<Connection> {
    static C: std::sync::OnceLock<Option<Connection>> = std::sync::OnceLock::new();
    C.get_or_init(|| Connection::connect_to_env().ok()).clone()
}

/// That connection's display, as a graphics instance takes it.
pub struct SessionDisplay(Connection);
impl std::fmt::Debug for SessionDisplay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SessionDisplay")
    }
}
impl raw_window_handle::HasDisplayHandle for SessionDisplay {
    fn display_handle(&self) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
        let ptr = NonNull::new(self.0.backend().display_ptr() as *mut _).ok_or(raw_window_handle::HandleError::Unavailable)?;
        Ok(unsafe { raw_window_handle::DisplayHandle::borrow_raw(RawDisplayHandle::Wayland(WaylandDisplayHandle::new(ptr))) })
    }
}
/// What was asked of the compositor goes out at once, not with the next frame: for a request
/// that changes nothing on screen by itself (`own_window`, `begin_move`).
fn flush_now(surface: &wl_surface::WlSurface) {
    if let Some(backend) = surface.backend().upgrade() {
        let _ = backend.flush();
    }
}

pub fn session_display() -> Option<SessionDisplay> {
    session_connection().map(SessionDisplay)
}

pub fn run_event_loop(wanted: Vec<Surface>, extra_height: u32, instance: wgpu::Instance, to_render: Sender<ToRender>) {
    let connection = session_connection().expect("there is no Wayland session");
    // Which display, beside its socket: `--say` prefers a scene on the caller's.
    if let Some(d) = super::display_here() {
        super::shown_on(d);
    }
    let (globals, mut events) = registry_queue_init::<State>(&connection).unwrap();
    let qh = events.handle();
    let compositor = CompositorState::bind(&globals, &qh).expect("no wl_compositor");
    if let Ok(m) = DataDeviceManagerState::bind(&globals, &qh) {
        let _ = DRAGS.set(Drags { connection: connection.clone(), qh: qh.clone(), manager: m.data_device_manager().clone(), device: Mutex::default(), press: Mutex::default(), under_way: Mutex::default(), compositor: CompositorState::bind(&globals, &qh).expect("no wl_compositor"), shm: globals.bind::<WlShm, _, _>(&qh, 1..=1, Silent).ok(), icon: Mutex::default() });
    }
    if let Ok(x) = globals.bind::<ZxdgExporterV2, _, _>(&qh, 1..=1, Silent) {
        let _ = EXPORTER.set(x);
    }
    if let Ok(manager) = globals.bind::<ZwpTextInputManagerV3, _, _>(&qh, 1..=1, Silent) {
        let _ = IME.set(Ime { connection: connection.clone(), manager, input: Mutex::default(), state: Mutex::default() });
    }
    if let Ok(p) = globals.bind::<WpPresentation, _, _>(&qh, 1..=2, PresentationClock) {
        let _ = PRESENTATION.set(p);
    }
    if let Ok(m) = globals.bind::<ExtBackgroundEffectManagerV1, _, _>(&qh, 1..=1, Silent) {
        let _ = BACKGROUND_EFFECTS.set(m);
    }
    if let Ok(m) = globals.bind::<WpSinglePixelBufferManagerV1, _, _>(&qh, 1..=1, Silent) {
        let _ = SINGLE_PIXEL.set(m);
    }
    if let Ok(global) = globals.bind::<ZwpLinuxDmabufV1, _, _>(&qh, 3..=3, Layouts) {
        let _ = DMABUFS.set(Dmabufs { global, qh: qh.clone(), connection: connection.clone() });
    }
    // Bound a second time, at 4, only for which card it paints with: there it
    // no longer says its layouts one by one, as the other one needs. The
    // answer comes with the round trips below, before the first sheet's card is chosen.
    if let Ok(v4) = globals.bind::<ZwpLinuxDmabufV1, _, _>(&qh, 4..=4, Silent) {
        v4.get_default_feedback(&qh, MainDevice);
    }
    if let (Ok(c), Ok(s)) = (globals.bind::<ZwlrScreencopyManagerV1, _, _>(&qh, 1..=3, Silent), globals.bind::<WlShm, _, _>(&qh, 1..=1, Silent)) {
        let _ = SCREENCOPY.set((c, s));
    }
    let mut state = State {
        registry: RegistryState::new(&globals),
        seats: SeatState::new(&globals, &qh),
        outputs: OutputState::new(&globals, &qh),
        layers: LayerShell::bind(&globals, &qh).expect("the compositor has no layer-shell"),
        viewporter: globals.bind(&qh, 1..=1, Silent).ok(),
        fractional_scales: globals.bind(&qh, 1..=1, Silent).ok(),
        compositor,
        connection: connection.clone(),
        qh: qh.clone(),
        capture_buffers: std::collections::HashMap::new(),
        capture_hulls: std::collections::HashMap::new(),
        card_buffers: std::collections::HashMap::new(),
        own_said: None,
        instance,
        wanted,
        extra_height,
        placed: Vec::new(),
        announced: Vec::new(),
        pointer: None,
        pointer_seats: Vec::new(),
        keyboard: None,
        cursor_shapes: CursorShapeManager::bind(&globals, &qh).ok(),
        pointer_gestures: globals.bind::<ZwpPointerGesturesV1, _, _>(&qh, 1..=1, Silent).ok(),
        pinch: None,
        pinch_scale: 1.0,
        cursors: Arc::default(),
        serial: Arc::default(),
        mods: Mods::default(),
        drag_and_drop: DataDeviceManagerState::bind(&globals, &qh).ok(),
        data_device: None,
        drag_origin: (0.0, 0.0),
        quit: false,
        to_render,
    };
    match XdgShell::bind(&globals, &qh) {
        Ok(xdg) => {
            let _ = MOVABLE_LAYERS.set(MovableLayers { connection: connection.clone(), qh: qh.clone(), placed: Mutex::default(), said: Mutex::default() });
            let _ = POPUPS.set(Popups {
                qh: qh.clone(),
                compositor: state.compositor.clone(),
                xdg,
                connection: connection.clone(),
                instance: state.instance.clone(),
                viewporter: state.viewporter.clone(),
                fractional_scales: state.fractional_scales.clone(),
                cursors: state.cursors.clone(),
                serial: state.serial.clone(),
                parent: Mutex::default(),
                seat: Mutex::default(),
                last_press: Mutex::default(),
                open: Mutex::default(),
            });
        }
        Err(_) => eprintln!("warning: the compositor has no xdg-shell; there will be no popup surfaces"),
    }
    let _ = LOCKS.set(Locks {
        qh: qh.clone(),
        compositor: state.compositor.clone(),
        manager: smithay_client_toolkit::session_lock::SessionLockState::new(&globals, &qh),
        connection: connection.clone(),
        instance: state.instance.clone(),
        viewporter: state.viewporter.clone(),
        fractional_scales: state.fractional_scales.clone(),
        monitors: Mutex::default(),
        engaged: Mutex::default(),
        shm: globals.bind::<WlShm, _, _>(&qh, 1..=1, Silent).ok(),
        to_render: state.to_render.clone(),
        cursors: state.cursors.clone(),
        serial: state.serial.clone(),
    });
    if state.viewporter.is_none() || state.fractional_scales.is_none() {
        eprintln!("warning: the compositor gives no fractional scale; it will paint at whatever whole scale it says");
    }
    // The monitors already there arrive with the first round trips; those
    // plugged in later, through `new_output`.
    events.roundtrip(&mut state).unwrap();
    events.roundtrip(&mut state).unwrap();
    for output in state.outputs.outputs().collect::<Vec<_>>() {
        state.place_on(&output, &qh);
    }
    if state.placed.is_empty() {
        eprintln!("warning: none of the monitors asked for ({:?}) is plugged in; waiting for one to appear", state.wanted.iter().map(|s| &s.screens).collect::<Vec<_>>());
    }
    while !state.quit {
        // The compositor went away (its session ended): nothing left to show on.
        if let Err(e) = events.blocking_dispatch(&mut state) {
            // Leaving the way everything leaves: the render first, then the process.
            eprintln!("wayland · the compositor is gone ({e}): leaving");
            return;
        }
    }
}

impl State {
    /// How a monitor stands, for its captures (`TURNS`).
    fn note_turn(&self, output: &wl_output::WlOutput) {
        let turn = self.outputs.info(output).map_or(0, |i| match i.transform {
            wl_output::Transform::_90 => 1,
            wl_output::Transform::_180 => 2,
            wl_output::Transform::_270 => 3,
            wl_output::Transform::Flipped => 4,
            wl_output::Transform::Flipped90 => 5,
            wl_output::Transform::Flipped180 => 6,
            wl_output::Transform::Flipped270 => 7,
            _ => 0,
        });
        TURNS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(output.id(), turn);
    }

    /// A surface was closed: its monitor left, or someone closed the window.
    fn surface_gone(&mut self, wl: &wl_surface::WlSurface) {
        if let Some(p) = self.placed.iter().find(|p| p.role.wl() == wl) {
            let _ = self.to_render.send(ToRender::SheetGone(p.id));
        }
        forget_parent(wl);
        self.placed.retain(|p| p.role.wl() != wl);
        if let Some(c) = MOVABLE_LAYERS.get() {
            c.placed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(|(_, layer, _, _, _)| layer.wl_surface() != wl);
        }
    }

    /// What the compositor says of the scene's window in each configure, as the facts
    /// `self.maximized`, `self.fullscreen`, `self.active` and what it can do with it,
    /// `self.can_minimize`, `self.can_maximize`, `self.can_fullscreen` (language 0.12). Of the
    /// scene's first window, if it has several; each one only when it changes.
    fn own_state(&mut self, wl: &wl_surface::WlSurface, conf: &WindowConfigure) {
        use smithay_client_toolkit::reexports::csd_frame::{WindowManagerCapabilities as Can, WindowState as Is};
        let first = self.placed.iter().filter(|p| matches!(p.role, Role::Window(_))).min_by_key(|p| p.which);
        if first.is_none_or(|p| p.role.wl() != wl) {
            return;
        }
        let now = [
            conf.state.contains(Is::MAXIMIZED),
            conf.state.contains(Is::FULLSCREEN),
            conf.state.contains(Is::ACTIVATED),
            conf.capabilities.contains(Can::MINIMIZE),
            conf.capabilities.contains(Can::MAXIMIZE),
            conf.capabilities.contains(Can::FULLSCREEN),
        ];
        const NAMES: [&str; 6] = ["self.maximized", "self.fullscreen", "self.active", "self.can_minimize", "self.can_maximize", "self.can_fullscreen"];
        // Before the first one, what the scene starts with (`ALWAYS_ONE` in the compiler).
        let was = self.own_said.unwrap_or([false, false, true, true, true, true]);
        for k in 0..NAMES.len() {
            if now[k] != was[k] {
                let _ = self.to_render.send(ToRender::ExternalFact(NAMES[k], if now[k] { "1" } else { "0" }.into()));
            }
        }
        self.own_said = Some(now);
    }

    /// Until the compositor configures it nothing can be attached to it: it's now
    /// that it passes into the render's hands. It works the same for a panel and for a window.
    fn configured(&mut self, wl: &wl_surface::WlSurface, new: (u32, u32)) {
        let Some(p) = self.placed.iter_mut().find(|p| p.role.wl() == wl) else { return };
        let its = &self.wanted[p.which];
        let asked = (its.width, its.height + if p.which == 0 { self.extra_height } else { 0 });
        let origin = its.origin;
        // Whatever the compositor gave; if it says 0, what was asked for.
        let size = (if new.0 > 0 { new.0 } else { asked.0 }, if new.1 > 0 { new.1 } else { asked.1 });
        if let Some(v) = &p.viewport {
            v.set_destination(size.0 as i32, size.1 as i32);
        }
        // Where it lands inside its monitor: what's needed to photograph what's behind.
        if let Some(d) = &p.backdrop {
            *d.size.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = size;
            *d.last_asked.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        }
        if let (Role::Layer(_), Some(d)) = (&p.role, &p.backdrop) {
            if let Some((w, h)) = self.outputs.info(&p.output).and_then(|i| i.logical_size) {
                *d.monitor.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((w, h));
                d.locate();
                // `monitor.width`, `monitor.height`: what the scene's own surface has around it.
                if p.which == 0 {
                    let _ = self.to_render.send(ToRender::Monitor((w as f32, h as f32)));
                }
            }
        }
        // It had already been handed over and has changed size: someone stretched the window.
        if p.pending.is_none() && p.size != size {
            let _ = self.to_render.send(ToRender::SheetSize(p.id, (size.0 as f32, size.1 as f32)));
        }
        p.size = size;
        if let Some((surface, name, mhz)) = p.pending.take() {
            if let Some(pp) = POPUPS.get() {
                // While the mouse hasn't been seen on any, popups hang from the first one:
                // a layer, or a normal window (a scene that is only a window had none, and
                // its popups never opened).
                pp.parent.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get_or_insert_with(|| Parent { surface: ParentSurface::of(&p.role), backdrop: p.backdrop.clone(), scale: p.scale, name: name.clone(), mhz });
            }
            let _ = self.to_render.send(ToRender::Sheet(Box::new(gpu::NewSheet {
                id: p.id,
                target: gpu::Target::Surface(surface),
                window: Box::new(WaylandWindow { wl: p.role.wl().clone(), compositor: self.compositor.clone(), cursors: self.cursors.clone(), serial: self.serial.clone(), layer: p.role.layer().cloned(), toplevel: p.role.toplevel(), qh: self.qh.clone(), id: p.id, effect: Mutex::new(None), backdrop: p.backdrop.clone(), lock: false, shown: Default::default(), viewport: p.viewport.is_some(), frame: Default::default() }),
                scale: p.scale,
                size,
                mhz,
                name,
                view: gpu::View { surface: p.which, popup: None, origin, size: (size.0 as f32, size.1 as f32) },
            })));
        }
    }
}

impl LayerShellHandler for State {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        self.surface_gone(layer.wl_surface());
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface, conf: LayerSurfaceConfigure, _: u32) {
        self.configured(&layer.wl_surface().clone(), conf.new_size);
    }
}

impl smithay_client_toolkit::session_lock::SessionLockHandler for State {
    /// The compositor confirms it: now, and not before, the session is locked.
    fn locked(&mut self, _: &Connection, _: &QueueHandle<Self>, _: smithay_client_toolkit::session_lock::SessionLock) {
        println!("lock   · the session is locked");
        let _ = self.to_render.send(ToRender::LockScreen(true));
    }
    /// It didn't grant it —there's already another locker—, or it has ended it.
    fn finished(&mut self, _: &Connection, _: &QueueHandle<Self>, _: smithay_client_toolkit::session_lock::SessionLock) {
        eprintln!("lock   · the compositor did not grant the lock, or ended it: is another locker running?");
        let _ = self.to_render.send(ToRender::LockScreen(false));
    }
    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: smithay_client_toolkit::session_lock::SessionLockSurface,
        conf: smithay_client_toolkit::session_lock::SessionLockSurfaceConfigure,
        _: u32,
    ) {
        let Some(c) = LOCKS.get() else { return };
        let mut engaged = c.engaged.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(e) = engaged.as_mut() else { return };
        let Some(face) = e.faces.iter_mut().find(|k| k.surface.wl_surface() == surface.wl_surface()) else { return };
        let size = conf.new_size;
        // A cover: black, as big as its monitor. Zeroed memory is black in XRGB.
        if let (Some(cover), Some(shm)) = (face.cover.as_mut(), c.shm.as_ref()) {
            let len = size.0 as usize * size.1 as usize * 4;
            if cover.as_ref().is_none_or(|(_, _, _, was)| *was != size) && len > 0 {
                let Some(fd) = memfd(len) else { return };
                // The old one's pool and buffer are let go (a proxy dropped is not destroyed: the compositor would keep them).
                if let Some((p, b, _, _)) = cover.take() {
                    b.destroy();
                    p.destroy();
                }
                let pool = shm.create_pool(std::os::fd::AsFd::as_fd(&fd), len as i32, &self.qh, Silent);
                let buffer = pool.create_buffer(0, size.0 as i32, size.1 as i32, size.0 as i32 * 4, wl_shm::Format::Xrgb8888, &self.qh, Silent);
                *cover = Some((pool, buffer, fd, size));
            }
            if let Some((_, b, _, _)) = cover {
                let wl = face.surface.wl_surface();
                wl.attach(Some(b), 0, 0);
                wl.damage_buffer(0, 0, size.0 as i32, size.1 as i32);
                wl.commit();
            }
            return;
        }
        lock_face_to_render(c, face, size);
    }
}

impl PointerHandler for State {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, pointer: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        // An agent's own seat (`cua-agent`, `cua-agent-2`): its presses are said to be its.
        let from_agent = self.pointer_seats.iter().find(|(p, _)| p == pointer).and_then(|(_, s)| self.seats.info(s)).and_then(|i| i.name).is_some_and(|n| n.starts_with("cua-agent"));
        for e in events {
            let (mut x, mut y) = (e.position.0 as f32, e.position.1 as f32);
            if let Some(pp) = POPUPS.get() {
                // Inside a popup, the mouse is in the piece of scene it shows.
                let on_lock = LOCKS.get().and_then(|c| c.engaged.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().and_then(|ec| ec.faces.iter().find(|k| k.surface.wl_surface() == &e.surface).map(|k| k.view_origin)));
                if let Some(view_origin) = on_lock {
                    (x, y) = (x + view_origin.0, y + view_origin.1);
                } else if let Some(a) = pp.open.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().find(|a| a.popup.wl_surface() == &e.surface) {
                    (x, y) = (x + a.origin.0, y + a.origin.1);
                } else if let Some(p) = self.placed.iter().find(|p| p.role.wl() == &e.surface) {
                    let info = self.outputs.info(&p.output);
                    // The mouse over a surface is in the piece of the plane it shows.
                    let origin = self.wanted[p.which].origin;
                    (x, y) = (x + origin.0, y + origin.1);
                    // Popups hang from where the mouse was last seen: a layer or a normal window.
                    {
                        *pp.parent.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Parent {
                            surface: ParentSurface::of(&p.role),
                            backdrop: p.backdrop.clone(),
                            scale: p.scale,
                            name: info.as_ref().and_then(|i| i.name.clone()).unwrap_or_default(),
                            mhz: info.as_ref().and_then(|i| i.modes.iter().find(|m| m.current).map(|m| m.refresh_rate)).unwrap_or(0),
                        });
                    }
                }
                if let PointerEventKind::Press { serial, .. } = e.kind {
                    // A press on a copy of `screens: each` is where the person is: its keys and its
                    // field are that copy's, even if the compositor kept the keyboard on another
                    // copy that asked for it as well (#156).
                    if let Some(p) = self.placed.iter().find(|p| p.role.wl() == &e.surface).filter(|p| matches!(self.wanted[p.which].screens, Screens::Number(_))) {
                        let _ = self.to_render.send(ToRender::KeyboardOn(p.which));
                    }
                    let seat = self.pointer_seats.iter().find(|(p, _)| p == pointer).map(|(_, s)| s.clone());
                    *pp.last_press.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((serial, std::time::Instant::now(), seat));
                }
            }
            // A drag out starts from the press that began it: the compositor asks for its serial.
            if let (PointerEventKind::Press { serial, .. }, Some(d)) = (&e.kind, DRAGS.get()) {
                *d.press.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((*serial, e.surface.clone()));
            }
            // `PLEAMAR_DEBUG_ZONES=1`: which surface the compositor gives the mouse to,
            // when it enters, leaves or presses —not every motion—.
            if std::env::var_os("PLEAMAR_DEBUG_ZONES").is_some() && !matches!(e.kind, PointerEventKind::Motion { .. } | PointerEventKind::Axis { .. }) {
                let which = self.placed.iter().find(|p| p.role.wl() == &e.surface).map(|p| p.which);
                eprintln!("pointer · {:?} on surface {which:?} at {:.0},{:.0}", e.kind, x, y);
            }
            // On a surface its margins carry, the pointer is said with how far it has gone.
            let carried = {
                let m = CARRIED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if m.is_empty() { None } else { self.placed.iter().find(|p| p.role.wl() == &e.surface).and_then(|p| m.get(&p.which).copied()) }
            };
            let pointer_at = |x: f32, y: f32| carried.map_or(ToRender::Pointer(Some((x, y))), |by| ToRender::PointerOn((x, y), by));
            match e.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    if let PointerEventKind::Enter { serial } = e.kind {
                        self.serial.store(serial, Ordering::Relaxed);
                        if let Some(d) = self.cursors.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref() {
                            let c = Cursor::from_code(CURSOR_SHAPE.load(Ordering::Relaxed));
                            d.set_shape(serial, shape_of(c));
                        }
                    }
                    // The mouse goes to the render, which is the one that knows what's underneath;
                    // it reaches the logic already with a name.
                    let _ = self.to_render.send(pointer_at(x, y));
                }
                PointerEventKind::Leave { .. } => {
                    let _ = self.to_render.send(ToRender::Pointer(None));
                }
                PointerEventKind::Press { button, .. } | PointerEventKind::Release { button, .. } => {
                    let down = matches!(e.kind, PointerEventKind::Press { .. });
                    // BTN_LEFT, BTN_RIGHT, BTN_MIDDLE; and the side ones (BTN_SIDE,
                    // BTN_EXTRA, BTN_FORWARD, BTN_BACK): back and forward.
                    let btn = match button {
                        0x110 => 0,
                        0x111 => 1,
                        0x112 => 2,
                        0x113..=0x116 => (button - 0x110) as u8,
                        _ => continue,
                    };
                    // As long as a scene makes no use of the right button, it closes: it's the
                    // emergency exit of a prototype without a keyboard. A scene that uses it
                    // is not a quick prototype, and a right click never closes it.
                    if btn == 1 && down && self.wanted.iter().all(|s| s.right_click_quits) {
                        self.quit = true;
                        continue;
                    }
                    let _ = self.to_render.send(pointer_at(x, y));
                    let _ = self.to_render.send(if from_agent { ToRender::AgentButton(btn, down) } else { ToRender::Button(btn, down) });
                }
                PointerEventKind::Axis { vertical, horizontal, .. } => {
                    // Wheel notches, positive upwards. A real wheel sends
                    // 120 per notch; a touchpad, pixels.
                    let notches = |a: &smithay_client_toolkit::seat::pointer::AxisScroll| {
                        if a.value120 != 0 { a.value120 as f32 / 120.0 } else if a.discrete != 0 { a.discrete as f32 } else { a.absolute as f32 / 15.0 }
                    };
                    // Up and to the left, positive; each on its own, so a
                    // scene can tell them apart (`wheel.x`, `wheel.y`).
                    let (dy, dx) = (-notches(&vertical), -notches(&horizontal));
                    if dy != 0.0 {
                        let _ = self.to_render.send(ToRender::Wheel(dy));
                    }
                    if dx != 0.0 {
                        let _ = self.to_render.send(ToRender::WheelX(dx));
                    }
                }
            }
        }
    }
}

impl State {
    /// The piece of the plane a surface of ours shows, where (0, 0) of it is: a popup's, a
    /// lock face's or a placed surface's —each copy of `screens: each` its own—. As the
    /// mouse's events add it (`pointer_frame`).
    fn plane_origin(&self, surface: &wl_surface::WlSurface) -> (f32, f32) {
        // (Where there is no xdg-shell, the mouse adds nothing either.)
        let Some(pp) = POPUPS.get() else { return (0.0, 0.0) };
        if let Some(c) = LOCKS.get() {
            if let Some(o) = c.engaged.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().and_then(|ec| ec.faces.iter().find(|k| k.surface.wl_surface() == surface).map(|k| k.view_origin)) {
                return o;
            }
        }
        if let Some(a) = pp.open.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().find(|a| a.popup.wl_surface() == surface).map(|a| a.origin) {
            return a;
        }
        self.placed.iter().find(|p| p.role.wl() == surface).map_or((0.0, 0.0), |p| self.wanted[p.which].origin)
    }
}

/// What we know how to receive, in order of preference: files, and otherwise, text.
const MIME_TYPES: [&str; 3] = ["text/uri-list", "text/plain;charset=utf-8", "text/plain"];

fn current_drag_offer(d: &wayland_client::protocol::wl_data_device::WlDataDevice) -> Option<DragOffer> {
    d.data::<DataDeviceData>()?.drag_offer()
}

/// Dragging from another application. While it lasts, the compositor doesn't send the
/// mouse the usual way: it arrives through here, and gets forwarded the same.
impl DataDeviceHandler for State {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, d: &wayland_client::protocol::wl_data_device::WlDataDevice, x: f64, y: f64, surface: &wl_surface::WlSurface) {
        if let Some(o) = current_drag_offer(d) {
            let mime = o.with_mime_types(|t| MIME_TYPES.iter().find(|q| t.iter().any(|x| x == *q)).map(|q| q.to_string()));
            o.accept_mime_type(o.serial, mime);
            o.set_actions(DndAction::Copy, DndAction::Copy);
        }
        // `drag.over`: something is being carried over the surface, not
        // yet let go. A scene can open its arms before it arrives.
        let _ = self.to_render.send(ToRender::Fact("drag.over", 1.0));
        // As the mouse is: in the piece of the plane the surface it is over shows. A copy of
        // `screens: each` shows its own piece; without this, a drag over the second monitor's
        // was heard by the first's zones until it was let go (#180).
        self.drag_origin = self.plane_origin(surface);
        let _ = self.to_render.send(ToRender::Pointer(Some((x as f32 + self.drag_origin.0, y as f32 + self.drag_origin.1))));
    }
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wayland_client::protocol::wl_data_device::WlDataDevice) {
        // Let go on it, it stays over until what was let go has arrived: the
        // zones that receive it may only be there while something is over.
        // (And where it was let go too: the zone it lands on is the one under it.)
        if !DROPPING.load(std::sync::atomic::Ordering::Acquire) {
            let _ = self.to_render.send(ToRender::Fact("drag.over", 0.0));
            let _ = self.to_render.send(ToRender::Pointer(None));
        }
    }
    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wayland_client::protocol::wl_data_device::WlDataDevice, x: f64, y: f64) {
        let _ = self.to_render.send(ToRender::Pointer(Some((x as f32 + self.drag_origin.0, y as f32 + self.drag_origin.1))));
    }
    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wayland_client::protocol::wl_data_device::WlDataDevice) {}
    fn drop_performed(&mut self, conn: &Connection, _: &QueueHandle<Self>, d: &wayland_client::protocol::wl_data_device::WlDataDevice) {
        let over_no_more = |tx: &std::sync::mpsc::Sender<ToRender>| {
            DROPPING.store(false, std::sync::atomic::Ordering::Release);
            let _ = tx.send(ToRender::Fact("drag.over", 0.0));
        };
        let Some(o) = current_drag_offer(d) else { return over_no_more(&self.to_render) };
        let Some(mime) = o.with_mime_types(|t| MIME_TYPES.iter().find(|q| t.iter().any(|x| x == *q)).map(|q| q.to_string())) else { return over_no_more(&self.to_render) };
        let Ok(mut pipe) = o.receive(mime.clone()) else { return over_no_more(&self.to_render) };
        DROPPING.store(true, std::sync::atomic::Ordering::Release);
        let _ = conn.flush();
        // Reading the pipe can take as long as the writer takes: in another thread.
        let tx = self.to_render.clone();
        std::thread::spawn(move || {
            use std::io::Read;
            let mut data = String::new();
            let _ = pipe.read_to_string(&mut data);
            o.finish();
            o.destroy();
            let _ = tx.send(ToRender::Dropped(mime, data.trim_end().to_owned()));
            DROPPING.store(false, std::sync::atomic::Ordering::Release);
            let _ = tx.send(ToRender::Fact("drag.over", 0.0));
            let _ = tx.send(ToRender::Pointer(None));
        });
    }
}

impl DataOfferHandler for State {
    fn source_actions(&mut self, _: &Connection, _: &QueueHandle<Self>, o: &mut DragOffer, _: DndAction) {
        o.set_actions(DndAction::Copy, DndAction::Copy);
    }
    fn selected_action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
}

/// What is dragged out of the scene (a zone with `carries:`): the data
/// device to start it on, the press it starts from, and while it lasts, its
/// source and what it gives for each kind asked.
struct Drags {
    connection: Connection,
    qh: QueueHandle<State>,
    manager: wayland_client::protocol::wl_data_device_manager::WlDataDeviceManager,
    device: Mutex<Option<wayland_client::protocol::wl_data_device::WlDataDevice>>,
    press: Mutex<Option<(u32, wl_surface::WlSurface)>>,
    under_way: Mutex<Option<(wayland_client::protocol::wl_data_source::WlDataSource, Vec<(String, Vec<u8>)>)>>,
    /// What makes the picture under the pointer while it lasts (`carry_icon:`): the compositor and shm to make it with, and what it is made of until it ends.
    compositor: CompositorState,
    shm: Option<WlShm>,
    icon: Mutex<Option<(wl_surface::WlSurface, WlBuffer, WlShmPool, std::os::fd::OwnedFd)>>,
}
static DRAGS: std::sync::OnceLock<Drags> = std::sync::OnceLock::new();

/// Starts dragging `text` out to whatever program it is let go on. Files and
/// links go as a list of addresses (and as their text); anything else, as text.
pub fn start_drag(text: &str, icon: Option<&str>) -> bool {
    let Some(d) = DRAGS.get() else { return false };
    let Some((serial, origin)) = d.press.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone() else { return false };
    let Some(device) = d.device.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone() else { return false };
    let offers = super::drag_offers(text);
    if offers.is_empty() {
        return false;
    }
    let source = d.manager.create_data_source(&d.qh, smithay_client_toolkit::data_device_manager::data_source::DataSourceData::<()>::default());
    for (mime, _) in &offers {
        source.offer(mime.clone());
    }
    if source.version() >= 3 {
        source.set_actions(DndAction::Copy);
    }
    // The picture under the pointer, if the zone gave one and it can be read: its top left is a little up and to the left of the pointer, so the pointer is not hidden.
    let held = icon.and_then(|path| drag_icon(d, path));
    device.start_drag(Some(&source), &origin, held.as_ref().map(|(s, _, _, _)| s), serial);
    if let Some(old) = d.icon.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
        drop_icon(old);
    }
    *d.icon.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = held;
    let _ = d.connection.flush();
    if let Some((old, _)) = d.under_way.lock().unwrap_or_else(std::sync::PoisonError::into_inner).replace((source, offers)) {
        old.destroy();
    }
    true
}

impl DataSourceHandler for State {
    fn accept_mime(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wayland_client::protocol::wl_data_source::WlDataSource, _: Option<String>) {}
    // The program it was let go on asks for it in one of the kinds offered.
    fn send_request(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &wayland_client::protocol::wl_data_source::WlDataSource, mime: String, mut pipe: WritePipe) {
        let Some(d) = DRAGS.get() else { return };
        let data = d.under_way.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().filter(|(s, _)| s == source).and_then(|(_, o)| o.iter().find(|(m, _)| *m == mime).map(|(_, b)| b.clone()));
        if let Some(bytes) = data {
            let _ = std::io::Write::write_all(&mut pipe, &bytes);
        }
    }
    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &wayland_client::protocol::wl_data_source::WlDataSource) {
        end_drag(source);
    }
    fn dnd_dropped(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wayland_client::protocol::wl_data_source::WlDataSource) {}
    fn dnd_finished(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &wayland_client::protocol::wl_data_source::WlDataSource) {
        end_drag(source);
    }
    fn action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wayland_client::protocol::wl_data_source::WlDataSource, _: DndAction) {}
}

fn end_drag(source: &wayland_client::protocol::wl_data_source::WlDataSource) {
    let Some(d) = DRAGS.get() else { return };
    let mut under_way = d.under_way.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if under_way.as_ref().is_some_and(|(s, _)| s == source) {
        *under_way = None;
        if let Some(held) = d.icon.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            drop_icon(held);
        }
    }
    source.destroy();
}

/// A PNG as the surface of a drag: read, premultiplied (what Argb8888 means) and put in shared memory. Bigger than 512 px a side, or unreadable, it is none.
fn drag_icon(d: &Drags, path: &str) -> Option<(wl_surface::WlSurface, WlBuffer, WlShmPool, std::os::fd::OwnedFd)> {
    let shm = d.shm.as_ref()?;
    // An SVG (a theme's icon) is drawn 64 px a side, reading nothing outside it; anything else, as `image` reads it.
    let is_svg = std::path::Path::new(path).extension().is_some_and(|e| e.eq_ignore_ascii_case("svg"));
    let (pixels, w, h, premultiplied) = if is_svg || std::fs::read(path).ok().is_some_and(|b| crate::text::looks_like_svg(&b)) {
        let data = std::fs::read(path).ok()?;
        let (px, w, h) = crate::text::svg_icon(&data, crate::text::DRAG_SVG_SIDE)?;
        (px, w, h, true)
    } else {
        let img = crate::picture::open(path).ok()?.to_rgba8();
        let (w, h) = img.dimensions();
        (img.into_raw(), w, h, false)
    };
    if w == 0 || h == 0 || w > 512 || h > 512 {
        return None;
    }
    let len = w as usize * h as usize * 4;
    let fd = memfd(len)?;
    // SAFETY: a mapping of the file just made, as long as it, written here and let go before it is used by anybody else.
    unsafe {
        let map = libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, std::os::fd::AsRawFd::as_raw_fd(&fd), 0);
        if map == libc::MAP_FAILED {
            return None;
        }
        let out = std::slice::from_raw_parts_mut(map as *mut u8, len);
        for (o, p) in out.chunks_exact_mut(4).zip(pixels.chunks_exact(4)) {
            let a = p[3] as u32;
            let mul = |c: u8| if premultiplied { c } else { ((c as u32 * a + 127) / 255) as u8 };
            o.copy_from_slice(&[mul(p[2]), mul(p[1]), mul(p[0]), p[3]]);
        }
        libc::munmap(map, len);
    }
    let pool = shm.create_pool(std::os::fd::AsFd::as_fd(&fd), len as i32, &d.qh, Silent);
    let buffer = pool.create_buffer(0, w as i32, h as i32, w as i32 * 4, wl_shm::Format::Argb8888, &d.qh, Silent);
    let wl = d.compositor.create_surface(&d.qh);
    let (hx, hy) = (-(w.min(28) as i32), -(h.min(28) as i32));
    if wl.version() >= 5 {
        wl.attach(Some(&buffer), 0, 0);
        wl.offset(hx, hy);
    } else {
        wl.attach(Some(&buffer), hx, hy);
    }
    wl.damage_buffer(0, 0, w as i32, h as i32);
    wl.commit();
    Some((wl, buffer, pool, fd))
}

fn drop_icon((surface, buffer, pool, _fd): (wl_surface::WlSurface, WlBuffer, WlShmPool, std::os::fd::OwnedFd)) {
    surface.destroy();
    buffer.destroy();
    pool.destroy();
}

/// Something let go on a surface whose data has not arrived yet.
static DROPPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn key_name(e: &KeyEvent) -> String {
    // As xkb calls it: `Escape`, `Return`, `BackSpace`, `a`.
    e.keysym.name().map(|n| n.trim_start_matches("XK_").to_owned()).unwrap_or_else(|| format!("{:#x}", e.keysym.raw()))
}

impl KeyboardHandler for State {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wayland_client::protocol::wl_keyboard::WlKeyboard, surface: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {
        // Which surface of the scene it went to: a copy of `screens: each` is one per
        // monitor, and the keys are that copy's, not always the first's (#156).
        let which = self.placed.iter().find(|p| p.role.wl() == surface).map(|p| p.which).or_else(|| {
            LOCKS.get().and_then(|c| c.engaged.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().and_then(|ec| ec.faces.iter().find(|k| k.surface.wl_surface() == surface).and_then(|k| k.copy.as_ref().map(|c| c.which))))
        });
        if let Some(which) = which {
            let _ = self.to_render.send(ToRender::KeyboardOn(which));
        }
        let _ = self.to_render.send(ToRender::KeyboardFocus(true));
    }
    /// Losing the keyboard is, almost always, that someone clicked somewhere else.
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wayland_client::protocol::wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {
        let _ = self.to_render.send(ToRender::KeyboardFocus(false));
    }
    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wayland_client::protocol::wl_keyboard::WlKeyboard, serial: u32, e: KeyEvent) {
        // An arrow, an F key: some compositors say they type "" rather than
        // nothing. Nothing is what they type.
        let typed = e.utf8.clone().filter(|t| !t.is_empty() && !t.chars().any(char::is_control));
        // A key is an input as a press is: a popup opened by it may grab with its serial.
        if let Some(pp) = POPUPS.get() {
            *pp.last_press.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((serial, std::time::Instant::now(), None));
        }
        let _ = self.to_render.send(ToRender::Key(key_name(&e), typed, self.mods, e.raw_code));
    }
    /// The layout as the user has it: the scene's own compositor hands the
    /// same one to its windows.
    fn update_keymap(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wayland_client::protocol::wl_keyboard::WlKeyboard, keymap: smithay_client_toolkit::seat::keyboard::Keymap<'_>) {
        super::set_host_keymap(keymap.as_string());
    }
    fn update_repeat_info(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wayland_client::protocol::wl_keyboard::WlKeyboard, info: RepeatInfo) {
        let r = match info {
            RepeatInfo::Repeat { rate, delay } => Some((delay, (1000 / rate.get()).max(1))),
            RepeatInfo::Disable => None,
        };
        match r {
            Some((delay, every)) => println!("keyboard · repeats after {delay} ms, then every {every} ms"),
            None => println!("keyboard · no repeat"),
        }
        let _ = self.to_render.send(ToRender::KeyRepeat(r));
    }
    fn repeat_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wayland_client::protocol::wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wayland_client::protocol::wl_keyboard::WlKeyboard, _: u32, e: KeyEvent) {
        let _ = self.to_render.send(ToRender::KeyReleased(key_name(&e), e.raw_code));
    }
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wayland_client::protocol::wl_keyboard::WlKeyboard, _: u32, m: Modifiers, _: RawModifiers, _: u32) {
        self.mods = Mods { ctrl: m.ctrl, alt: m.alt, shift: m.shift, logo: m.logo };
        let _ = self.to_render.send(ToRender::Mods(self.mods));
    }
}

/// The pointers of `seat`, and the rest as they were.
fn seat_pointers_apart<P, S: PartialEq>(all: Vec<(P, S)>, seat: &S) -> (Vec<P>, Vec<(P, S)>) {
    let (mut gone, mut kept) = (Vec::new(), Vec::new());
    for (p, s) in all {
        if &s == seat {
            gone.push(p);
        } else {
            kept.push((p, s));
        }
    }
    (gone, kept)
}

impl SeatHandler for State {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, c: Capability) {
        // An agent's hands under pleamar-wm (`agent on`): seats named
        // `cua-agent…`. Yours is the other one, whatever order they were
        // announced in: GTK 3 wants yours last, and taking the first one for
        // the keyboard left these windows listening to the agent's.
        let agents = self.seats.info(&seat).and_then(|i| i.name).is_some_and(|n| n.starts_with("cua-agent"));
        if agents {
            if c == Capability::Pointer && !self.pointer_seats.iter().any(|(_, s)| s == &seat) {
                if let Ok(p) = self.seats.get_pointer(qh, &seat) {
                    self.pointer_seats.push((p, seat.clone()));
                }
            }
            return;
        }
        if let Some(pp) = POPUPS.get() {
            pp.seat.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get_or_insert_with(|| seat.clone());
        }
        if c == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seats.get_pointer(qh, &seat).ok();
            if let (Some(p), Some(m)) = (&self.pointer, &self.cursor_shapes) {
                *self.cursors.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(m.get_shape_device(p, qh));
            }
            if let Some(p) = &self.pointer {
                self.pointer_seats.push((p.clone(), seat.clone()));
                // Two fingers on a touchpad, where the compositor tells of them.
                if let Some(m) = &self.pointer_gestures {
                    self.pinch = Some(m.get_pinch_gesture(p, qh, PinchFor));
                }
            }
        } else if c == Capability::Pointer {
            // Another seat's pointer: an agent's, which has hands of its own. It
            // is heard too, so that its presses are known to be its. The same
            // seat announcing its pointer again (a suspend, another VT) is not
            // another hand: a second one there heard every press twice (#173).
            if !self.pointer_seats.iter().any(|(_, s)| s == &seat) {
                if let Ok(p) = self.seats.get_pointer(qh, &seat) {
                    self.pointer_seats.push((p, seat.clone()));
                }
            }
        }
        if self.data_device.is_none() {
            self.data_device = self.drag_and_drop.as_ref().map(|m| m.get_data_device(qh, &seat));
            if let (Some(d), Some(dd)) = (DRAGS.get(), &self.data_device) {
                *d.device.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(dd.inner().clone());
            }
        }
        if c == Capability::Keyboard && self.keyboard.is_none() && self.wanted.iter().any(|s| s.keyboard != Keyboard::Never) {
            self.keyboard = self.seats.get_keyboard(qh, &seat, None).ok();
            // Your input method writes where your keyboard does.
            if let Some(ime) = IME.get() {
                ime.input.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get_or_insert_with(|| ime.manager.get_text_input(&seat, qh, ImeFor));
            }
        }
    }
    /// A compositor takes the keyboard away with its last device (a suspend,
    /// another VT) and gives it back afterwards. The one taken before is dead
    /// by then, and keeping it is what stopped `new_capability` from taking
    /// the new one: no key reached a scene again, a lock's field among them.
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, seat: wl_seat::WlSeat, c: Capability) {
        // The pointer the same way (#173): the one a seat loses is let go of, yours or an
        // agent's, so that the one it is given back is the only one that is heard.
        if c == Capability::Pointer {
            let (gone, kept) = seat_pointers_apart(std::mem::take(&mut self.pointer_seats), &seat);
            self.pointer_seats = kept;
            for p in gone {
                if self.pointer.as_ref() == Some(&p) {
                    self.pointer = None;
                    // What hung from it: its cursor's shape and its two fingers.
                    if let Some(shape) = self.cursors.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
                        shape.destroy();
                    }
                    if let Some(pinch) = self.pinch.take() {
                        pinch.destroy();
                    }
                }
                // `release` came with version 3: before it, there is only letting go.
                if p.version() >= 3 {
                    p.release();
                }
            }
            return;
        }
        // Only the seat it came from takes it away: another one losing its
        // own (an agent's, a second person's) is not yours going.
        let from_here = self
            .keyboard
            .as_ref()
            .and_then(|k| k.data::<smithay_client_toolkit::seat::keyboard::KeyboardData<Self, ()>>())
            .is_some_and(|d| d.seat() == &seat);
        if c != Capability::Keyboard || !from_here {
            return;
        }
        if let Some(k) = self.keyboard.take() {
            // `release` came with version 3: before it, there is only letting go.
            if k.version() >= 3 {
                k.release();
            }
        }
        // Whatever was held went with it, and so did the focus.
        self.mods = Mods::default();
        let _ = self.to_render.send(ToRender::KeyboardFocus(false));
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl CompositorHandler for State {
    /// The good old whole scale. It only counts if the compositor doesn't give the
    /// fractional one, which arrives by its own path.
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, wl: &wl_surface::WlSurface, scale: i32) {
        if self.fractional_scales.is_some() && self.viewporter.is_some() {
            return;
        }
        if let Some(p) = self.placed.iter_mut().find(|p| p.role.wl() == wl) {
            wl.set_buffer_scale(scale);
            p.scale = scale as f32;
            let _ = self.to_render.send(ToRender::Scale(p.id, scale as f32));
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for State {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    /// A monitor plugged in with the program running.
    fn new_output(&mut self, _: &Connection, qh: &QueueHandle<Self>, output: wl_output::WlOutput) {
        self.note_turn(&output);
        outputs_changed(&self.to_render);
        if !self.announced.contains(&output) {
            self.announced.push(output.clone());
        }
        self.place_on(&output, qh);
        self.place_on_all(qh, None);
    }
    /// What a monitor says about itself (its name, its modes) can arrive after it
    /// does, and one that came without a name was not given its surfaces: here they
    /// are. It is safe to do again: what is already on it is not made twice.
    ///
    /// A monitor changed mode (or scale, or turned). A surface that is as big as its monitor and keeps a reserve asks for the monitor's size along one
    /// edge (see `placement`), and the compositor keeps that size: after a new mode it was still the old one, and the surface stayed as it was
    /// until the program was started again. Ask again with the new size; the compositor answers with a configure, and `configured` resizes the sheet.
    fn update_output(&mut self, _: &Connection, qh: &QueueHandle<Self>, output: wl_output::WlOutput) {
        self.note_turn(&output);
        self.place_on(&output, qh);
        let Some((w, h)) = self.outputs.info(&output).and_then(|i| i.logical_size) else { return };
        if self.placed.iter().any(|p| p.which == 0 && p.output == output && matches!(p.role, Role::Layer(_))) {
            let _ = self.to_render.send(ToRender::Monitor((w as f32, h as f32)));
        }
        let Some(c) = MOVABLE_LAYERS.get() else { return };
        let mut any = false;
        for (_, layer, _, stretch, _) in c.placed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter_mut() {
            if !(stretch.width && stretch.height) || stretch.monitor.is_none() || stretch.monitor == Some((w, h)) {
                continue;
            }
            if !self.placed.iter().any(|p| p.output == output && p.role.wl() == layer.wl_surface()) {
                continue;
            }
            stretch.monitor = Some((w, h));
            let (up, down) = (stretch.edges.contains(Anchor::TOP), stretch.edges.contains(Anchor::BOTTOM));
            let (left, right) = (stretch.edges.contains(Anchor::LEFT), stretch.edges.contains(Anchor::RIGHT));
            let size = if up && down && !(left && right) {
                (w.max(0) as u32, 0)
            } else if left && right && !(up && down) {
                (0, h.max(0) as u32)
            } else {
                continue;
            };
            layer.set_size(size.0, size.1);
            layer.commit();
            any = true;
        }
        if any {
            let _ = c.connection.flush();
        }
    }
    fn output_destroyed(&mut self, _: &Connection, qh: &QueueHandle<Self>, output: wl_output::WlOutput) {
        outputs_changed(&self.to_render);
        self.announced.retain(|o| o != &output);
        self.remove_from(&output);
        self.place_on_all(qh, Some(&output));
    }
}

delegate_registry!(State);
impl ProvidesRegistryState for State {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}

smithay_client_toolkit::delegate_dispatch2!(State);

/// An icon by its name, the freedesktop way: the user's GTK icon theme and
/// the ones it inherits, then hicolor and a few common ones, in every icon
/// folder of `XDG_DATA_HOME` and `XDG_DATA_DIRS`, each theme's folders as
/// its `index.theme` lists them, from vector down to small.
///
/// The folders are read once and kept, with only the ones that exist: one
/// made afterwards (an app installed since, the first with an icon of its
/// size) would never be looked at. So a name that is not found reads them
/// again, at most every five seconds, and is looked for there.
pub fn icon(name: &str) -> Option<std::path::PathBuf> {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    static DIRS: Mutex<Option<(Instant, Arc<Vec<std::path::PathBuf>>)>> = Mutex::new(None);
    let find = |dirs: &[std::path::PathBuf]| dirs.iter().flat_map(|d| ["svg", "png"].map(|e| d.join(format!("{name}.{e}")))).find(|p| p.is_file());
    let (read, dirs) = {
        let mut kept = DIRS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (read, dirs) = kept.get_or_insert_with(|| (Instant::now(), Arc::new(icon_dirs())));
        (*read, dirs.clone())
    };
    if let Some(found) = find(&dirs) {
        return Some(found);
    }
    if read.elapsed() < Duration::from_secs(5) {
        return None;
    }
    let fresh = Arc::new(icon_dirs());
    *DIRS.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((Instant::now(), fresh.clone()));
    find(&fresh)
}

fn icon_dirs() -> Vec<std::path::PathBuf> {
    let home = std::env::var("HOME").unwrap_or_default();
    let data_home = std::env::var("XDG_DATA_HOME").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| format!("{home}/.local/share"));
    let data_dirs = std::env::var("XDG_DATA_DIRS").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let config = std::env::var("XDG_CONFIG_HOME").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| format!("{home}/.config"));
    icon_dirs_in(&home, &data_home, &data_dirs, &config)
}

/// The same, from where the home, the data folders and the settings are.
fn icon_dirs_in(home: &str, data_home: &str, data_dirs: &str, config: &str) -> Vec<std::path::PathBuf> {
    use std::path::{Path, PathBuf};
    let mut shares = vec![PathBuf::from(data_home)];
    shares.extend(data_dirs.split(':').filter(|d| !d.is_empty()).map(PathBuf::from));
    shares.push("/usr/share".into());
    // A folder listed twice is looked at once, where it came first.
    let mut seen = std::collections::HashSet::new();
    shares.retain(|s| seen.insert(s.clone()));
    let mut bases = vec![PathBuf::from(data_home).join("icons"), PathBuf::from(format!("{home}/.icons"))];
    bases.extend(shares.iter().map(|s| s.join("icons")));
    let mut seen = std::collections::HashSet::new();
    bases.retain(|b| seen.insert(b.clone()));
    let index = |theme: &str| bases.iter().map(|b| b.join(theme).join("index.theme")).find(|p| p.is_file()).and_then(|p| std::fs::read_to_string(p).ok());
    let key = |text: &str, section: &str, key: &str| -> Option<String> {
        let mut inside = false;
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                inside = line == format!("[{section}]");
            } else if inside {
                if let Some((k, v)) = line.split_once('=') {
                    if k.trim() == key {
                        return Some(v.trim().to_owned());
                    }
                }
            }
        }
        None
    };

    // The theme GTK is set to, then what it inherits, then the fallbacks.
    let user = ["gtk-4.0", "gtk-3.0"].iter()
        .filter_map(|g| std::fs::read_to_string(format!("{config}/{g}/settings.ini")).ok())
        .find_map(|t| key(&t, "Settings", "gtk-icon-theme-name"));
    let mut themes: Vec<String> = Vec::new();
    let mut queue: Vec<String> = user.into_iter().collect();
    while let Some(theme) = queue.pop() {
        if themes.contains(&theme) {
            continue;
        }
        let parents = index(&theme).and_then(|t| key(&t, "Icon Theme", "Inherits")).unwrap_or_default();
        themes.push(theme);
        queue.extend(parents.split(',').map(|p| p.trim().to_owned()).filter(|p| !p.is_empty()).rev());
    }
    for theme in ["hicolor", "Papirus", "Papirus-Dark", "Adwaita", "breeze", "breeze-dark"] {
        if !themes.iter().any(|t| t == theme) {
            themes.push(theme.into());
        }
    }

    let mut dirs = Vec::new();
    for theme in &themes {
        // Scalable first, then the largest.
        let subdirs: Vec<String> = match index(theme) {
            Some(text) => {
                let mut listed: Vec<(bool, u32, String)> = key(&text, "Icon Theme", "Directories").unwrap_or_default()
                    .split(',').map(str::trim).filter(|d| !d.is_empty())
                    .map(|d| {
                        let scalable = key(&text, d, "Type").is_some_and(|t| t == "Scalable");
                        let size = key(&text, d, "Size").and_then(|s| s.parse().ok()).unwrap_or(0);
                        (scalable, size, d.to_owned())
                    })
                    .collect();
                listed.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
                listed.into_iter().map(|(_, _, d)| d).collect()
            }
            None => {
                let sizes = ["scalable", "512x512", "256x256", "128x128", "96x96", "64x64", "48x48", "32x32", "symbolic"];
                let contexts = ["apps", "devices", "places", "status", "actions", "categories", "mimetypes"];
                // Some themes order by size/context and others by context/size.
                sizes.iter().flat_map(|s| contexts.iter().flat_map(move |c| [format!("{s}/{c}"), format!("{c}/{s}")])).collect()
            }
        };
        for base in &bases {
            let root = base.join(theme);
            if root.is_dir() {
                dirs.extend(subdirs.iter().map(|d| root.join(d)).filter(|d| d.is_dir()));
            }
        }
    }
    dirs.extend(shares.iter().map(|s| s.join("pixmaps")).filter(|d| Path::new(d).is_dir()));
    dirs
}

#[cfg(test)]
mod tests {
    use super::icon_dirs_in;

    /// Asked once, not again until answered: a surface the compositor does not show
    /// answers none, and the ones asked meanwhile all came back at once when it did.
    /// pleamar#173: a seat that loses its pointer takes its own away, and nobody else's.
    #[test]
    fn a_seat_that_loses_its_pointer_takes_only_its_own() {
        let all = vec![("yours", 1), ("agent", 2), ("yours again", 1)];
        let (gone, kept) = super::seat_pointers_apart(all, &1);
        assert_eq!(gone, ["yours", "yours again"]);
        assert_eq!(kept, [("agent", 2)]);
        let (gone, kept) = super::seat_pointers_apart(kept, &3);
        assert!(gone.is_empty());
        assert_eq!(kept.len(), 1);
    }

    #[test]
    fn one_frame_callback_at_a_time() {
        let gate = super::OneFrame::default();
        let callback = gate.clone();
        assert!(gate.take(), "nothing pending: ask");
        assert!(!gate.take(), "one pending: do not ask again");
        assert!(!gate.take());
        callback.answered();
        assert!(gate.take(), "answered: ask again");
    }

    fn file(path: &std::path::Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// The GTK theme comes first, then what it inherits, then hicolor; each
    /// theme in the folders its `index.theme` lists, vector first, then the
    /// largest; and a theme is looked for in every data folder, not only
    /// /usr/share (NixOS has none there).
    #[test]
    fn icons_are_found_the_freedesktop_way() {
        let root = std::env::temp_dir().join(format!("pleamar-icons-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (home, profile, system, config) = (root.join("home"), root.join("profile"), root.join("system"), root.join("config"));
        file(&config.join("gtk-3.0/settings.ini"), "[Settings]\ngtk-icon-theme-name=Mine-dark\n");
        file(&profile.join("icons/Mine-dark/index.theme"), "[Icon Theme]\nInherits=Mine\nDirectories=16/apps\n\n[16/apps]\nSize=16\n");
        file(&profile.join("icons/Mine-dark/16/apps/term.svg"), "");
        file(&profile.join("icons/Mine/index.theme"), "[Icon Theme]\nInherits=hicolor\nDirectories=16/apps,256/apps,scalable/apps\n\n[16/apps]\nSize=16\n\n[256/apps]\nSize=256\n\n[scalable/apps]\nSize=64\nType=Scalable\n");
        for d in ["16/apps", "256/apps", "scalable/apps"] {
            file(&profile.join(format!("icons/Mine/{d}/term.svg")), "");
        }
        file(&system.join("icons/hicolor/48x48/apps/term.png"), "");
        let data_dirs = format!("{}:{}", profile.display(), system.display());
        let dirs = icon_dirs_in(home.to_str().unwrap(), home.join(".local/share").to_str().unwrap(), &data_dirs, config.to_str().unwrap());
        let ours: Vec<String> = dirs.iter().filter(|d| d.starts_with(&root)).map(|d| d.strip_prefix(&root).unwrap().display().to_string()).collect();
        assert_eq!(
            ours,
            [
                "profile/icons/Mine-dark/16/apps",
                "profile/icons/Mine/scalable/apps",
                "profile/icons/Mine/256/apps",
                "profile/icons/Mine/16/apps",
                "system/icons/hicolor/48x48/apps",
            ]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A folder that comes up twice (the data home also in XDG_DATA_DIRS,
    /// /usr/share also at the end) is walked once.
    #[test]
    fn no_icon_folder_comes_twice() {
        let root = std::env::temp_dir().join(format!("pleamar-icons-twice-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (home, data_home, config) = (root.join("home"), root.join("data"), root.join("config"));
        file(&data_home.join("icons/hicolor/48x48/apps/a.png"), "");
        file(&data_home.join("pixmaps/b.png"), "");
        let data_dirs = format!("{0}:/usr/share:{0}:/usr/share", data_home.display());
        let dirs = icon_dirs_in(home.to_str().unwrap(), data_home.to_str().unwrap(), &data_dirs, config.to_str().unwrap());
        let mut seen = std::collections::HashSet::new();
        assert!(dirs.iter().all(|d| seen.insert(d)), "{dirs:?}");
        assert!(dirs.contains(&data_home.join("icons/hicolor/48x48/apps")));
        assert!(dirs.contains(&data_home.join("pixmaps")));
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod lock_tests {
    use super::{lock_faces, Screens};

    #[test]
    fn every_monitor_shows_the_lock_copy_it_is_for() {
        // The report (pleamar 0.7.26): four monitors —two landscape, one turned, one off and so not
        // there— and only one showed the lock. With `screens: each` each copy is asked for its
        // own monitor, and every one of them has to show its own, not only the first.
        let monitors = ["DP-1", "DP-2", "HDMI-A-1"];
        let each: Vec<Screens> = (0..3).map(Screens::Number).collect();
        assert_eq!(lock_faces(&each.iter().collect::<Vec<_>>(), &monitors), vec![Some(0), Some(1), Some(2)]);
        // Without it, the one surface on all of them.
        assert_eq!(lock_faces(&[&Screens::All], &monitors), vec![Some(0); 3]);
        // A copy whose monitor is not there (the fourth, off): the others still show theirs.
        let four: Vec<Screens> = (0..4).map(Screens::Number).collect();
        assert_eq!(lock_faces(&four.iter().collect::<Vec<_>>(), &monitors), vec![Some(0), Some(1), Some(2)]);
        // Named monitors: the rest get black covers.
        let named = Screens::Named(vec!["DP-2".into()]);
        assert_eq!(lock_faces(&[&named], &monitors), vec![None, Some(0), None]);
        // None of the named ones plugged in: the lock everywhere, never nowhere to type.
        let away = Screens::Named(vec!["eDP-1".into()]);
        assert_eq!(lock_faces(&[&away], &monitors), vec![Some(0); 3]);
    }
}
