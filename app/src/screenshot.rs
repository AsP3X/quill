//! `--screenshot <file.png>`: draw about 120 frames, save a picture of the window, quit.
//!
//! Run this way after a build to see what the window looks like.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::app::{ShotSlot, lock};

/// Frames drawn before the picture is taken (fonts, layout and the first zoom-to-fit have settled by then).
const FRAMES_BEFORE_SHOT: u64 = 120;

/// Where the window is put while the picture is made: far outside any screen.
const OFF_SCREEN: [f32; 2] = [-30000.0, -30000.0];

/// One pending screenshot.
pub struct Job {
    path: PathBuf,
    frames: u64,
    requested: bool,
    slot: ShotSlot,
    /// The export asked for with the picture (`--export`).
    export: Exporting,
}

/// Where the export asked for with a picture is.
enum Exporting {
    /// None was asked for.
    No,
    /// It is being made; the picture waits for it.
    Waiting,
    /// It is done, and this is how it went.
    Done(Result<(), String>),
}

impl Job {
    /// A screenshot to be saved at `path`.
    #[must_use]
    pub fn new(path: PathBuf) -> Job {
        Job { path, frames: 0, requested: false, slot: Arc::new(Mutex::new(None)), export: Exporting::No }
    }

    /// Makes the picture wait for an export (`--export`), which [`Job::exported`] says is done.
    pub fn wait_for_export(&mut self) {
        self.export = Exporting::Waiting;
    }

    /// Says how the export went: the run ends with a failure when it failed.
    pub fn exported(&mut self, how: Result<(), String>) {
        self.export = Exporting::Done(how);
    }

    /// Called every frame: keeps frames coming, asks for the picture, saves it and quits.
    pub fn frame(&mut self, ctx: &egui::Context) {
        ctx.request_repaint();
        // Human: macOS puts a new window on a screen wherever it was asked for; moved afterwards it stays away.
        if self.frames == 0 {
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(OFF_SCREEN[0], OFF_SCREEN[1])));
        }
        self.frames += 1;
        // Human: the run ends once the picture is saved; an export asked for with it is waited for, however
        // many frames it takes.
        let exporting = matches!(self.export, Exporting::Waiting);
        if !self.requested && !exporting && self.frames >= FRAMES_BEFORE_SHOT {
            self.requested = true;
            log::info!("screenshot: the window is at {:?}", ctx.input(|i| i.viewport().outer_rect));
            let slot = self.slot.clone();
            let wake = ctx.clone();
            ctx.request_screenshot(move |image| {
                *lock(&slot) = Some(image);
                wake.request_repaint();
            });
        }
        let image = lock(&self.slot).take();
        if let Some(image) = image {
            let mut code = match write_png(&self.path, &image) {
                Ok(()) => 0,
                Err(e) => {
                    complain(&format!("screenshot: {}: {e}", self.path.display()));
                    1
                }
            };
            if let Exporting::Done(Err(error)) = &self.export {
                complain(&format!("export: {error}"));
                code = 1;
            }
            // Human: the picture is the whole job; leave at once instead of going through the quit path.
            std::process::exit(code);
        }
    }
}

/// Says what went wrong on the terminal that started the run.
#[expect(clippy::print_stderr, reason = "a run that takes a picture and ends tells the terminal that started it what failed")]
fn complain(message: &str) {
    eprintln!("{message}");
}

/// Writes an egui picture as an 8-bit RGBA PNG.
fn write_png(path: &std::path::Path, image: &egui::ColorImage) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let [w, h] = image.size;
    let mut bytes = Vec::with_capacity(w * h * 4);
    for pixel in &image.pixels {
        bytes.extend_from_slice(&pixel.to_srgba_unmultiplied());
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, u32::try_from(w)?, u32::try_from(h)?);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&bytes)?;
    }
    craft_atomic::atomic_write(path, &out)?;
    Ok(())
}
