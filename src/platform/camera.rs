//! `camera`: a camera's frames as a live picture (`stream.open("cam", { camera = … })`), and the
//! cameras there are (`sys.ask("camera.devices")`). Both with `services: "camera"`.
//!
//! The frames go to the source as the camera gives them, with no conversion to RGB here: MJPEG
//! as JPEGs (decoded on the source's own thread, as any MJPEG feed), NV12 and I420 as their planes,
//! and YUYV (4:2:2, what most cameras give uncompressed) repacked into I420, which the card makes
//! colour. Only the newest is decoded, and only while the scene draws it.
//!
//! - **Linux**: Video4Linux2, spoken to directly (`v4l2` below: the few calls it takes, by hand,
//!   on `libc`): no library, nothing to build. The camera's own memory is mapped (mmap) and each
//!   frame is copied out of it once.
//! - **Windows**: Media Foundation's source reader (`mf` below), asked for NV12, which it makes
//!   from whatever the camera gives (MJPEG included).
//! - Elsewhere: not written yet, and said so.

use super::SysValue;
use crate::stream::{Colour, Feed, Kind, Producer};

/// What `stream.open(name, { camera = … })` asks for. Unsaid: the first camera, 1280×720 or the
/// nearest it gives, 30 frames a second or the nearest.
#[derive(Clone, Debug, Default)]
pub struct Ask {
    /// `/dev/video0` on Linux; on Windows its name as `camera.devices` says it, or its id.
    pub device: Option<String>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// `"mjpeg"`, `"yuyv"`, `"nv12"`: which of the camera's own to take (Linux). Unsaid, MJPEG if
    /// it gives it (the sizes and rates a camera gives uncompressed are few on USB 2), else the rest.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub format: Option<String>,
}

impl Ask {
    fn size(&self) -> (u32, u32) {
        (if self.width == 0 { 1280 } else { self.width }, if self.height == 0 { 720 } else { self.height })
    }
    fn rate(&self) -> u32 {
        if self.fps == 0 { 30 } else { self.fps }
    }
}

/// `sys.ask("camera.devices")`: `{ { id, name, formats = { "MJPG", "YUYV" }, sizes = { "1280x720", … } }, … }`.
pub fn query(name: &str, args: &[SysValue]) -> Result<SysValue, String> {
    match name {
        "camera.devices" => {
            let _ = args;
            devices()
        }
        _ => Err(format!("the camera answers 'camera.devices', not '{name}'")),
    }
}

/// The live picture's feed: the camera opened on the source's own thread, its frames given to it
/// until it is closed.
pub fn feed(ask: Ask) -> Feed {
    Feed::Produce { capture: "camera", run: Box::new(move |p: &Producer| run(ask, p)) }
}

#[cfg(target_os = "linux")]
fn devices() -> Result<SysValue, String> {
    v4l2::devices()
}
#[cfg(target_os = "linux")]
fn run(ask: Ask, p: &Producer) -> Result<(), String> {
    v4l2::run(ask, p)
}
#[cfg(windows)]
fn devices() -> Result<SysValue, String> {
    mf::devices()
}
#[cfg(windows)]
fn run(ask: Ask, p: &Producer) -> Result<(), String> {
    mf::run(ask, p)
}
#[cfg(not(any(target_os = "linux", windows)))]
fn devices() -> Result<SysValue, String> {
    Err("the camera is not written for this system yet".into())
}
#[cfg(not(any(target_os = "linux", windows)))]
fn run(_: Ask, _: &Producer) -> Result<(), String> {
    Err("the camera is not written for this system yet".into())
}

// ── what a camera gives, made what the card takes ────────────────

/// YUYV (4:2:2: Y0 U Y1 V for each two pixels, `stride` bytes a row) to I420 packed: the light
/// whole, the colour of each two rows averaged into one.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // Windows asks Media Foundation for NV12 of anything
pub fn yuyv_to_i420(src: &[u8], w: u32, h: u32, stride: usize) -> Option<Vec<u8>> {
    let (w, h) = (w as usize, h as usize);
    // YUYV is made of pairs: its width is even.
    if w == 0 || h == 0 || w % 2 == 1 || stride < w * 2 || src.len() < stride * (h - 1) + w * 2 {
        return None;
    }
    let (cw, ch) = (w / 2, h.div_ceil(2));
    let mut out = vec![0u8; w * h + 2 * cw * ch];
    let (light, colour) = out.split_at_mut(w * h);
    let (u, v) = colour.split_at_mut(cw * ch);
    for y in 0..h {
        let row = &src[y * stride..y * stride + w * 2];
        let dst = &mut light[y * w..(y + 1) * w];
        for x in 0..w {
            dst[x] = row[x * 2];
        }
    }
    for cy in 0..ch {
        let a = &src[cy * 2 * stride..];
        // An odd last row has no second: itself again.
        let b = if cy * 2 + 1 < h { &src[(cy * 2 + 1) * stride..] } else { a };
        for cx in 0..cw {
            let k = cx * 4;
            u[cy * cw + cx] = ((a[k + 1] as u16 + b[k + 1] as u16 + 1) / 2) as u8;
            v[cy * cw + cx] = ((a[k + 3] as u16 + b[k + 3] as u16 + 1) / 2) as u8;
        }
    }
    Some(out)
}

/// NV12 (the light, then U and V interleaved at half the size each way) with rows `stride` bytes
/// apart, the colour plane starting at `colour_at`: packed, as the source takes it.
pub fn nv12_packed(src: &[u8], w: u32, h: u32, stride: usize, colour_at: usize) -> Option<Vec<u8>> {
    let (w, h) = (w as usize, h as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    if w == 0 || h == 0 || stride < w || src.len() < colour_at + stride * (ch - 1) + cw * 2 || colour_at < stride * (h - 1) + w {
        return None;
    }
    if stride == w && colour_at == w * h {
        return Some(src[..w * h + cw * ch * 2].to_vec());
    }
    let mut out = Vec::with_capacity(w * h + cw * ch * 2);
    for y in 0..h {
        out.extend_from_slice(&src[y * stride..y * stride + w]);
    }
    for y in 0..ch {
        out.extend_from_slice(&src[colour_at + y * stride..colour_at + y * stride + cw * 2]);
    }
    Some(out)
}

/// I420 (the light, then U, then V, each at half the size each way) with the light's rows
/// `stride` bytes apart and the colour's half that: packed.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // Windows asks Media Foundation for NV12 of anything
pub fn i420_packed(src: &[u8], w: u32, h: u32, stride: usize) -> Option<Vec<u8>> {
    let (w, h) = (w as usize, h as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let cs = stride.div_ceil(2);
    if w == 0 || h == 0 || stride < w || src.len() < stride * h + cs * ch * 2 - (cs - cw) {
        return None;
    }
    if stride == w {
        return Some(src[..w * h + cw * ch * 2].to_vec());
    }
    let mut out = Vec::with_capacity(w * h + cw * ch * 2);
    for y in 0..h {
        out.extend_from_slice(&src[y * stride..y * stride + w]);
    }
    for plane in 0..2 {
        let at = stride * h + plane * cs * ch;
        for y in 0..ch {
            out.extend_from_slice(&src[at + y * cs..at + y * cs + cw]);
        }
    }
    Some(out)
}

/// The Huffman tables every JPEG decoder knows (ITU T.81, K.3), as one DHT segment: what a
/// camera's MJPEG leaves out of every frame and expects the reader to supply.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // Windows asks Media Foundation for NV12 of anything
const STANDARD_DHT: [u8; 420] = {
    const DC_LIGHT: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
    const DC_COLOUR: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
    const DC_VALUES: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
    const AC_LIGHT: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7D];
    const AC_LIGHT_VALUES: [u8; 162] = [
        0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08, 0x23, 0x42, 0xB1, 0xC1, 0x15, 0x52, 0xD1, 0xF0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0A,
        0x16, 0x17, 0x18, 0x19, 0x1A, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2A, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67,
        0x68, 0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3,
        0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF1, 0xF2, 0xF3, 0xF4,
        0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA,
    ];
    const AC_COLOUR: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77];
    const AC_COLOUR_VALUES: [u8; 162] = [
        0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71, 0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xA1, 0xB1, 0xC1, 0x09, 0x23, 0x33, 0x52, 0xF0, 0x15, 0x62, 0x72, 0xD1, 0x0A, 0x16, 0x24,
        0x34, 0xE1, 0x25, 0xF1, 0x17, 0x18, 0x19, 0x1A, 0x26, 0x27, 0x28, 0x29, 0x2A, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66,
        0x67, 0x68, 0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA,
        0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF2, 0xF3, 0xF4,
        0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA,
    ];
    let mut out = [0u8; 420];
    // FF C4, the length (418: itself and the four tables), then each: class and id, 16 counts, values.
    out[0] = 0xFF;
    out[1] = 0xC4;
    out[2] = (418 >> 8) as u8;
    out[3] = (418 & 0xFF) as u8;
    let mut i = 4;
    macro_rules! table {
        ($id:expr, $counts:expr, $values:expr) => {{
            out[i] = $id;
            i += 1;
            let mut k = 0;
            while k < 16 {
                out[i] = $counts[k];
                i += 1;
                k += 1;
            }
            let mut k = 0;
            while k < $values.len() {
                out[i] = $values[k];
                i += 1;
                k += 1;
            }
        }};
    }
    table!(0x00, DC_LIGHT, DC_VALUES);
    table!(0x01, DC_COLOUR, DC_VALUES);
    table!(0x10, AC_LIGHT, AC_LIGHT_VALUES);
    table!(0x11, AC_COLOUR, AC_COLOUR_VALUES);
    assert!(i == 420);
    out
};

/// A camera's JPEG with the standard Huffman tables put in if it has none of its own before its
/// scan (MJPEG cameras leave them out); as it came otherwise. A frame cut short is left as it is,
/// for the decoder to refuse.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // Windows asks Media Foundation for NV12 of anything
pub fn with_huffman(jpeg: Vec<u8>) -> Vec<u8> {
    if jpeg.len() < 4 || jpeg[0] != 0xFF || jpeg[1] != 0xD8 {
        return jpeg;
    }
    let mut i = 2;
    while i + 4 <= jpeg.len() {
        if jpeg[i] != 0xFF {
            return jpeg;
        }
        let marker = jpeg[i + 1];
        match marker {
            0xFF => {
                i += 1;
                continue;
            }
            0xC4 => return jpeg,
            0xDA => break,
            _ => {}
        }
        let len = u16::from_be_bytes([jpeg[i + 2], jpeg[i + 3]]) as usize;
        i += 2 + len;
    }
    if i + 4 > jpeg.len() {
        return jpeg;
    }
    let mut out = Vec::with_capacity(jpeg.len() + STANDARD_DHT.len());
    out.extend_from_slice(&jpeg[..2]);
    out.extend_from_slice(&STANDARD_DHT);
    out.extend_from_slice(&jpeg[2..]);
    out
}

// ── Linux: Video4Linux2 ─────────────────────────────────────────

#[cfg(target_os = "linux")]
mod v4l2 {
    //! The handful of V4L2 calls a camera takes (linux/videodev2.h), by hand: the structures are
    //! laid out as the kernel's (checked by size in the tests, against the ioctl numbers it uses).
    use super::{Ask, Colour, Kind, Producer, SysValue};
    use std::ffi::CString;
    use std::time::Duration;

    pub const CAPTURE: u32 = 1; // V4L2_BUF_TYPE_VIDEO_CAPTURE
    const MMAP: u32 = 1; // V4L2_MEMORY_MMAP
    const CAP_VIDEO_CAPTURE: u32 = 0x0000_0001;
    const CAP_STREAMING: u32 = 0x0400_0000;
    const CAP_DEVICE_CAPS: u32 = 0x8000_0000;
    const FRMSIZE_DISCRETE: u32 = 1;
    const COLORSPACE_REC709: u32 = 3;
    const QUANTIZATION_FULL: u32 = 1;

    pub const fn fourcc(s: &[u8; 4]) -> u32 {
        s[0] as u32 | (s[1] as u32) << 8 | (s[2] as u32) << 16 | (s[3] as u32) << 24
    }
    pub const MJPG: u32 = fourcc(b"MJPG");
    pub const JPEG: u32 = fourcc(b"JPEG");
    pub const YUYV: u32 = fourcc(b"YUYV");
    pub const NV12: u32 = fourcc(b"NV12");
    pub const YU12: u32 = fourcc(b"YU12");

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Capability {
        pub driver: [u8; 16],
        pub card: [u8; 32],
        pub bus_info: [u8; 32],
        pub version: u32,
        pub capabilities: u32,
        pub device_caps: u32,
        pub reserved: [u32; 3],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct FmtDesc {
        pub index: u32,
        pub kind: u32,
        pub flags: u32,
        pub description: [u8; 32],
        pub pixelformat: u32,
        pub mbus_code: u32,
        pub reserved: [u32; 3],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct PixFormat {
        pub width: u32,
        pub height: u32,
        pub pixelformat: u32,
        pub field: u32,
        pub bytesperline: u32,
        pub sizeimage: u32,
        pub colorspace: u32,
        pub private: u32,
        pub flags: u32,
        pub ycbcr_enc: u32,
        pub quantization: u32,
        pub xfer_func: u32,
    }

    /// `struct v4l2_format`: its union holds pointers, so it starts 8 bytes in on a 64-bit system.
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Format {
        pub kind: u32,
        pub fmt: FormatUnion,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub union FormatUnion {
        pub pix: PixFormat,
        pub raw: [u8; 200],
        _align: [*const u8; 0],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct RequestBuffers {
        pub count: u32,
        pub kind: u32,
        pub memory: u32,
        pub capabilities: u32,
        pub flags: u8,
        pub reserved: [u8; 3],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Timecode {
        pub kind: u32,
        pub flags: u32,
        pub frames: u8,
        pub seconds: u8,
        pub minutes: u8,
        pub hours: u8,
        pub userbits: [u8; 4],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Buffer {
        pub index: u32,
        pub kind: u32,
        pub bytesused: u32,
        pub flags: u32,
        pub field: u32,
        pub timestamp: libc::timeval,
        pub timecode: Timecode,
        pub sequence: u32,
        pub memory: u32,
        /// `m.offset` for mmap, in a union as wide as a pointer.
        pub m: usize,
        pub length: u32,
        pub reserved2: u32,
        pub request_fd: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct FrmSizeEnum {
        pub index: u32,
        pub pixel_format: u32,
        pub kind: u32,
        /// `discrete` (width, height), or `stepwise` (min/max/step of each).
        pub sizes: [u32; 6],
        pub reserved: [u32; 2],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct StreamParm {
        pub kind: u32,
        pub capability: u32,
        pub capturemode: u32,
        pub numerator: u32,
        pub denominator: u32,
        pub extendedmode: u32,
        pub readbuffers: u32,
        pub reserved: [u32; 4],
        pub raw: [u8; 160],
    }

    const fn ioc(dir: u32, nr: u32, size: usize) -> libc::c_ulong {
        ((dir << 30) | ((size as u32) << 16) | ((b'V' as u32) << 8) | nr) as libc::c_ulong
    }
    const R: u32 = 2;
    const W: u32 = 1;
    const RW: u32 = 3;
    pub const QUERYCAP: libc::c_ulong = ioc(R, 0, size_of::<Capability>());
    pub const ENUM_FMT: libc::c_ulong = ioc(RW, 2, size_of::<FmtDesc>());
    #[allow(dead_code)] // read by the tests, with the rest of the numbers
    pub const G_FMT: libc::c_ulong = ioc(RW, 4, size_of::<Format>());
    pub const S_FMT: libc::c_ulong = ioc(RW, 5, size_of::<Format>());
    pub const REQBUFS: libc::c_ulong = ioc(RW, 8, size_of::<RequestBuffers>());
    pub const QUERYBUF: libc::c_ulong = ioc(RW, 9, size_of::<Buffer>());
    pub const QBUF: libc::c_ulong = ioc(RW, 15, size_of::<Buffer>());
    pub const DQBUF: libc::c_ulong = ioc(RW, 17, size_of::<Buffer>());
    pub const STREAMON: libc::c_ulong = ioc(W, 18, size_of::<libc::c_int>());
    pub const STREAMOFF: libc::c_ulong = ioc(W, 19, size_of::<libc::c_int>());
    pub const S_PARM: libc::c_ulong = ioc(RW, 22, size_of::<StreamParm>());
    pub const ENUM_FRAMESIZES: libc::c_ulong = ioc(RW, 74, size_of::<FrmSizeEnum>());

    fn zeroed<T>() -> T {
        // SAFETY: plain C structures, for which all zeros is a valid value.
        unsafe { std::mem::zeroed() }
    }

    /// A device open, closed when dropped.
    struct Fd(libc::c_int);
    impl Drop for Fd {
        fn drop(&mut self) {
            // SAFETY: a descriptor of our own, closed once.
            unsafe { libc::close(self.0) };
        }
    }

    impl Fd {
        fn open(path: &str) -> std::io::Result<Fd> {
            let c = CString::new(path).map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
            // SAFETY: a path of our own; the descriptor is kept and closed by `Fd`.
            let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC) };
            if fd < 0 { Err(std::io::Error::last_os_error()) } else { Ok(Fd(fd)) }
        }

        /// One call, tried again when a signal interrupts it.
        fn ioctl<T>(&self, request: libc::c_ulong, arg: &mut T) -> std::io::Result<()> {
            loop {
                // SAFETY: `arg` is the structure this request reads and writes, laid out as the kernel's.
                let r = unsafe { libc::ioctl(self.0, request as _, arg as *mut T) };
                if r >= 0 {
                    return Ok(());
                }
                let e = std::io::Error::last_os_error();
                if e.kind() != std::io::ErrorKind::Interrupted {
                    return Err(e);
                }
            }
        }

        fn capability(&self) -> std::io::Result<Capability> {
            let mut cap: Capability = zeroed();
            self.ioctl(QUERYCAP, &mut cap)?;
            Ok(cap)
        }

        fn formats(&self) -> Vec<(u32, String)> {
            let mut out = Vec::new();
            for index in 0..64 {
                let mut d: FmtDesc = zeroed();
                d.index = index;
                d.kind = CAPTURE;
                if self.ioctl(ENUM_FMT, &mut d).is_err() {
                    break;
                }
                out.push((d.pixelformat, text(&d.description)));
            }
            out
        }

        fn sizes(&self, format: u32) -> Vec<(u32, u32)> {
            let mut out = Vec::new();
            for index in 0..64 {
                let mut s: FrmSizeEnum = zeroed();
                s.index = index;
                s.pixel_format = format;
                if self.ioctl(ENUM_FRAMESIZES, &mut s).is_err() {
                    break;
                }
                if s.kind == FRMSIZE_DISCRETE {
                    out.push((s.sizes[0], s.sizes[1]));
                } else {
                    // Stepwise or continuous: its smallest and its largest.
                    out.push((s.sizes[0], s.sizes[3]));
                    out.push((s.sizes[1], s.sizes[4]));
                    break;
                }
            }
            out
        }
    }

    fn text(b: &[u8]) -> String {
        let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
        String::from_utf8_lossy(&b[..end]).into_owned()
    }

    pub fn fourcc_name(f: u32) -> String {
        f.to_le_bytes().iter().map(|&c| if c.is_ascii_graphic() { c as char } else { '?' }).collect()
    }

    /// Whether it gives pictures (not metadata, not an output) by streaming.
    fn captures(cap: &Capability) -> bool {
        let caps = if cap.capabilities & CAP_DEVICE_CAPS != 0 { cap.device_caps } else { cap.capabilities };
        caps & CAP_VIDEO_CAPTURE != 0 && caps & CAP_STREAMING != 0
    }

    /// The `/dev/video*` there are, in order.
    fn nodes() -> Vec<String> {
        let mut found: Vec<(u32, String)> = std::fs::read_dir("/dev")
            .map(|d| {
                d.flatten()
                    .filter_map(|e| {
                        let name = e.file_name().into_string().ok()?;
                        let n: u32 = name.strip_prefix("video")?.parse().ok()?;
                        Some((n, format!("/dev/{name}")))
                    })
                    .collect()
            })
            .unwrap_or_default();
        found.sort();
        found.into_iter().map(|(_, p)| p).collect()
    }

    pub fn devices() -> Result<SysValue, String> {
        let mut list = Vec::new();
        for path in nodes() {
            let Ok(fd) = Fd::open(&path) else { continue };
            let Ok(cap) = fd.capability() else { continue };
            if !captures(&cap) {
                continue;
            }
            let formats = fd.formats();
            let mut sizes: Vec<(u32, u32)> = formats.iter().flat_map(|(f, _)| fd.sizes(*f)).collect();
            sizes.sort_by_key(|s| std::cmp::Reverse(s.0 as u64 * s.1 as u64));
            sizes.dedup();
            list.push(SysValue::Map(vec![
                ("id".into(), SysValue::Text(path.clone())),
                ("name".into(), SysValue::Text(text(&cap.card))),
                ("formats".into(), SysValue::List(formats.iter().map(|(f, _)| SysValue::Text(fourcc_name(*f))).collect())),
                ("sizes".into(), SysValue::List(sizes.iter().map(|(w, h)| SysValue::Text(format!("{w}x{h}"))).collect())),
            ]));
        }
        Ok(SysValue::List(list))
    }

    /// Which of its formats to take: the one asked for, or MJPEG, NV12, I420, YUYV in that order.
    pub fn choose(have: &[u32], asked: Option<&str>) -> Result<u32, String> {
        let known = [MJPG, JPEG, NV12, YU12, YUYV];
        let wanted: Vec<u32> = match asked.map(str::to_ascii_lowercase).as_deref() {
            None => known.to_vec(),
            Some("mjpeg" | "mjpg" | "jpeg") => vec![MJPG, JPEG],
            Some("nv12") => vec![NV12],
            Some("i420" | "yu12") => vec![YU12],
            Some("yuyv" | "yuy2") => vec![YUYV],
            Some(o) => return Err(format!("format is \"mjpeg\", \"nv12\", \"i420\" or \"yuyv\", not \"{o}\"")),
        };
        wanted.into_iter().find(|f| have.contains(f)).ok_or_else(|| {
            let names: Vec<String> = have.iter().map(|f| fourcc_name(*f)).collect();
            match asked {
                Some(a) => format!("this camera does not give {a} (it gives {})", names.join(", ")),
                None => format!("this camera gives none of the formats pleamar reads (MJPEG, NV12, I420, YUYV): it gives {}", names.join(", ")),
            }
        })
    }

    /// Memory of the camera's, mapped here; let go when dropped.
    struct Mapped {
        at: *mut libc::c_void,
        len: usize,
    }
    impl Drop for Mapped {
        fn drop(&mut self) {
            // SAFETY: a mapping of our own, unmapped once.
            unsafe { libc::munmap(self.at, self.len) };
        }
    }
    // SAFETY: the mapping is only read through `&self` on the capture thread that owns it.
    unsafe impl Send for Mapped {}

    fn first_camera() -> Result<String, String> {
        for path in nodes() {
            if let Ok(fd) = Fd::open(&path)
                && fd.capability().is_ok_and(|c| captures(&c))
            {
                return Ok(path);
            }
        }
        Err("there is no camera (no /dev/video* that gives pictures)".into())
    }

    fn opened(path: &str) -> Result<Fd, String> {
        // One closed a moment ago (the same source opened again) may still be letting it go.
        let until = std::time::Instant::now() + Duration::from_secs(1);
        loop {
            match Fd::open(path) {
                Ok(fd) => return Ok(fd),
                Err(e) if e.raw_os_error() == Some(libc::EBUSY) && std::time::Instant::now() < until => std::thread::sleep(Duration::from_millis(50)),
                Err(e) if e.raw_os_error() == Some(libc::EBUSY) => return Err(format!("{path} is in use by another program")),
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => return Err(format!("{path}: no permission to open it (is this user in the 'video' group?)")),
                Err(e) => return Err(format!("{path}: {e}")),
            }
        }
    }

    pub fn run(ask: Ask, p: &Producer) -> Result<(), String> {
        let path = match &ask.device {
            Some(d) => d.clone(),
            None => first_camera()?,
        };
        let fd = opened(&path)?;
        let cap = fd.capability().map_err(|e| format!("{path} is not a camera: {e}"))?;
        if !captures(&cap) {
            return Err(format!("{path} gives no pictures (it is not a camera, or it is its metadata)"));
        }
        let have: Vec<u32> = fd.formats().iter().map(|f| f.0).collect();
        let format = choose(&have, ask.format.as_deref())?;
        let (w, h) = ask.size();
        let mut f: Format = zeroed();
        f.kind = CAPTURE;
        // `pix`, the member of the union a capture format is (writing one needs no `unsafe`).
        f.fmt.pix.width = w;
        f.fmt.pix.height = h;
        f.fmt.pix.pixelformat = format;
        f.fmt.pix.field = 1; // V4L2_FIELD_NONE
        fd.ioctl(S_FMT, &mut f).map_err(|e| format!("{path} would not take {w}×{h} {}: {e}", fourcc_name(format)))?;
        // SAFETY: as above; the driver has written what it will give.
        let pix = unsafe { f.fmt.pix };
        let (w, h) = (pix.width, pix.height);
        if pix.pixelformat != format || w == 0 || h == 0 {
            return Err(format!("{path} gives {} instead of the {} asked for", fourcc_name(pix.pixelformat), fourcc_name(format)));
        }
        let mut parm: StreamParm = zeroed();
        parm.kind = CAPTURE;
        parm.numerator = 1;
        parm.denominator = ask.rate();
        // Not every camera lets its rate be chosen: it gives what it gives.
        let fps = if fd.ioctl(S_PARM, &mut parm).is_ok() && parm.numerator > 0 { parm.denominator as f32 / parm.numerator as f32 } else { ask.rate() as f32 };
        p.colour(Colour { hd: pix.colorspace == COLORSPACE_REC709, full: pix.quantization == QUANTIZATION_FULL });

        let mut req: RequestBuffers = zeroed();
        req.count = 4;
        req.kind = CAPTURE;
        req.memory = MMAP;
        fd.ioctl(REQBUFS, &mut req).map_err(|e| format!("{path} gives no buffers to stream from: {e}"))?;
        if req.count < 2 {
            return Err(format!("{path} gives only {} buffer to stream from", req.count));
        }
        let mut maps = Vec::new();
        for index in 0..req.count {
            let mut b: Buffer = zeroed();
            b.index = index;
            b.kind = CAPTURE;
            b.memory = MMAP;
            fd.ioctl(QUERYBUF, &mut b).map_err(|e| format!("{path}: buffer {index}: {e}"))?;
            // SAFETY: the offset and length the driver gave for this buffer; unmapped by `Mapped`.
            let at = unsafe { libc::mmap(std::ptr::null_mut(), b.length as usize, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd.0, b.m as libc::off_t) };
            if at == libc::MAP_FAILED {
                return Err(format!("{path}: buffer {index} cannot be mapped: {}", std::io::Error::last_os_error()));
            }
            maps.push(Mapped { at, len: b.length as usize });
            fd.ioctl(QBUF, &mut b).map_err(|e| format!("{path}: buffer {index}: {e}"))?;
        }
        let mut kind = CAPTURE as libc::c_int;
        fd.ioctl(STREAMON, &mut kind).map_err(|e| format!("{path} would not start: {e}"))?;
        p.started(&format!("{path} ({}) {w}×{h} {} {fps:.0} fps", text(&cap.card), fourcc_name(format)));
        let result = stream(&fd, &maps, p, format, (w, h), pix.bytesperline as usize);
        let mut kind = CAPTURE as libc::c_int;
        let _ = fd.ioctl(STREAMOFF, &mut kind);
        drop(maps);
        // The buffers given back before the device closes.
        let mut req: RequestBuffers = zeroed();
        req.kind = CAPTURE;
        req.memory = MMAP;
        let _ = fd.ioctl(REQBUFS, &mut req);
        result
    }

    fn stream(fd: &Fd, maps: &[Mapped], p: &Producer, format: u32, (w, h): (u32, u32), stride: usize) -> Result<(), String> {
        let mut quiet = 0u32;
        loop {
            if p.closed() {
                return Ok(());
            }
            let mut pfd = libc::pollfd { fd: fd.0, events: libc::POLLIN, revents: 0 };
            // SAFETY: a pollfd of our own, for as long as the call.
            let r = unsafe { libc::poll(&mut pfd, 1, 200) };
            if r < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e.to_string());
            }
            if r == 0 {
                // Five seconds without a frame: unplugged, or stuck.
                quiet += 1;
                if quiet == 25 {
                    eprintln!("camera · no frame for 5 s: still waiting");
                }
                continue;
            }
            if pfd.revents & (libc::POLLERR | libc::POLLHUP) != 0 && pfd.revents & libc::POLLIN == 0 {
                return Err("the camera went away".into());
            }
            quiet = 0;
            let mut b: Buffer = zeroed();
            b.kind = CAPTURE;
            b.memory = MMAP;
            match fd.ioctl(DQBUF, &mut b) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                Err(e) if e.raw_os_error() == Some(libc::ENODEV) => return Err("the camera went away".into()),
                Err(e) => return Err(format!("the camera stopped giving frames: {e}")),
            }
            let Some(m) = maps.get(b.index as usize) else { return Err("the camera gave a buffer it does not have".into()) };
            let used = (b.bytesused as usize).min(m.len);
            // SAFETY: the driver has filled `used` bytes of this mapping and does not touch it
            // until it is queued again, below.
            let bytes = unsafe { std::slice::from_raw_parts(m.at as *const u8, used) };
            // V4L2_BUF_FLAG_ERROR: a frame that came wrong is left out.
            let frame = if b.flags & 0x40 != 0 { None } else { convert(bytes, format, w, h, stride) };
            fd.ioctl(QBUF, &mut b).map_err(|e| format!("the camera stopped taking buffers back: {e}"))?;
            if let Some((kind, data)) = frame
                && !p.send(kind, w, h, data)
            {
                return Ok(());
            }
        }
    }

    /// A frame as the camera gave it, made a message: `None` if it is short.
    pub fn convert(bytes: &[u8], format: u32, w: u32, h: u32, stride: usize) -> Option<(Kind, Vec<u8>)> {
        match format {
            MJPG | JPEG => (bytes.len() > 4).then(|| (Kind::Jpeg, super::with_huffman(bytes.to_vec()))),
            YUYV => super::yuyv_to_i420(bytes, w, h, stride.max(w as usize * 2)).map(|d| (Kind::I420, d)),
            NV12 => {
                let stride = stride.max(w as usize);
                super::nv12_packed(bytes, w, h, stride, stride * h as usize).map(|d| (Kind::Nv12, d))
            }
            YU12 => super::i420_packed(bytes, w, h, stride.max(w as usize)).map(|d| (Kind::I420, d)),
            _ => None,
        }
    }
}

// ── Windows: Media Foundation ───────────────────────────────────

#[cfg(windows)]
mod mf {
    //! A camera through Media Foundation's source reader, asked for NV12: the reader decodes or
    //! converts whatever the camera gives (MJPEG, YUY2…) into it.
    use super::{Ask, Colour, Kind, Producer, SysValue};
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};
    use windows::core::{Interface, GUID, PWSTR};

    /// Media Foundation (and COM) on this thread, until it is dropped.
    struct Started;
    impl Started {
        fn new() -> Result<Started, String> {
            // SAFETY: COM and MF are started on this thread and stopped (MF) when it drops.
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).map_err(|e| format!("Media Foundation would not start: {e}"))?;
            }
            Ok(Started)
        }
    }
    impl Drop for Started {
        fn drop(&mut self) {
            // SAFETY: once for each MFStartup.
            unsafe {
                let _ = MFShutdown();
            }
        }
    }

    fn string(a: &IMFActivate, key: &GUID) -> String {
        let mut p = PWSTR::null();
        let mut len = 0u32;
        // SAFETY: the string MF allocates is read and freed here.
        unsafe {
            if a.GetAllocatedString(key, &mut p, &mut len).is_err() || p.is_null() {
                return String::new();
            }
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as *const _));
            s
        }
    }

    /// The cameras: their name and their id (the symbolic link Windows gives them).
    fn cameras() -> Result<Vec<(String, String, IMFActivate)>, String> {
        // SAFETY: MF calls with their own out-parameters; the array MF allocates is freed here
        // after each element is taken out of it.
        unsafe {
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 1).map_err(|e| e.to_string())?;
            let attrs = attrs.ok_or("no attributes")?;
            attrs.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID).map_err(|e| e.to_string())?;
            let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0u32;
            MFEnumDeviceSources(&attrs, &mut list, &mut count).map_err(|e| format!("the cameras cannot be listed: {e}"))?;
            let mut out = Vec::new();
            for i in 0..count as usize {
                if let Some(a) = (*list.add(i)).take() {
                    let name = string(&a, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME);
                    let id = string(&a, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK);
                    out.push((name, id, a));
                }
            }
            if !list.is_null() {
                CoTaskMemFree(Some(list as *const _));
            }
            Ok(out)
        }
    }

    pub fn devices() -> Result<SysValue, String> {
        let _mf = Started::new()?;
        let list = cameras()?;
        Ok(SysValue::List(
            list.into_iter()
                .map(|(name, id, _)| SysValue::Map(vec![("id".into(), SysValue::Text(id)), ("name".into(), SysValue::Text(name)), ("formats".into(), SysValue::List(vec![SysValue::Text("NV12".into())])), ("sizes".into(), SysValue::List(Vec::new()))]))
                .collect(),
        ))
    }

    const FIRST_VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

    fn split(v: u64) -> (u32, u32) {
        ((v >> 32) as u32, v as u32)
    }

    pub fn run(ask: Ask, p: &Producer) -> Result<(), String> {
        let _mf = Started::new()?;
        let list = cameras()?;
        let (name, _, activate) = match &ask.device {
            None => list.into_iter().next().ok_or("there is no camera")?,
            Some(d) => list.into_iter().find(|(n, id, _)| n == d || id.eq_ignore_ascii_case(d)).ok_or_else(|| format!("there is no camera \"{d}\""))?,
        };
        // SAFETY: MF calls on objects of our own, on this thread.
        unsafe {
            let source: IMFMediaSource = activate.ActivateObject().map_err(|e| format!("{name} would not open (in use, or not allowed in Windows' privacy settings): {e}"))?;
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 1).map_err(|e| e.to_string())?;
            let attrs = attrs.ok_or("no attributes")?;
            attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1).map_err(|e| e.to_string())?;
            let reader = MFCreateSourceReaderFromMediaSource(&source, &attrs).map_err(|e| format!("{name}: {e}"))?;
            // The camera's own way of giving the size asked for (or the nearest), then NV12 of it.
            let (want_w, want_h) = ask.size();
            let mut best: Option<(u64, IMFMediaType)> = None;
            for i in 0.. {
                let Ok(t) = reader.GetNativeMediaType(FIRST_VIDEO, i) else { break };
                let Ok(size) = t.GetUINT64(&MF_MT_FRAME_SIZE) else { continue };
                let (w, h) = split(size);
                let rate = t.GetUINT64(&MF_MT_FRAME_RATE).map(split).map(|(n, d)| n as f32 / d.max(1) as f32).unwrap_or(0.0);
                let miss = (w as i64 - want_w as i64).unsigned_abs() + (h as i64 - want_h as i64).unsigned_abs();
                let miss = miss * 1000 + (rate - ask.rate() as f32).abs() as u64;
                if best.as_ref().is_none_or(|b| miss < b.0) {
                    best = Some((miss, t));
                }
            }
            let ty = MFCreateMediaType().map_err(|e| e.to_string())?;
            match &best {
                Some((_, native)) => native.CopyAllItems(&ty).map_err(|e| e.to_string())?,
                None => ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| e.to_string())?,
            }
            ty.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(|e| e.to_string())?;
            reader.SetCurrentMediaType(FIRST_VIDEO, None, &ty).map_err(|e| format!("{name} cannot give NV12: {e}"))?;
            let now = reader.GetCurrentMediaType(FIRST_VIDEO).map_err(|e| e.to_string())?;
            let (w, h) = split(now.GetUINT64(&MF_MT_FRAME_SIZE).map_err(|e| e.to_string())?);
            let fps = now.GetUINT64(&MF_MT_FRAME_RATE).map(split).map(|(n, d)| n as f32 / d.max(1) as f32).unwrap_or(0.0);
            let full = now.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).is_ok_and(|r| r == MFNominalRange_0_255.0 as u32);
            let hd = now.GetUINT32(&MF_MT_YUV_MATRIX).is_ok_and(|m| m == MFVideoTransferMatrix_BT709.0 as u32);
            p.colour(Colour { hd, full });
            p.started(&format!("{name} {w}×{h} NV12 {fps:.0} fps"));
            loop {
                if p.closed() {
                    return Ok(());
                }
                let mut flags = 0u32;
                let mut sample: Option<IMFSample> = None;
                reader.ReadSample(FIRST_VIDEO, 0, None, Some(&mut flags), None, Some(&mut sample)).map_err(|e| format!("{name} stopped giving frames: {e}"))?;
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    return Ok(());
                }
                if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                    return Err(format!("{name} went away"));
                }
                let Some(sample) = sample else { continue };
                let Ok(buffer) = sample.ConvertToContiguousBuffer() else { continue };
                let data = if let Ok(two) = buffer.cast::<IMF2DBuffer>() {
                    let mut scan = std::ptr::null_mut();
                    let mut pitch = 0i32;
                    if two.Lock2D(&mut scan, &mut pitch).is_err() {
                        continue;
                    }
                    let len = two.GetContiguousLength().unwrap_or(0);
                    let pitch = pitch.unsigned_abs() as usize;
                    // The colour plane starts after the light's rows, which may be more than the
                    // picture's (a height padded to 16).
                    let rows = if pitch > 0 { len as usize / pitch } else { 0 };
                    let light_rows = (rows * 2 / 3).max(h as usize);
                    let all = std::slice::from_raw_parts(scan, (pitch * rows).max(len as usize));
                    let d = super::nv12_packed(all, w, h, pitch, pitch * light_rows);
                    let _ = two.Unlock2D();
                    d
                } else {
                    let mut at = std::ptr::null_mut();
                    let mut len = 0u32;
                    if buffer.Lock(&mut at, None, Some(&mut len)).is_err() {
                        continue;
                    }
                    let all = std::slice::from_raw_parts(at, len as usize);
                    let d = super::nv12_packed(all, w, h, w as usize, w as usize * h as usize);
                    let _ = buffer.Unlock();
                    d
                };
                if let Some(data) = data
                    && !p.send(Kind::Nv12, w, h, data)
                {
                    return Ok(());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A YUYV frame whose every pair says where it is: Y = x + 10·y, U = 2·pair + row, V = 100 + row.
    fn yuyv(w: usize, h: usize, stride: usize) -> Vec<u8> {
        let mut out = vec![0xEEu8; stride * h];
        for y in 0..h {
            for x in 0..w {
                out[y * stride + x * 2] = (x + 10 * y) as u8;
                out[y * stride + x * 2 + 1] = if x % 2 == 0 { (x + y) as u8 } else { (100 + y) as u8 };
            }
        }
        out
    }

    #[test]
    fn yuyv_becomes_i420_light_whole_and_colour_averaged() {
        let (w, h) = (4, 4);
        let out = yuyv_to_i420(&yuyv(w, h, 12), w as u32, h as u32, 12).unwrap();
        assert_eq!(out.len(), 16 + 4 + 4);
        assert_eq!(&out[..4], &[0, 1, 2, 3]);
        assert_eq!(&out[12..16], &[30, 31, 32, 33], "the padding past each row is left out");
        // U of pair 0, rows 0 and 1: (0 + 1) / 2 rounded up = 1; pair 1 (x = 2): (2 + 3) / 2 → 3.
        assert_eq!(&out[16..18], &[1, 3]);
        // V, rows 2 and 3: (102 + 103) / 2 → 103.
        assert_eq!(out[16 + 4 + 2], 103);
        assert!(yuyv_to_i420(&[0; 10], 4, 4, 8).is_none(), "a frame cut short is no frame");
    }

    #[test]
    fn an_odd_yuyv_frame_keeps_its_last_row() {
        let out = yuyv_to_i420(&yuyv(4, 3, 8), 4, 3, 8).unwrap();
        assert_eq!(out.len(), 12 + 2 * 4);
        // The last row's colour is that row's own: U of pair 0 on row 2 is 0 + 2.
        assert_eq!(out[12 + 2], 2);
        assert!(yuyv_to_i420(&yuyv(3, 2, 6), 3, 2, 6).is_none(), "YUYV comes in pairs");
    }

    #[test]
    fn nv12_and_i420_with_padded_rows_are_packed() {
        // 4×2, rows of 8, the colour plane at 16: light 0..8 per row, colour row "UVUV".
        let mut src = vec![0u8; 8 * 3];
        for y in 0..2 {
            for x in 0..4 {
                src[y * 8 + x] = (y * 4 + x) as u8;
            }
        }
        src[16..20].copy_from_slice(&[50, 60, 51, 61]);
        assert_eq!(nv12_packed(&src, 4, 2, 8, 16).unwrap(), vec![0, 1, 2, 3, 4, 5, 6, 7, 50, 60, 51, 61]);
        // Already packed: the same bytes.
        let packed: Vec<u8> = (0..12).collect();
        assert_eq!(nv12_packed(&packed, 4, 2, 4, 8).unwrap(), packed);
        assert!(nv12_packed(&packed[..10], 4, 2, 4, 8).is_none());
        // I420 4×2 with rows of 6 (colour rows of 3).
        let mut src = vec![0u8; 6 * 2 + 3 * 2];
        src[..4].copy_from_slice(&[1, 2, 3, 4]);
        src[6..10].copy_from_slice(&[5, 6, 7, 8]);
        src[12..14].copy_from_slice(&[9, 10]);
        src[15..17].copy_from_slice(&[11, 12]);
        assert_eq!(i420_packed(&src, 4, 2, 6).unwrap(), vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    }

    /// A JPEG made here, and the same without its Huffman tables, as a camera's MJPEG frame comes.
    fn camera_jpeg() -> (Vec<u8>, Vec<u8>) {
        let img = image::RgbImage::from_fn(32, 16, |x, y| image::Rgb([(x * 8) as u8, (y * 16) as u8, 128]));
        let mut whole = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut whole, 90).encode_image(&img).unwrap();
        let mut bare = whole[..2].to_vec();
        let mut i = 2;
        loop {
            let marker = whole[i + 1];
            if marker == 0xDA {
                bare.extend_from_slice(&whole[i..]);
                break;
            }
            let len = u16::from_be_bytes([whole[i + 2], whole[i + 3]]) as usize;
            if marker != 0xC4 {
                bare.extend_from_slice(&whole[i..i + 2 + len]);
            }
            i += 2 + len;
        }
        (whole, bare)
    }

    #[test]
    fn a_camera_jpeg_without_huffman_tables_gets_the_standard_ones() {
        let (whole, bare) = camera_jpeg();
        assert!(bare.len() < whole.len(), "the tables were taken out");
        let fixed = with_huffman(bare);
        let frame = crate::stream::decode(crate::stream::Message { kind: Kind::Jpeg, width: 0, height: 0, micros: 0, data: fixed }, 1, None, None).expect("decoded with the standard tables");
        assert_eq!((frame.width, frame.height), (32, 16));
        let px = frame.pixels.bytes();
        let original = image::load_from_memory(&whole).unwrap().to_rgba8();
        // The same picture as the whole JPEG gives (the encoder uses the standard tables).
        assert_eq!(px, original.as_raw().as_slice());
        // One with tables of its own is left as it is.
        assert_eq!(with_huffman(whole.clone()), whole);
        assert_eq!(STANDARD_DHT.len(), 420);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_v4l2_structures_are_laid_out_as_the_kernel_numbers_its_calls() {
        // The numbers linux/videodev2.h gives on a 64-bit system: they carry each structure's size.
        assert_eq!(v4l2::QUERYCAP, 0x8068_5600);
        assert_eq!(v4l2::ENUM_FMT, 0xC040_5602);
        assert_eq!(v4l2::G_FMT, 0xC0D0_5604);
        assert_eq!(v4l2::S_FMT, 0xC0D0_5605);
        assert_eq!(v4l2::REQBUFS, 0xC014_5608);
        assert_eq!(v4l2::QUERYBUF, 0xC058_5609);
        assert_eq!(v4l2::QBUF, 0xC058_560F);
        assert_eq!(v4l2::DQBUF, 0xC058_5611);
        assert_eq!(v4l2::STREAMON, 0x4004_5612);
        assert_eq!(v4l2::STREAMOFF, 0x4004_5613);
        assert_eq!(v4l2::S_PARM, 0xC0CC_5616);
        assert_eq!(v4l2::ENUM_FRAMESIZES, 0xC02C_564A);
        assert_eq!(std::mem::offset_of!(v4l2::Buffer, timestamp), 24);
        assert_eq!(std::mem::offset_of!(v4l2::Buffer, m), 64);
        assert_eq!(std::mem::offset_of!(v4l2::Format, fmt), 8);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_format_taken_is_mjpeg_first_or_the_one_asked() {
        use v4l2::*;
        assert_eq!(choose(&[YUYV, MJPG], None), Ok(MJPG));
        assert_eq!(choose(&[YUYV], None), Ok(YUYV));
        assert_eq!(choose(&[YUYV, MJPG], Some("yuyv")), Ok(YUYV));
        assert!(choose(&[YUYV], Some("nv12")).unwrap_err().contains("does not give nv12 (it gives YUYV)"));
        assert!(choose(&[fourcc(b"GREY")], None).unwrap_err().contains("it gives GREY"));
        assert!(choose(&[YUYV], Some("h264")).is_err());
        // A YUYV frame from the camera, with its rows padded, made I420.
        let (kind, data) = convert(&yuyv(4, 2, 10), YUYV, 4, 2, 10).unwrap();
        assert_eq!((kind, data.len()), (Kind::I420, 8 + 4));
        let (kind, data) = convert(&camera_jpeg().1, MJPG, 32, 16, 0).unwrap();
        assert_eq!(kind, Kind::Jpeg);
        assert!(data.windows(2).any(|w| w == [0xFF, 0xC4]), "the tables put in");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn listing_the_cameras_never_fails_and_opening_none_says_why() {
        // On a machine with no camera, an empty list; with one, each has its id and name.
        let SysValue::List(list) = v4l2::devices().unwrap() else { panic!() };
        for d in &list {
            let SysValue::Map(m) = d else { panic!() };
            assert!(m.iter().any(|(k, _)| k == "id") && m.iter().any(|(k, _)| k == "name"));
        }
        // A device that is not there is an error that names it.
        let source = std::sync::Arc::new(std::sync::Mutex::new(Vec::<crate::platform::SysValue>::new()));
        let told = source.clone();
        crate::stream::open("camera_test_missing", crate::stream::Opening {
            feed: feed(Ask { device: Some("/dev/video-not-there".into()), ..Default::default() }),
            colour: None,
            tell: Box::new(move |v| told.lock().unwrap().push(v)),
        })
        .unwrap();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let error = loop {
            let found = source.lock().unwrap().iter().find_map(|v| match v {
                SysValue::Map(m) => m.iter().find(|(k, _)| k == "error").map(|(_, e)| format!("{e:?}")),
                _ => None,
            });
            if let Some(e) = found {
                break e;
            }
            assert!(std::time::Instant::now() < until, "no error told");
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert!(error.contains("/dev/video-not-there"), "{error}");
        crate::stream::close("camera_test_missing");
    }
}
