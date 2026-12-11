//! `quill export`: a design's layers drawn into PNG files with no window, no event loop and no display.
//!
//! The export draws on the processor (`raster`), and needs the window only for the egui context that lays
//! text out and holds the font picture. That context works without a window: it is given empty frames until
//! the faces of the design's text are ready, and then each layer is exported as the app exports it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use serde_json::{Value, json};

use crate::editor::Editor;
use crate::export::{self, Format, Options, PER_POINT, Report};
use crate::render::DisplayList;
use crate::{faces, fonts};

const USAGE: &str =
    "usage: quill export FILE.quill|FILE.pen --out DIR [--select ID[,ID...]] [--scale 1-3] [--fonts DIR]... [--strict-fonts] [--overwrite] [--cpu-glass]

Draws layers of the design into PNG files in DIR, with no window: every top-level layer, or the layers
--select names, one file each, named after the layer. Prints a summary in JSON. Exits 1 when a layer
could not be exported, 2 when the command is wrong.

  --scale N        pixels per unit of the design, 1 to 3 (default 2)
  --fonts DIR      also read the fonts in DIR, before the system's (may be given more than once);
                   a symbol font in it (Apple Symbols.ttf, seguisym.ttf, DejaVuSans.ttf) draws
                   letters a face lacks before the system's symbol fonts do
  --strict-fonts   fail a layer whose text is not drawn in the face it asks for
  --overwrite      replace files that are there already
  --cpu-glass      draw liquid glass on the processor even where there is a GPU, to compare the two
  --gpu-timeout S  wait at least S seconds for the GPU to draw a picture (default 5; it grows with the
                   picture, and tenfold on a software adapter)

Shader effects and liquid glass are drawn on a GPU of the export's own, with no window: the adapter
WGPU_ADAPTER_NAME names (WGPU_BACKEND picks vulkan, gl, dx12 or metal), else the system's, else a software one
(Mesa's lavapipe or llvmpipe, Windows' WARP). With no GPU at all, liquid glass is drawn on the processor (the
same picture, slower), and a layer with a shader effect fails.";

/// The size of the empty screen the context is given frames for; nothing is drawn on it.
const SCREEN: [f32; 2] = [1440.0, 900.0];
/// The most empty frames given while the faces of a design become ready.
// Human: each frame makes the faces ready that the last layout asked for; a design is ready after three or
// four. A design whose faces never settle stops here, with an error, instead of running on.
const MOST_PASSES: usize = 200;

/// What `quill export` was asked to do.
#[derive(Debug, PartialEq)]
struct Asked {
    file: PathBuf,
    out: PathBuf,
    select: Option<Vec<String>>,
    scale: u8,
    fonts: Vec<PathBuf>,
    strict_fonts: bool,
    overwrite: bool,
    gpu_timeout: Option<std::time::Duration>,
    cpu_glass: bool,
}

/// Reads the words after `quill export`.
fn parse(args: &[String]) -> Result<Asked, String> {
    let mut asked = Asked {
        file: PathBuf::new(),
        out: PathBuf::new(),
        select: None,
        scale: 2,
        fonts: Vec::new(),
        strict_fonts: false,
        overwrite: false,
        gpu_timeout: None,
        cpu_glass: false,
    };
    let (mut file, mut out) = (None, None);
    let mut words = args.iter();
    while let Some(word) = words.next() {
        let mut value = |what: &str| words.next().cloned().ok_or(format!("{word} needs {what}"));
        match word.as_str() {
            "--out" => out = Some(PathBuf::from(value("a folder")?)),
            "--select" => {
                let ids: Vec<String> = value("layer ids")?.split(',').map(str::trim).filter(|id| !id.is_empty()).map(str::to_owned).collect();
                if ids.is_empty() {
                    return Err("--select needs layer ids".to_owned());
                }
                asked.select.get_or_insert_with(Vec::new).extend(ids);
            }
            "--scale" => {
                asked.scale = value("a number from 1 to 3")?
                    .parse()
                    .ok()
                    .filter(|scale| export::SCALES.contains(scale))
                    .ok_or("--scale is a number from 1 to 3")?;
            }
            "--fonts" => asked.fonts.push(PathBuf::from(value("a folder")?)),
            "--strict-fonts" => asked.strict_fonts = true,
            "--overwrite" => asked.overwrite = true,
            "--cpu-glass" => asked.cpu_glass = true,
            "--gpu-timeout" => {
                let seconds = value("seconds")?;
                let seconds = seconds.parse::<f64>().ok().filter(|seconds| *seconds > 0.0).ok_or("--gpu-timeout is a number of seconds")?;
                asked.gpu_timeout = Some(std::time::Duration::try_from_secs_f64(seconds).map_err(|error| format!("--gpu-timeout: {error}"))?);
            }
            "--help" | "-h" => return Err(String::new()),
            flag if flag.starts_with("--") => return Err(format!("unknown option {flag}")),
            path if file.is_none() => file = Some(PathBuf::from(path)),
            extra => return Err(format!("only one design can be exported at a time, not also {extra}")),
        }
    }
    asked.file = file.ok_or("name the design to export")?;
    asked.out = out.ok_or("--out names the folder the files go to")?;
    Ok(asked)
}

/// An egui context with no window, which lays text out and draws it as the app's does on a screen of
/// [`PER_POINT`] pixels a point.
pub struct Drawer {
    ctx: egui::Context,
}

impl Default for Drawer {
    fn default() -> Drawer {
        Drawer::new()
    }
}

impl Drawer {
    /// A context with the app's fonts, given its first frame.
    // Human: egui has no fonts until its first frame; the faces of designs are read on a thread of their own
    // meanwhile.
    // Agent: SPAWNS the thread that reads the installed faces (`faces::warm`); sets the fonts of this process.
    #[must_use]
    pub fn new() -> Drawer {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(PER_POINT);
        fonts::install(&ctx);
        faces::warm();
        let drawer = Drawer { ctx };
        drawer.pass();
        drawer
    }

    /// The context.
    #[must_use]
    pub fn ctx(&self) -> &egui::Context {
        &self.ctx
    }

    fn pass(&self) {
        pass(&self.ctx);
    }

    /// Lays `editor`'s document out until the faces of all its text are ready, as the app does over its first
    /// frames.
    ///
    /// # Errors
    /// A sentence when the faces are still not ready after [`MOST_PASSES`] frames.
    // Human: a face is asked for when text is measured in it and is ready a frame later; the text measured in
    // a stand-in until then is measured again (`relayout`), or what follows it in a row would sit wrong.
    pub fn settle(&self, editor: &mut Editor) -> Result<(), String> {
        let measure = crate::render::measure_text(&self.ctx);
        for passes in 1..=MOST_PASSES {
            let synced = fonts::sync(&self.ctx);
            if synced {
                editor.relayout();
            }
            editor.refresh(&measure);
            self.pass();
            if !synced && !fonts::pending() && passes > 2 {
                return Ok(());
            }
        }
        Err(format!("the fonts of the design were still not ready after {MOST_PASSES} tries"))
    }
}

/// One empty frame of `ctx`: egui takes up the faces handed to it since the last one.
fn pass(ctx: &egui::Context) {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::from(SCREEN))),
        max_texture_side: Some(crate::render::MAX_ATLAS_SIDE),
        ..Default::default()
    };
    let mut drawn = ctx.run_ui(input, |_| {});
    // Nothing shows the frame: the font picture's changes are let go, as a window would have sent them on.
    drawn.textures_delta.clear();
}

/// Runs `work` with a context of its own to draw a file with: like [`Drawer`]'s, for a screen of
/// [`PER_POINT`] pixels a point whatever the window's, with the faces the window has made ready.
// Human: an export made in the app (the Export menu, `--export`, a model's `export_layers`) comes out as
// `quill export` makes it, whatever screen the window is on and whatever it drew before: the context is
// new for every file, and the design is laid out in it again.
// Agent: GIVES the new context the window's fonts and one empty frame (egui has no fonts before one); on any
// thread.
pub fn with_file_context<R>(work: impl FnOnce(&egui::Context) -> R) -> R {
    let ctx = egui::Context::default();
    ctx.set_pixels_per_point(PER_POINT);
    fonts::mirror(&ctx);
    pass(&ctx);
    work(&ctx)
}

/// One file to make: the layer and where it goes.
#[derive(Debug)]
struct Planned {
    id: String,
    name: String,
    target: PathBuf,
}

/// The layers to export, each with its file in `out`: named after the layer, with its id added to every name
/// that more than one layer would have.
fn plan(editor: &Editor, select: Option<&[String]>, out: &Path) -> Result<Vec<Planned>, String> {
    let ids: Vec<String> = match select {
        Some(ids) => {
            let unknown: Vec<&str> = ids.iter().filter(|id| editor.scene_node(id).is_none()).map(String::as_str).collect();
            if !unknown.is_empty() {
                return Err(format!("the design has no layer {}", unknown.join(", ")));
            }
            ids.to_vec()
        }
        None => editor.scene.iter().map(|scene| scene.id.clone()).collect(),
    };
    let named: Vec<(String, String)> =
        ids.into_iter().map(|id| (editor.scene_node(&id).map(|scene| scene.node.display_name()).unwrap_or_default(), id)).collect();
    let mut stems: BTreeMap<String, usize> = BTreeMap::new();
    for (name, _) in &named {
        *stems.entry(export::file_stem(name).to_lowercase()).or_default() += 1;
    }
    Ok(named
        .into_iter()
        .map(|(name, id)| {
            let stem = export::file_stem(&name);
            let stem = if stems.get(&stem.to_lowercase()).copied().unwrap_or(0) > 1 { format!("{stem} {}", export::file_stem(&id)) } else { stem };
            Planned { id, name, target: out.join(format!("{stem}.png")) }
        })
        .collect())
}

/// A file's size in pixels, when it was drawn, and what drawing it used.
type Drawn<'a> = (Option<(usize, usize)>, &'a Report);

/// What a file's summary says about its text, its effects and the problem it had.
fn summary(planned: &Planned, made: Result<Drawn<'_>, &str>) -> Value {
    let (size, report, error) = match made {
        Ok((size, report)) => (size, Some(report), None),
        Err(error) => (None, None, Some(error)),
    };
    let fonts: Vec<Value> = report
        .map(|report| fonts::substitutions(&report.texts))
        .unwrap_or_default()
        .into_iter()
        .map(|said| json!({ "family": said.family, "weight": said.weight, "italic": said.italic, "drawn": said.drawn, "why": said.why }))
        .collect();
    let effects: Vec<Value> = report
        .map(|report| {
            report.effects.iter().map(|((effect, device), count)| json!({ "effect": effect, "on": device.label(), "count": count })).collect()
        })
        .unwrap_or_default();
    json!({
        "id": planned.id,
        "name": planned.name,
        "path": planned.target.display().to_string(),
        "width": size.map(|(w, _)| w),
        "height": size.map(|(_, h)| h),
        "fonts": fonts,
        "effects": effects,
        "error": error,
    })
}

/// `quill export …`: exports the layers, prints the summary and says how it went.
#[must_use]
pub fn command(args: &[String]) -> ExitCode {
    let asked = match parse(args) {
        Ok(asked) => asked,
        Err(message) if message.is_empty() => {
            say(USAGE);
            return ExitCode::SUCCESS;
        }
        Err(message) => {
            complain(&format!("{message}\n{USAGE}"));
            return ExitCode::from(2);
        }
    };
    let started = Instant::now();
    faces::add_folders(&asked.fonts);
    crate::gpu::allow_own_device();
    if asked.cpu_glass {
        crate::render::draw_glass_on_cpu();
    }
    if let Some(least) = asked.gpu_timeout {
        crate::gpu::set_patience(least);
    }
    let drawer = Drawer::new();
    let mut editor = match Editor::open(&asked.file, 1) {
        Ok((editor, said)) => {
            if let Some(said) = said {
                complain(&format!("{}: {said}", asked.file.display()));
            }
            editor
        }
        Err(error) => {
            complain(&format!("{} couldn't be opened: {error}", asked.file.display()));
            return ExitCode::FAILURE;
        }
    };
    let planned = drawer.settle(&mut editor).and_then(|()| plan(&editor, asked.select.as_deref(), &asked.out)).and_then(|planned| {
        std::fs::create_dir_all(&asked.out).map_err(|error| format!("the folder {} couldn't be made: {error}", asked.out.display()))?;
        Ok(planned)
    });
    let planned = match planned {
        Ok(planned) => planned,
        Err(error) => {
            complain(&error);
            return ExitCode::FAILURE;
        }
    };
    let list = DisplayList::default();
    let strict = asked.strict_fonts;
    let vet = move |report: &Report| {
        let said = fonts::substitutions(&report.texts);
        match said.first() {
            Some(first) if strict => Err(format!(
                "its text is not drawn as asked ({} in all), and --strict-fonts is given: {} {}: {}",
                said.len(),
                first.family,
                first.weight,
                first.why
            )),
            _ => Ok(()),
        }
    };
    let mut layers = Vec::new();
    let mut failed = 0;
    for planned in &planned {
        editor.selection = vec![planned.id.clone()];
        let options = Options { format: Format::Png, scale: asked.scale, ..Default::default() };
        let made = if !asked.overwrite && planned.target.exists() {
            Err(format!("{} is there already; --overwrite replaces it", planned.target.display()))
        } else {
            export::Job::of(&editor, options, planned.target.clone(), asked.overwrite)
                .and_then(|job| job.laid_out_already().make_reported(&list, drawer.ctx(), &AtomicBool::new(false), &vet))
        };
        match &made {
            Ok(made) => layers.push(summary(planned, Ok((made.size, &made.report)))),
            Err(error) => {
                failed += 1;
                complain(&format!("layer \"{}\" ({}): {error}", planned.name, planned.id));
                layers.push(summary(planned, Err(error)));
            }
        }
    }
    let all = json!({
        "file": asked.file.display().to_string(),
        "out": asked.out.display().to_string(),
        "scale": asked.scale,
        "pixels_per_point": PER_POINT,
        "gpu": gpu_summary(),
        "exported": planned.len() - failed,
        "failed": failed,
        "seconds": (started.elapsed().as_secs_f64() * 100.0).round() / 100.0,
        "layers": layers,
    });
    say(&serde_json::to_string_pretty(&all).unwrap_or_default());
    if failed > 0 { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

/// The GPU in the summary: the adapter a device was made on, why none could be, or `null` when no layer
/// needed one (none is looked for then).
fn gpu_summary() -> Value {
    match (crate::gpu::adapter(), crate::gpu::why_none()) {
        (Some(adapter), _) => json!({ "name": adapter.name, "backend": adapter.backend, "kind": adapter.kind, "software": adapter.software }),
        (None, Some(why)) => json!({ "none": why }),
        (None, None) => Value::Null,
    }
}

#[expect(clippy::print_stdout, reason = "the summary of a command typed in a terminal or run by a check")]
fn say(text: &str) {
    println!("{text}");
}

#[expect(clippy::print_stderr, reason = "what went wrong, for the terminal or the check that ran the command")]
fn complain(text: &str) {
    eprintln!("{text}");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(words: &[&str]) -> Result<Asked, String> {
        super::parse(&words.iter().map(|word| (*word).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn the_export_command_reads_its_options_and_refuses_wrong_ones() {
        let asked = parse(&["a.quill", "--out", "shots"]).unwrap();
        assert_eq!((asked.file, asked.out, asked.select, asked.scale), (PathBuf::from("a.quill"), PathBuf::from("shots"), None, 2));
        let asked = parse(&[
            "--select",
            "a, b",
            "a.pen",
            "--scale",
            "3",
            "--fonts",
            "x",
            "--fonts",
            "y",
            "--out",
            "o",
            "--strict-fonts",
            "--overwrite",
            "--cpu-glass",
        ])
        .unwrap();
        assert_eq!(asked.select, Some(vec!["a".to_owned(), "b".to_owned()]));
        assert_eq!((asked.scale, asked.fonts.len(), asked.strict_fonts, asked.overwrite), (3, 2, true, true));
        assert!(asked.cpu_glass);
        assert!(parse(&["a.pen"]).is_err());
        assert!(parse(&["--out", "o"]).is_err());
        assert!(parse(&["a.pen", "--out", "o", "--scale", "4"]).is_err());
        assert!(parse(&["a.pen", "b.pen", "--out", "o"]).is_err());
        assert!(parse(&["a.pen", "--out", "o", "--select", ","]).is_err());
        assert!(parse(&["a.pen", "--out", "o", "--bogus"]).is_err());
        assert_eq!(parse(&["--help"]), Err(String::new()));
    }

    #[test]
    fn files_are_named_after_their_layers_with_the_id_added_where_names_clash() {
        let json = r#"{"version":"2.22","children":[
            {"type":"frame","id":"a1","name":"Card","x":0,"y":0,"width":10,"height":10},
            {"type":"frame","id":"b2","name":"card","x":20,"y":0,"width":10,"height":10},
            {"type":"frame","id":"c3","name":"Board / dark","x":40,"y":0,"width":10,"height":10}]}"#;
        let mut editor = Editor::new(pen_doc::read(json).unwrap(), None, 1);
        editor.refresh(&|_| (10.0, 10.0));
        let out = Path::new("out");
        let names: Vec<String> =
            plan(&editor, None, out).unwrap().iter().map(|p| p.target.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["Card a1.png", "card b2.png", "Board - dark.png"]);
        let picked = plan(&editor, Some(&["c3".to_owned()]), out).unwrap();
        assert_eq!((picked.len(), picked[0].name.as_str()), (1, "Board / dark"));
        assert!(plan(&editor, Some(&["nope".to_owned()]), out).unwrap_err().contains("nope"));
    }
}
