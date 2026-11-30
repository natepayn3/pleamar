//! Where there is no Wayland (Windows, macOS): the scene's `kind: window`
//! surfaces as the system's own windows, through winit, with their scale, the
//! mouse and the keys. It is the window part of what `wayland.rs` does on Linux,
//! and the only part of the program that knows what winit is.
//!
//! A panel, a lock screen or a copy per monitor are things of a Wayland
//! compositor: they are said once and left out. The keys reach the render
//! named as xkb names them (`Return`, `BackSpace`, `a`), as they do on Linux,
//! so a scene's `on key` and a field's editing do not know where they run.

use super::PlatformWindow;
use crate::scene::{Cursor, Keyboard, Mods, Surface, ToRender};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use ::winit::application::ApplicationHandler;
use ::winit::dpi::{LogicalSize, PhysicalPosition};
use ::winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use ::winit::event_loop::{ActiveEventLoop, EventLoop};
use ::winit::keyboard::{Key, KeyLocation, NamedKey};
use ::winit::window::{CursorIcon, Fullscreen, ResizeDirection, Window, WindowId};
use xkeysym::Keysym;

/// A size the scene leaves to the monitor (`size: full`) where the monitor is not known.
const NO_MONITOR: (u32, u32) = (1280, 720);

pub fn run_event_loop(wanted: Vec<Surface>, extra_height: u32, instance: wgpu::Instance, to_render: Sender<ToRender>) {
    let events = match EventLoop::new() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("window · the system gives no windows here ({e})");
            return;
        }
    };
    let mut app = App { wanted, extra_height, instance, to_render, placed: Vec::new(), started: false, mods: Mods::default(), own_said: None };
    if let Err(e) = events.run_app(&mut app) {
        eprintln!("window · the system's event loop failed: {e}");
    }
}

struct App {
    wanted: Vec<Surface>,
    extra_height: u32,
    instance: wgpu::Instance,
    to_render: Sender<ToRender>,
    placed: Vec<Placed>,
    started: bool,
    mods: Mods,
    /// What the scene was last told of its first window (`self.maximized`…), as in `wayland.rs`.
    own_said: Option<[bool; 3]>,
}

/// One window put up, and what it is of the scene.
struct Placed {
    id: u32,
    /// Which `Surface` of the scene.
    which: usize,
    window: Arc<Window>,
    /// The piece of the scene's plane it shows starts here.
    origin: (f32, f32),
    scale: f64,
    /// In real pixels, as the render was last told.
    px: (u32, u32),
}

impl App {
    fn place_all(&mut self, el: &ActiveEventLoop) {
        let monitor = el.primary_monitor();
        let screen = monitor.as_ref().map_or(NO_MONITOR, |m| {
            let s = m.size().to_logical::<f64>(m.scale_factor());
            (s.width.round() as u32, s.height.round() as u32)
        });
        for (which, s) in self.wanted.iter().enumerate() {
            // The lock screen and the copies for other monitors need a compositor that has them.
            if s.lock_screen || s.instance > 0 {
                if s.lock_screen {
                    eprintln!("window · a lock screen is not on this system yet: left out");
                }
                continue;
            }
            let Some(title) = &s.window else {
                let name = if s.name.is_empty() { "the scene's surface".to_owned() } else { format!("the surface '{}'", s.name) };
                eprintln!("window · {name} is a panel, and panels are not on this system yet: only `kind: window` is shown");
                continue;
            };
            // The HUD only goes below the main one.
            let extra = if which == 0 { self.extra_height } else { 0 };
            let width = if s.width == 0 { screen.0 } else { s.width };
            let height = if s.height == 0 { screen.1 } else { s.height };
            // No smaller than what it says (`min_size:`), or than it opens at.
            let (min_w, min_h) = s.min_size.unwrap_or((width, height));
            let attributes = Window::default_attributes()
                .with_title(if title.is_empty() { "pleamar" } else { title.as_str() })
                .with_inner_size(LogicalSize::new(width, height + extra))
                .with_min_inner_size(LogicalSize::new(min_w, min_h + extra))
                .with_decorations(!s.frameless)
                // Not shown until it has something painted: the card takes a second or more
                // to be ready, and an empty window, white with a black strip, is all there was to see.
                .with_visible(false);
            let window = match el.create_window(attributes) {
                Ok(w) => Arc::new(w),
                Err(e) => {
                    eprintln!("window · the system did not give a window ({e})");
                    continue;
                }
            };
            let surface = self
                .instance
                .create_surface(window.clone())
                .expect("the graphics surface could not be created: no DirectX 12, Vulkan or Metal driver took it (WGPU_BACKEND chooses one)");
            let scale = window.scale_factor();
            let size = logical(window.inner_size(), scale);
            let mhz = window.current_monitor().and_then(|m| m.refresh_rate_millihertz()).unwrap_or(0) as i32;
            let name = window.current_monitor().and_then(|m| m.name()).unwrap_or_else(|| "window".into());
            let id = self.placed.len() as u32;
            let _ = self.to_render.send(ToRender::Sheet(Box::new(crate::gpu::NewSheet {
                id,
                target: crate::gpu::Target::Surface(surface),
                window: Box::new(WinitWindow { window: window.clone(), id, to_render: self.to_render.clone(), painted: Default::default() }),
                scale: scale as f32,
                size,
                mhz,
                name,
                view: crate::gpu::View { surface: which, popup: None, origin: s.origin, size: (size.0 as f32, size.1 as f32) },
            })));
            let px = (window.inner_size().width, window.inner_size().height);
            // And shown whatever happens, should the first frame never come: an error is
            // better read in a window than guessed from none.
            let late = window.clone();
            let _ = std::thread::Builder::new().name("window shown".into()).spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(6));
                late.set_visible(true);
            });
            self.placed.push(Placed { id, which, window, origin: s.origin, scale, px });
        }
        // The system repeats a key held itself (`KeyEvent::repeat`), each one handed on
        // as a press: the render repeating too would type every letter twice.
        let _ = self.to_render.send(ToRender::KeyRepeat(None));
    }

    fn own_state(&mut self, at: usize) {
        // Of the scene's first window, if it has several; each fact only when it changes.
        let first = self.placed.iter().enumerate().min_by_key(|(_, p)| p.which).map(|(k, _)| k);
        if first != Some(at) {
            return;
        }
        let w = &self.placed[at].window;
        let now = [w.is_maximized(), w.fullscreen().is_some(), w.has_focus()];
        const NAMES: [&str; 3] = ["self.maximized", "self.fullscreen", "self.active"];
        let was = self.own_said.unwrap_or([false, false, true]);
        for k in 0..NAMES.len() {
            if now[k] != was[k] {
                let _ = self.to_render.send(ToRender::ExternalFact(NAMES[k], if now[k] { "1" } else { "0" }.into()));
            }
        }
        self.own_said = Some(now);
    }

    fn key(&mut self, e: KeyEvent) {
        let name = key_name(&e);
        let code = scancode(&e);
        if e.state == ElementState::Released {
            let _ = self.to_render.send(ToRender::KeyReleased(name, code));
            return;
        }
        // What a key with Ctrl types is a shortcut's, not text: xkb says it types a control
        // character there, which Linux leaves out. (AltGr is not Ctrl here: winit tells them apart.)
        let typed = e.text.as_ref().map(|t| t.to_string()).filter(|t| !t.is_empty() && !t.chars().any(char::is_control) && !self.mods.ctrl);
        let _ = self.to_render.send(ToRender::Key(name, typed, self.mods, code));
    }
}

impl ApplicationHandler for App {
    /// Windows and macOS say it once, at the start: the windows go up then.
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.started {
            return;
        }
        self.started = true;
        self.place_all(el);
        if self.placed.is_empty() {
            eprintln!("window · nothing of this scene can be shown on this system yet: leaving");
            el.exit();
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(at) = self.placed.iter().position(|p| p.window.id() == id) else { return };
        let (sheet, which, origin, scale) = { let p = &self.placed[at]; (p.id, p.which, p.origin, p.scale) };
        match event {
            WindowEvent::CloseRequested => {
                let _ = self.to_render.send(ToRender::SheetGone(sheet));
                self.placed.remove(at);
                if self.placed.is_empty() {
                    el.exit();
                }
            }
            WindowEvent::Resized(px) => {
                // Put away (minimized), Windows says it is 0 by 0: the scene keeps the size it had.
                // Said unrounded, so that the render's pixels (size × scale) are the window's own.
                if px.width > 0 && px.height > 0 && (px.width, px.height) != self.placed[at].px {
                    self.placed[at].px = (px.width, px.height);
                    let _ = self.to_render.send(ToRender::SheetSize(sheet, ((px.width as f64 / scale) as f32, (px.height as f64 / scale) as f32)));
                }
                self.own_state(at);
            }
            // Moved to a monitor of another scale, or the scale changed: the size in
            // logical pixels follows with the `Resized` that comes after it.
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.placed[at].scale = scale_factor;
                self.placed[at].px = (0, 0);
                let _ = self.to_render.send(ToRender::Scale(sheet, scale_factor as f32));
            }
            WindowEvent::Focused(yes) => {
                if yes {
                    let _ = self.to_render.send(ToRender::KeyboardOn(which));
                } else if self.mods != Mods::default() {
                    // What was held stays here when the keyboard goes: let go of it.
                    self.mods = Mods::default();
                    let _ = self.to_render.send(ToRender::Mods(self.mods));
                }
                let _ = self.to_render.send(ToRender::KeyboardFocus(yes));
                self.own_state(at);
            }
            WindowEvent::ModifiersChanged(m) => {
                let s = m.state();
                self.mods = Mods { ctrl: s.control_key(), alt: s.alt_key(), shift: s.shift_key(), logo: s.super_key() };
                let _ = self.to_render.send(ToRender::Mods(self.mods));
            }
            // The keys the system says were already held as the window got the keyboard
            // (`is_synthetic`) are not pressed now; their release, when it comes, is real.
            WindowEvent::KeyboardInput { event, is_synthetic, .. } => {
                if !(is_synthetic && event.state == ElementState::Pressed) {
                    self.key(event);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let _ = self.to_render.send(ToRender::Pointer(Some(on_plane(position, scale, origin))));
            }
            WindowEvent::CursorLeft { .. } => {
                let _ = self.to_render.send(ToRender::Pointer(None));
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let down = state == ElementState::Pressed;
                // As Linux numbers them: left, right, middle, and the side ones (back, forward).
                let btn = match button {
                    MouseButton::Left => 0,
                    MouseButton::Right => 1,
                    MouseButton::Middle => 2,
                    MouseButton::Back => 3,
                    MouseButton::Forward => 4,
                    MouseButton::Other(_) => return,
                };
                // A scene that makes no use of the right button closes with it, as on Linux:
                // the emergency exit of a prototype without a keyboard.
                if btn == 1 && down && self.wanted.iter().all(|s| s.right_click_quits) {
                    el.exit();
                    return;
                }
                let _ = self.to_render.send(ToRender::Button(btn, down));
            }
            WindowEvent::MouseWheel { delta, .. } => {
                // Notches, positive upwards and to the left. A wheel says them in lines
                // (Windows' 120 per notch, already divided); a touchpad in pixels, which
                // count as Linux counts a touchpad's: 15 logical pixels a notch.
                let (dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (x, y),
                    MouseScrollDelta::PixelDelta(p) => ((p.x / scale / 15.0) as f32, (p.y / scale / 15.0) as f32),
                };
                if dy != 0.0 {
                    let _ = self.to_render.send(ToRender::Wheel(dy));
                }
                if dx != 0.0 {
                    let _ = self.to_render.send(ToRender::WheelX(dx));
                }
            }
            _ => {}
        }
    }
}

fn logical(px: ::winit::dpi::PhysicalSize<u32>, scale: f64) -> (u32, u32) {
    let l = px.to_logical::<f64>(scale);
    (l.width.round() as u32, l.height.round() as u32)
}

/// The mouse over a window is in the piece of the scene's plane it shows.
fn on_plane(p: PhysicalPosition<f64>, scale: f64, origin: (f32, f32)) -> (f32, f32) {
    ((p.x / scale) as f32 + origin.0, (p.y / scale) as f32 + origin.1)
}

/// A number of the key's own, the same in its press and its release: what the render tells
/// keys apart by when what they say changed in between (Shift let go before the letter).
/// It is the system's scancode, not Linux's evdev code: nothing nested reads it here.
fn scancode(e: &KeyEvent) -> u32 {
    #[cfg(any(windows, target_os = "macos"))]
    {
        use ::winit::platform::scancode::PhysicalKeyExtScancode;
        e.physical_key.to_scancode().unwrap_or(0)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = e;
        0
    }
}

/// The key as xkb calls it: `Escape`, `Return`, `BackSpace`, `a`, `A`, `KP_Enter`.
fn key_name(e: &KeyEvent) -> String {
    let left = e.location != KeyLocation::Right;
    let pad = e.location == KeyLocation::Numpad;
    let sym = match &e.logical_key {
        Key::Character(s) => match s.chars().next() {
            Some(c) if pad => keypad(c).unwrap_or_else(|| Keysym::from_char(c)),
            Some(c) => Keysym::from_char(c),
            None => Keysym::NoSymbol,
        },
        Key::Named(n) => named(*n, left, pad),
        Key::Dead(c) => dead(*c),
        _ => Keysym::NoSymbol,
    };
    match sym.name() {
        Some(n) if sym != Keysym::NoSymbol => n.trim_start_matches("XK_").to_owned(),
        _ => format!("{:#x}", scancode(e)),
    }
}

/// A key of the number pad, which xkb names apart from the row above the letters.
fn keypad(c: char) -> Option<Keysym> {
    Some(match c {
        '0'..='9' => Keysym::new(Keysym::KP_0.raw() + (c as u32 - '0' as u32)),
        '+' => Keysym::KP_Add,
        '-' => Keysym::KP_Subtract,
        '*' => Keysym::KP_Multiply,
        '/' => Keysym::KP_Divide,
        '.' => Keysym::KP_Decimal,
        ',' => Keysym::KP_Separator,
        '=' => Keysym::KP_Equal,
        _ => return None,
    })
}

/// A key that writes on the next one (´ then e is é): the system composes the letter,
/// and the dead key itself is named as xkb names it.
fn dead(c: Option<char>) -> Keysym {
    match c {
        Some('´' | '\'') => Keysym::dead_acute,
        Some('`') => Keysym::dead_grave,
        Some('^') => Keysym::dead_circumflex,
        Some('~') => Keysym::dead_tilde,
        Some('¨' | '"') => Keysym::dead_diaeresis,
        Some('¸') => Keysym::dead_cedilla,
        Some('°') => Keysym::dead_abovering,
        _ => Keysym::NoSymbol,
    }
}

fn named(n: NamedKey, left: bool, pad: bool) -> Keysym {
    use NamedKey as N;
    let side = |l: Keysym, r: Keysym| if left { l } else { r };
    match n {
        N::Enter if pad => Keysym::KP_Enter,
        N::Enter => Keysym::Return,
        N::Tab => Keysym::Tab,
        N::Space => Keysym::space,
        N::Backspace => Keysym::BackSpace,
        N::Escape => Keysym::Escape,
        N::Delete => Keysym::Delete,
        N::Insert => Keysym::Insert,
        N::Home => Keysym::Home,
        N::End => Keysym::End,
        N::PageUp => Keysym::Prior,
        N::PageDown => Keysym::Next,
        N::ArrowLeft => Keysym::Left,
        N::ArrowRight => Keysym::Right,
        N::ArrowUp => Keysym::Up,
        N::ArrowDown => Keysym::Down,
        N::Shift => side(Keysym::Shift_L, Keysym::Shift_R),
        N::Control => side(Keysym::Control_L, Keysym::Control_R),
        N::Alt => side(Keysym::Alt_L, Keysym::Alt_R),
        N::Super | N::Meta => side(Keysym::Super_L, Keysym::Super_R),
        N::AltGraph => Keysym::ISO_Level3_Shift,
        N::CapsLock => Keysym::Caps_Lock,
        N::NumLock => Keysym::Num_Lock,
        N::ScrollLock => Keysym::Scroll_Lock,
        N::PrintScreen => Keysym::Print,
        N::Pause => Keysym::Pause,
        N::ContextMenu => Keysym::Menu,
        N::AudioVolumeUp => Keysym::XF86_AudioRaiseVolume,
        N::AudioVolumeDown => Keysym::XF86_AudioLowerVolume,
        N::AudioVolumeMute => Keysym::XF86_AudioMute,
        N::MediaPlayPause => Keysym::XF86_AudioPlay,
        N::MediaStop => Keysym::XF86_AudioStop,
        N::MediaTrackNext => Keysym::XF86_AudioNext,
        N::MediaTrackPrevious => Keysym::XF86_AudioPrev,
        N::BrowserBack => Keysym::XF86_Back,
        N::BrowserForward => Keysym::XF86_Forward,
        n => {
            // F1 to F35, by their place.
            let f = [
                N::F1, N::F2, N::F3, N::F4, N::F5, N::F6, N::F7, N::F8, N::F9, N::F10, N::F11, N::F12, N::F13, N::F14, N::F15, N::F16, N::F17, N::F18, N::F19, N::F20, N::F21, N::F22, N::F23, N::F24,
                N::F25, N::F26, N::F27, N::F28, N::F29, N::F30, N::F31, N::F32, N::F33, N::F34, N::F35,
            ];
            match f.iter().position(|k| *k == n) {
                Some(k) => Keysym::new(Keysym::F1.raw() + k as u32),
                None => Keysym::NoSymbol,
            }
        }
    }
}

/// What the render asks of one of these windows.
struct WinitWindow {
    window: Arc<Window>,
    id: u32,
    to_render: Sender<ToRender>,
    /// How many frames were asked for after one was painted: the window is shown at the second.
    painted: std::sync::atomic::AtomicU32,
}

impl PlatformWindow for WinitWindow {
    /// A normal window takes the mouse all over: there is nothing to let through.
    fn update_input_region(&self, _: &[[i32; 4]]) {}

    /// Never smaller than that, from now on (`min_size:` under a `zoom:`); one smaller is made that big.
    fn set_min_size(&self, size: (u32, u32)) {
        self.window.set_min_inner_size(Some(LogicalSize::new(size.0, size.1)));
    }

    fn cursor(&self, c: Cursor) {
        self.window.set_cursor(c.name().parse::<CursorIcon>().unwrap_or_default());
    }

    /// A window has the keyboard while it is the one in front: nothing to grab.
    fn keyboard(&self, _: Keyboard) {}

    /// The system does not say when a frame was shown: the swapchain already waits for
    /// the screen (vsync) before it takes the next one, so the next one is wanted at once.
    /// Unanswered, the render took the window for one not shown and stopped painting it.
    fn request_frame(&self) {
        // The render asks for the next frame once it has painted one: by the second time the
        // window has its first frame on it, and is shown with it.
        if self.painted.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 1 {
            self.window.set_visible(true);
        }
        let _ = self.to_render.send(ToRender::Frame(self.id));
    }

    fn begin_move(&self, edges: u32) {
        let r = match edges {
            0 => self.window.drag_window(),
            1 => self.window.drag_resize_window(ResizeDirection::North),
            2 => self.window.drag_resize_window(ResizeDirection::South),
            4 => self.window.drag_resize_window(ResizeDirection::West),
            8 => self.window.drag_resize_window(ResizeDirection::East),
            5 => self.window.drag_resize_window(ResizeDirection::NorthWest),
            9 => self.window.drag_resize_window(ResizeDirection::NorthEast),
            6 => self.window.drag_resize_window(ResizeDirection::SouthWest),
            _ => self.window.drag_resize_window(ResizeDirection::SouthEast),
        };
        if let Err(e) = r {
            eprintln!("window · the system would not carry it ({e})");
        }
    }

    fn own_window(&self, what: crate::scene::OwnWindow, maximized: bool, fullscreen: bool) -> bool {
        use crate::scene::OwnWindow as W;
        let w = &self.window;
        let full = || w.set_fullscreen(Some(Fullscreen::Borderless(None)));
        match what {
            W::Minimize => w.set_minimized(true),
            W::Maximize => w.set_maximized(true),
            W::Fullscreen => full(),
            W::Restore if fullscreen => w.set_fullscreen(None),
            W::Restore => w.set_maximized(false),
            W::ToggleMaximize => w.set_maximized(!maximized),
            W::ToggleFullscreen if fullscreen => w.set_fullscreen(None),
            W::ToggleFullscreen => full(),
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_named_as_xkb_names_them() {
        assert_eq!(named(NamedKey::Enter, true, false).name(), Some("XK_Return"));
        assert_eq!(named(NamedKey::Enter, true, true).name(), Some("XK_KP_Enter"));
        assert_eq!(named(NamedKey::Backspace, true, false).name(), Some("XK_BackSpace"));
        assert_eq!(named(NamedKey::Shift, false, false).name(), Some("XK_Shift_R"));
        assert_eq!(named(NamedKey::F12, true, false).name(), Some("XK_F12"));
        assert_eq!(named(NamedKey::PageUp, true, false).name(), Keysym::Prior.name());
        assert_eq!(Keysym::from_char('a').name(), Some("XK_a"));
        assert_eq!(Keysym::from_char('ñ').name(), Some("XK_ntilde"));
        assert_eq!(keypad('7').and_then(|k| k.name()), Some("XK_KP_7"));
        assert_eq!(dead(Some('´')).name(), Some("XK_dead_acute"));
    }
}
