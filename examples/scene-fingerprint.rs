//! A fingerprint of everything the compiler makes of a scene: `scene-fingerprint SCENE…`.
//! Each of the scene's lists is printed with `{:?}` and hashed; a change that must not
//! change the compiled scene (a faster compiler, shared trees) gives the same line.
//! It reads the scene as `--check` does, without running it. `--no-hash` only reads them.
use std::hash::{Hash, Hasher};

fn h<T: std::fmt::Debug>(v: &T) -> u64 {
    let mut s = std::collections::hash_map::DefaultHasher::new();
    format!("{v:?}").hash(&mut s);
    s.finish()
}

fn main() {
    // `--no-hash`: only read the scenes (to time reading them).
    let hash = !std::env::args().any(|a| a == "--no-hash");
    for path in std::env::args().skip(1).filter(|a| a != "--no-hash") {
        let scene = match pleamar::read_scene(&path) {
            Ok(s) => s,
            Err(e) => {
                println!("{path}: error {}", h(&e.to_string()));
                continue;
            }
        };
        let s = &scene;
        if !hash {
            let c = pleamar::scene_counts(s);
            println!("{path}: read · {} props, {} instrs, {} rules, {} zones", c.0, c.1, c.2, c.3);
            continue;
        }
        let parts: Vec<(&str, u64)> = vec![
            ("props", h(&s.props)),
            ("instrs", h(&s.instrs)),
            ("behaviors", h(&s.behaviors)),
            ("prop_aliases", h(&s.prop_aliases)),
            ("zones", h(&s.zones)),
            ("zblocks", h(&s.zblocks)),
            ("zone_springs", h(&s.zone_springs)),
            ("texts", h(&s.texts)),
            ("facts", h(&s.facts)),
            ("signals", h(&s.signals)),
            ("postures", h(&s.postures)),
            ("rules", h(&s.rules)),
            ("surfaces", h(&s.surfaces)),
            ("models", h(&s.models)),
            ("types", h(&s.types)),
            ("text_versions", h(&s.text_versions)),
            ("spans", h(&s.spans)),
            ("copy_rules", h(&s.copy_rules)),
            ("pages", h(&s.pages)),
            ("twin_of", h(&s.twin_of)),
            ("blur_values", h(&s.blur_values)),
            ("keyboard_while", h(&s.keyboard_while)),
            ("pose", h(&s.pose)),
        ];
        let mut all = std::collections::hash_map::DefaultHasher::new();
        for (_, v) in &parts {
            v.hash(&mut all);
        }
        let c = pleamar::scene_counts(s);
        println!("{path}: {:016x} · {} props, {} instrs, {} rules, {} zones", all.finish(), c.0, c.1, c.2, c.3);
        if std::env::var_os("FINGERPRINT_KINDS").is_some() {
            // How many instructions of each kind (what a smaller `Instr` would save).
            let mut kinds: std::collections::BTreeMap<String, usize> = Default::default();
            for i in &s.instrs {
                let d = format!("{i:?}");
                let k = d.split(|c: char| !c.is_alphanumeric()).next().unwrap_or("").to_owned();
                let k = if d.contains("(None)") && d.len() < 24 { format!("{k}(None)") } else { k };
                *kinds.entry(k).or_default() += 1;
            }
            println!("  {kinds:?}");
        }
        if std::env::var_os("FINGERPRINT_PARTS").is_some() {
            for (n, v) in parts {
                println!("  {n}: {v:016x}");
            }
        }
    }
}
