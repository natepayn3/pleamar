//! A text's box is measured in the same frame that shows the text (T12 in
//! `docs/08-limitations.md`): a row that comes and a text that grows a line at a time never
//! show a frame with letters outside their row's box, or a row squashed under its text.
//! Filmed (`--film`): in every frame, each row of pixels with a letter on it has the row's
//! fill just left of the letters. Without a card to paint with, it says so and passes:
//! `cargo test --release --test text_box_same_frame -- --ignored`.

use std::path::{Path, PathBuf};
use std::process::Command;

fn has_card() -> bool {
    let instance = wgpu::Instance::default();
    pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).is_ok()
}

#[test]
#[ignore = "films with a graphics card; run with --ignored"]
fn every_letter_is_inside_its_box_in_every_frame() {
    if !has_card() {
        eprintln!("no graphics card: not filmed");
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("text-box-same-frame-{}", std::process::id()));
    let home = dir.join("home");
    for d in [".config", ".cache", ".local/share", ".local/state", "run"] {
        std::fs::create_dir_all(home.join(d)).unwrap();
    }
    let frames = dir.join("frames");
    std::fs::create_dir_all(&frames).unwrap();
    let scene = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/text-box-same-frame.plm");
    let mut c = Command::new(env!("CARGO_BIN_EXE_pleamar"));
    c.env_clear();
    for keep in ["PATH", "LD_LIBRARY_PATH", "VK_ICD_FILENAMES", "VK_DRIVER_FILES", "LIBGL_ALWAYS_SOFTWARE", "WGPU_BACKEND", "WGPU_ADAPTER_NAME"] {
        if let Some(v) = std::env::var_os(keep) {
            c.env(keep, v);
        }
    }
    c.env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("XDG_RUNTIME_DIR", home.join("run"))
        .env("PLEAMAR_SOCKETS", home.join("run"))
        .env("PLEAMAR_NO_SKILL_REFRESH", "1");
    c.arg("--scene").arg(&scene).arg("--film").arg(&frames).args(["--no-hud", "--seconds", "2.2"]);
    let done = c.output().expect("pleamar runs");
    let said = String::from_utf8_lossy(&done.stderr).into_owned();
    let mut names: Vec<PathBuf> = std::fs::read_dir(&frames).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|x| x == "png")).collect();
    names.sort();
    let mut outside = Vec::new();
    for p in &names {
        let img = image::open(p).unwrap().to_rgb8();
        let s = img.width() as f32 / 300.0;
        let at = |x: f32, y: u32| img.get_pixel((x * s) as u32, y);
        // The rows' fill (#ddeeff), at the left of their padding, where no letter reaches.
        let fill = |x: f32, y: u32| {
            let q = at(x, y);
            q[0].abs_diff(0xdd) <= 3 && q[1].abs_diff(0xee) <= 3 && q[2].abs_diff(0xff) <= 3
        };
        let letters = (0..img.height()).filter(|&y| (18..260).any(|x| at(x as f32, y).0.iter().map(|v| *v as u32).sum::<u32>() < 300)).filter(|&y| !fill(13.0, y)).count();
        if letters > 0 {
            outside.push(format!("{} ({letters} rows of pixels)", p.file_name().unwrap().to_string_lossy()));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(done.status.success(), "the film failed: {said}");
    assert!(names.len() > 100, "the film has its frames: {}", names.len());
    assert!(outside.is_empty(), "letters outside their row's box: {}", outside.join(", "));
}
