//! Strips comments and blank lines from `launcher/locales/*.txt` and writes them to
//! `OUT_DIR/locales/<code>.txt` for `i18n.rs`.

use std::env;
use std::path::{Path, PathBuf};

fn locales(out: &Path) {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap())
        .parent()
        .unwrap()
        .to_path_buf();
    let src = root.join("launcher").join("locales");
    println!("cargo:rerun-if-changed={}", src.display());
    let dir = out.join("locales");
    std::fs::create_dir_all(&dir).expect("creating the locales folder");
    for e in std::fs::read_dir(&src)
        .expect("reading launcher/locales")
        .flatten()
    {
        let p = e.path();
        if p.extension().is_none_or(|x| x != "txt") {
            continue;
        }
        println!("cargo:rerun-if-changed={}", p.display());
        let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        let mut kept = String::with_capacity(text.len());
        for line in text.lines() {
            let line = line.trim_start_matches('\u{feff}');
            let t = line.trim_start();
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            kept.push_str(line);
            kept.push('\n');
        }
        let name = p.file_stem().unwrap().to_string_lossy();
        std::fs::write(dir.join(format!("{name}.txt")), kept.as_bytes())
            .expect("writing a language file");
    }
}

fn main() {
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    locales(&out);
}
