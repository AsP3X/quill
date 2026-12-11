//! `quill export` run as a user runs it, on a small design that uses only the open fonts kept beside it, and its
//! pictures compared with the ones kept in `golden/export`: on every system CI runs on, with or without a GPU.
//!
//! The design has text in Inter and `JetBrains Mono`, icons, shadows, pattern fills, a frosted panel and liquid
//! glass. `QUILL_BLESS=1` keeps the new pictures instead of comparing; make them on a Mac.

use std::path::{Path, PathBuf};
use std::process::Command;

/// A pixel is far from the kept one when a channel differs by more than this…
const NEAR: u8 = 10;
/// …and at most this share of the pixels may be far (as `matches_golden` in the renderer's tests).
const MOST_FAR: f64 = 0.004;

/// The folder of the fixture, its fonts and the kept pictures.
fn golden() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("golden").join("export")
}

/// The share of pixels of two pictures that are far apart, and the most a channel differs.
#[expect(clippy::cast_precision_loss, reason = "pixel counts far below f64's exact range")]
fn far_apart(old: &image::RgbaImage, new: &image::RgbaImage) -> (f64, u8) {
    let (old, new) = (old.as_raw().as_chunks::<4>().0, new.as_raw().as_chunks::<4>().0);
    let far = old.iter().zip(new).filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > NEAR)).count();
    let most = old.iter().zip(new).flat_map(|(a, b)| a.iter().zip(b).map(|(a, b)| a.abs_diff(*b))).max().unwrap_or(0);
    (far as f64 / old.len() as f64, most)
}

#[test]
fn quill_export_draws_the_fixture_as_the_kept_pictures_show_it() {
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("export-golden");
    let run = Command::new(env!("CARGO_BIN_EXE_quill"))
        .arg("export")
        .arg(golden().join("fixture.pen"))
        .arg("--out")
        .arg(&out)
        .arg("--fonts")
        .arg(golden().join("fonts"))
        // Human: a font standing in for Inter or JetBrains Mono would make the comparison meaningless.
        .arg("--strict-fonts")
        .arg("--overwrite")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "quill export failed: {said}");
    let summary: serde_json::Value = serde_json::from_slice(&run.stdout).unwrap();
    eprintln!("quill export drew the fixture with GPU {} in {} s", summary["gpu"], summary["seconds"]);
    let layers = summary["layers"].as_array().unwrap();
    assert_eq!(layers.len(), 2);
    for layer in layers {
        let name = layer["name"].as_str().unwrap();
        let made = image::open(layer["path"].as_str().unwrap()).unwrap().to_rgba8();
        let kept = golden().join(format!("{name}.png"));
        if std::env::var_os("QUILL_BLESS").is_some() {
            made.save(&kept).unwrap();
            continue;
        }
        let old = image::open(&kept).unwrap_or_else(|error| panic!("{}: {error}; make it with QUILL_BLESS=1", kept.display())).to_rgba8();
        assert_eq!(old.dimensions(), made.dimensions(), "{name} has another size");
        let (share, most) = far_apart(&old, &made);
        eprintln!("{name}: {:.3} % of the pixels far apart, at most {most} apart; effects {}", share * 100.0, layer["effects"]);
        assert!(share <= MOST_FAR, "{name}: {:.2} % of the pixels differ from the kept picture by more than {NEAR}", share * 100.0);
    }
}
