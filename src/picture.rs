//! The door a picture file comes in through: what `image` reads, except the JPEGs it reads wrong.
//!
//! A baseline JPEG can send its colours one scan at a time (all the brightness, then each chroma)
//! instead of interleaved in one: libjpeg's `cjpeg -scans` does, and so does Browse for its
//! screenshots under quality 90. zune-jpeg 0.5.15, `image`'s decoder, lays the rows of such a
//! scan out as if each were a whole row of MCUs: with the brightness sampled twice as tall as the
//! colour (4:2:0, almost every photo), it fills every other band of 8 rows, reads the rest of the
//! file out of step, and the picture comes out as horizontal green stripes. Those, and only those
//! (a baseline frame of several colours whose first scan carries fewer of them), are read with
//! jpeg-decoder, which handles them; everything else, the interleaved and progressive JPEGs and
//! every other format, stays with `image` as before, at its speed. Should jpeg-decoder fail on
//! one, `image` is still tried.

use image::{DynamicImage, ImageResult};

/// The most a picture read here may take, as `image` allows by default (`Limits::default`).
const MAX_BYTES: usize = 512 * 1024 * 1024;

/// A picture from its bytes, of any format `image` reads (`image::load_from_memory`).
pub fn decode(data: &[u8]) -> ImageResult<DynamicImage> {
    if scans_one_colour_at_a_time(data) {
        if let Some(img) = decode_by_scans(data) {
            return Ok(img);
        }
    }
    image::load_from_memory(data)
}

/// A picture from its file (`image::open`, its format told by its bytes).
pub fn open(path: impl AsRef<std::path::Path>) -> ImageResult<DynamicImage> {
    decode(&std::fs::read(path).map_err(image::ImageError::IoError)?)
}

/// Whether these bytes are a baseline (or extended) JPEG of several colours whose first scan does not
/// carry them all. Only the headers before that scan are read.
pub(crate) fn scans_one_colour_at_a_time(data: &[u8]) -> bool {
    if !data.starts_with(&[0xFF, 0xD8]) {
        return false;
    }
    let mut colours = None;
    let mut i = 2;
    loop {
        // Any number of 0xFF may stand before a marker.
        while data.get(i) == Some(&0xFF) && data.get(i + 1) == Some(&0xFF) {
            i += 1;
        }
        let (Some(&0xFF), Some(&marker)) = (data.get(i), data.get(i + 1)) else { return false };
        i += 2;
        match marker {
            0x01 | 0xD0..=0xD8 => continue,
            0xD9 => return false,
            _ => {}
        }
        let Some(len) = data.get(i..i + 2).map(|b| u16::from_be_bytes([b[0], b[1]]) as usize).filter(|&l| l >= 2) else { return false };
        let Some(segment) = data.get(i + 2..i + len) else { return false };
        match marker {
            // Baseline and extended, Huffman coded: the frames zune-jpeg decodes scan by scan.
            0xC0 | 0xC1 => colours = segment.get(5).copied(),
            // Progressive, lossless, arithmetic: its own way, or not at all.
            0xC2 | 0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => return false,
            0xDA => return matches!((colours, segment.first()), (Some(n), Some(&first)) if n > 1 && first < n),
            _ => {}
        }
        i += len;
    }
}

/// One of those, with jpeg-decoder: `None` if it can't, or if it is not RGB (a CMYK one goes to `image`).
fn decode_by_scans(data: &[u8]) -> Option<DynamicImage> {
    let mut decoder = jpeg_decoder::Decoder::new(data);
    decoder.set_max_decoding_buffer_size(MAX_BYTES);
    let pixels = decoder.decode().ok()?;
    let info = decoder.info()?;
    match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => image::RgbImage::from_raw(info.width.into(), info.height.into(), pixels).map(DynamicImage::ImageRgb8),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `tests/jpeg`: a 61 × 45 crop of `assets/desktop.png`, written by libjpeg-turbo's `cjpeg -quality 75`
    /// in each of the ways below (`-scans` with one colour per scan, or the brightness and then both
    /// chromas; `-restart`; `-progressive`; `-grayscale`), and `scans-420-ids-from-0` with its colours
    /// numbered from 0, as Browse numbers them. `reference-*.png` is what libjpeg-turbo's `djpeg` reads
    /// from them: every JPEG with the same sampling holds the same coefficients, so it decodes the same.
    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(format!("{}/tests/jpeg/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    /// What a decoder may differ from libjpeg by (its own IDCT and upsampling: 3 at most here), and on
    /// average; striped, `scans-420` was off by 54 on average.
    fn close_to(name: &str, reference: &str) {
        let ours = decode(&fixture(name)).unwrap_or_else(|e| panic!("{name}: {e}")).to_rgb8();
        let want = image::load_from_memory(&fixture(reference)).unwrap().to_rgb8();
        assert_eq!(ours.dimensions(), want.dimensions(), "{name}");
        let diffs: Vec<u32> = ours.as_raw().iter().zip(want.as_raw()).map(|(a, b)| a.abs_diff(*b) as u32).collect();
        let worst = *diffs.iter().max().unwrap();
        let mean = diffs.iter().sum::<u32>() as f32 / diffs.len() as f32;
        assert!(worst <= 12 && mean <= 1.0, "{name}: off from libjpeg by {worst} at worst, {mean:.2} on average");
    }

    #[test]
    fn a_jpeg_with_a_scan_per_colour_is_read_as_libjpeg_reads_it() {
        for name in ["scans-420.jpg", "scans-420-ids-from-0.jpg", "scans-420-restart.jpg", "scans-y-cbcr-420.jpg"] {
            close_to(name, "reference-420.png");
        }
        close_to("scans-444.jpg", "reference-444.png");
    }

    #[test]
    fn interleaved_progressive_and_gray_jpegs_still_read_right() {
        close_to("interleaved-420.jpg", "reference-420.png");
        close_to("progressive-420.jpg", "reference-420.png");
        close_to("progressive-444-restart.jpg", "reference-444.png");
        close_to("gray-restart.jpg", "reference-gray.png");
        assert_eq!(decode(&fixture("gray-restart.jpg")).unwrap().color(), image::ColorType::L8);
    }

    /// Only the JPEGs zune-jpeg reads wrong leave `image`: the rest keep its speed.
    #[test]
    fn only_a_baseline_jpeg_with_its_colours_in_several_scans_goes_aside() {
        for name in ["scans-420.jpg", "scans-420-ids-from-0.jpg", "scans-420-restart.jpg", "scans-y-cbcr-420.jpg", "scans-444.jpg"] {
            assert!(scans_one_colour_at_a_time(&fixture(name)), "{name}");
        }
        for name in ["interleaved-420.jpg", "progressive-420.jpg", "progressive-444-restart.jpg", "gray-restart.jpg", "reference-420.png"] {
            assert!(!scans_one_colour_at_a_time(&fixture(name)), "{name}");
        }
        // Cut short anywhere, it reads nothing past its end.
        let whole = fixture("scans-420.jpg");
        for end in 0..whole.len().min(700) {
            let _ = scans_one_colour_at_a_time(&whole[..end]);
        }
    }
}
