//! A list inside the records of a big model makes its first rows (`language::rows::INNER_FIRST`)
//! in every record, and when one record's list goes past them the scene is read again with
//! more, and the options past the first ones are drawn. Filmed (`--film`) from a file, as a
//! scene runs: the first card has two options, the second seven, and the last frame has to
//! show exactly those. Without a card to paint with, it says so and passes:
//! `cargo test --release --test inner_rows_grow -- --ignored`.

use std::path::{Path, PathBuf};
use std::process::Command;

fn has_card() -> bool {
    let instance = wgpu::Instance::default();
    pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).is_ok()
}

#[test]
#[ignore = "films with a graphics card; run with --ignored"]
fn a_list_in_a_record_past_its_first_rows_is_drawn_whole() {
    if !has_card() {
        eprintln!("no graphics card: not filmed");
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("inner-rows-grow-{}", std::process::id()));
    let home = dir.join("home");
    for d in [".config", ".cache", ".local/share", ".local/state", "run"] {
        std::fs::create_dir_all(home.join(d)).unwrap();
    }
    let frames = dir.join("frames");
    std::fs::create_dir_all(&frames).unwrap();
    let scene = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/inner-rows-grow.plm");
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
    c.arg("--scene").arg(&scene).arg("--film").arg(&frames).args(["--no-hud", "--seconds", "3", "--fps", "20"]);
    let done = c.output().expect("pleamar runs");
    let out = String::from_utf8_lossy(&done.stdout).into_owned();
    let said = String::from_utf8_lossy(&done.stderr).into_owned();
    let mut names: Vec<PathBuf> = std::fs::read_dir(&frames).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|x| x == "png")).collect();
    names.sort();
    let last = names.last().map(|p| image::open(p).unwrap().to_rgba8());
    let _ = std::fs::remove_dir_all(&dir);
    assert!(done.status.success(), "the film failed: {said}");
    assert!(out.contains("more rows made (cards.*.opts"), "the scene was not read again with more options: {out}");
    let img = last.expect("frames");
    // The film is at the scene's size or a multiple of it (the output's scale).
    let s = img.width() as f32 / 300.0;
    let red = |x: f32, y: f32| {
        let p = img.get_pixel((x * s) as u32, (y * s) as u32);
        p[0] > 200 && p[1] < 60 && p[2] < 60
    };
    // Card k's options: a row of 16 px boxes, 4 apart, from x 10; the rows 10 apart, from y 10.
    let shown = |card: usize| (0..12).filter(|&o| red(18.0 + 20.0 * o as f32, 18.0 + 26.0 * card as f32)).count();
    assert_eq!(shown(0), 2, "the first card shows its two options");
    assert_eq!(shown(1), 7, "the second card shows its seven, past the four made at first");
    assert!((0..12).all(|o| red(18.0 + 20.0 * o as f32, 18.0 + 26.0) == (o < 7)), "the seven are the first seven boxes");
}
