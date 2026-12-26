//! Every screen against its PNG in `goldens/`, pixel by pixel.
//!
//! `UPDATE_GOLDENS=1 cargo test -p asperitas-ui` writes the goldens again. Look at the contact sheet
//! before accepting a change to them. Keep the `-p`: other crates' goldens use the same variable.

#[allow(dead_code)]
mod screens;

use embedded_graphics_simulator::{OutputSettings, SimulatorDisplay};
use screens::{render, SCREENS};
use std::path::{Path, PathBuf};

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("goldens")
}

/// One test over the whole set, so a screen added to `SCREENS` cannot miss its check. It names every
/// screen that differs.
#[test]
fn every_screen_matches_its_golden() {
    let update = std::env::var_os("UPDATE_GOLDENS").is_some();
    let mut wrong = Vec::new();
    for (name, view) in SCREENS {
        let got = render(&view());
        let path = golden_dir().join(format!("{name}.png"));
        if update {
            got.to_grayscale_output_image(&OutputSettings::default())
                .save_png(&path)
                .unwrap();
        }
        match SimulatorDisplay::load_png(&path) {
            Err(e) => wrong.push(format!("{name}: cannot read {}: {e}", path.display())),
            Ok(want) => {
                if got.diff(&want).is_some() {
                    wrong.push(format!("{name}: pixels differ from {}", path.display()));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn every_golden_belongs_to_a_screen() {
    for entry in std::fs::read_dir(golden_dir()).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "png") {
            continue;
        }
        let stem = path.file_stem().unwrap().to_str().unwrap();
        assert!(
            SCREENS.iter().any(|(name, _)| *name == stem),
            "{} has no screen",
            path.display()
        );
    }
}
