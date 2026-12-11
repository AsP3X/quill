//! Fonts for the interface and the canvas.
//!
//! egui's bundled face is a light weight without bold or italic. Designs need both, so the system's Arial
//! family is used when it is installed (it is on every Mac and every Windows PC); otherwise the bundled face
//! stays and bold and italic text fall back to it. Nothing is downloaded or shipped.
//!
//! A design's text is drawn in the family and weight it names when that face is installed ([`crate::faces`]).
//! A face is read from its file the first time text asks for it, so the first frame may still show the
//! interface face; the next one shows the real one.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use egui::epaint::text::{Blob, VariationCoords};
use egui::{FontData, FontDefinitions, FontFamily};

use crate::app::lock;
use crate::faces::{self, Face};
use crate::render::{BOLD_FAMILY, ITALIC_FAMILY};

/// The faces designs are drawn in, as far as they have been handed to egui.
struct Bound {
    /// Everything egui has been given: the interface fonts and each face a design asked for.
    definitions: FontDefinitions,
    /// The fonts tried after a face, for the characters it lacks.
    fallback: Vec<String>,
    /// What each interface and symbol font is (its file's name), by the name egui knows it by.
    described: HashMap<String, String>,
    /// The faces egui draws with now, by the name they were given.
    active: HashSet<String>,
    /// The faces given to egui that it takes up with its next frame.
    sent: Vec<String>,
    /// The faces text asked for that have not been read yet.
    wanted: Vec<&'static Face>,
    /// The faces whose file couldn't be read; they are not asked for again.
    broken: HashSet<String>,
    /// The font files read so far; a collection's faces share one.
    files: HashMap<PathBuf, Blob>,
}

/// `None` until [`install`] ran (and in tests, where no text is drawn).
static BOUND: Mutex<Option<Bound>> = Mutex::new(None);

/// A number that changes whenever the faces egui can draw with do.
// Human: what `choose` answers stays the same until then, so an answer can be kept with the number it was
// given under and used again while the number is the same ([`crate::render::FaceChoice`]).
static CHANGES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The number of the faces as they are now: an answer of [`choose`] holds while this stays the same.
// Agent: one atomic read, no lock; safe on any thread.
#[must_use]
pub fn changes() -> u64 {
    CHANGES.load(std::sync::atomic::Ordering::Acquire)
}

/// How text of one family, weight and slant is drawn.
pub struct Chosen {
    /// The egui family holding the face.
    pub family: FontFamily,
    /// For a variable font: the weight to set it to.
    pub coords: VariationCoords,
    /// Whether the letters are to be slanted, because the family has no italic of its own.
    pub slant: bool,
}

/// The name a face has in egui.
fn name_of(face: &Face) -> String {
    format!("face:{}:{}", face.path.display(), face.index)
}

/// The installed face for text of `family` at `weight`, once egui can draw with it. `None` when there is no
/// such face or it isn't ready yet: it is then asked for, and [`sync`] makes it ready.
// Agent: called while text is laid out, possibly inside egui's font lock: TOUCHES no egui context.
#[must_use]
pub fn choose(family: &str, weight: u16, italic: bool) -> Option<Chosen> {
    let mut bound = lock(&BOUND);
    let bound = bound.as_mut()?;
    let face = faces::pick(family, weight, italic)?;
    let name = name_of(face);
    if bound.active.contains(&name) {
        let coords = face.weights.map_or_else(VariationCoords::default, |(lightest, heaviest)| {
            VariationCoords::new([(b"wght", f32::from(weight).clamp(lightest, heaviest))])
        });
        return Some(Chosen { family: FontFamily::Name(name.into()), coords, slant: italic && !face.italic });
    }
    if !bound.broken.contains(&name) && !bound.sent.contains(&name) && !bound.wanted.iter().any(|had| std::ptr::eq(*had, face)) {
        bound.wanted.push(face);
    }
    None
}

/// Asks for the face of `family` at `weight` ahead of the text that will use it, so [`sync`] can make it ready
/// before that text is measured.
pub fn want(family: &str, weight: u16, italic: bool) {
    drop(choose(family, weight, italic));
}

/// Whether faces are waiting to be made ready, so another frame is needed.
#[must_use]
pub fn pending() -> bool {
    lock(&BOUND).as_ref().is_some_and(|bound| !bound.wanted.is_empty() || !bound.sent.is_empty())
}

/// Hands the faces text asked for to egui. Returns whether faces became ready, in which case every document
/// has to be laid out again: its text was measured in another face.
// Agent: MAIN-THREAD; READS font files; call outside any egui lock.
pub fn sync(ctx: &egui::Context) -> bool {
    let mut guard = lock(&BOUND);
    let Some(bound) = guard.as_mut() else { return false };
    if !bound.wanted.is_empty() {
        // Human: hinting pulls letters onto whole pixels, which suits interface text at one size; a design's
        // text is seen at every zoom, where that makes the spacing between letters uneven. Its faces are
        // drawn as the font's outlines are.
        let plain = egui::epaint::text::FontTweak { hinting: Some(false), ..Default::default() };
        for face in std::mem::take(&mut bound.wanted) {
            let name = name_of(face);
            let bytes = match bound.files.get(&face.path) {
                Some(bytes) => Some(bytes.clone()),
                None => std::fs::read(&face.path).ok().map(|bytes| -> Blob { Arc::new(bytes) }),
            };
            let Some(bytes) = bytes else {
                log::warn!("couldn't read the font file {}", face.path.display());
                bound.broken.insert(name);
                continue;
            };
            bound.files.insert(face.path.clone(), bytes.clone());
            // Human: egui puts a font's whole line gap under its letters, so a face with a large one (Bahnschrift,
            // Calibri) sits high in its line and initials look off-centre in a circle. Half the gap belongs above
            // the letters, as browsers set it; this moves the letters only, not what is measured.
            let tweak = egui::epaint::text::FontTweak { y_offset_factor: half_line_gap((*bytes).as_ref(), face.index), ..plain.clone() };
            bound.definitions.font_data.insert(name.clone(), Arc::new(FontData::from_blob(bytes, face.index).tweak(tweak)));
            let mut chain = vec![name.clone()];
            chain.extend(bound.fallback.iter().cloned());
            bound.definitions.families.insert(FontFamily::Name(name.clone().into()), chain);
            bound.sent.push(name);
        }
        ctx.set_fonts(bound.definitions.clone());
    }
    if bound.sent.is_empty() {
        return false;
    }
    // Human: egui takes new fonts up at once when no text was laid out yet in this frame, else with the next.
    let sent = &bound.sent;
    if !ctx.fonts(|fonts| sent.iter().all(|name| fonts.definitions().font_data.contains_key(name))) {
        return false;
    }
    let ready = std::mem::take(&mut bound.sent);
    bound.active.extend(ready);
    CHANGES.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    true
}

/// Text that is not drawn in the face it asks for: a family stood in for, a weight or slant the family
/// lacks, or letters taken from another font.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Substitution {
    /// The family the text asks for.
    pub family: String,
    /// The weight it asks for.
    pub weight: u16,
    /// Whether it asks for an italic.
    pub italic: bool,
    /// What it is drawn in instead.
    pub drawn: String,
    /// Why, in a few words.
    pub why: String,
}

/// What of `texts` (each face asked for with the characters set in it) is not drawn as asked: a family stood
/// in for, a weight or slant it lacks, and letters its face lacks, with the font each is taken from instead.
// Human: a file must never pass for the design when its text is set in another face: every stand-in is said,
// down to one letter taken from a symbol font.
// Agent: TAKES the fonts' lock; READS the font file of a face not read before.
#[must_use]
pub fn substitutions(texts: &std::collections::BTreeMap<(String, u16, bool), std::collections::BTreeSet<char>>) -> Vec<Substitution> {
    let mut found = Vec::new();
    for ((family, weight, italic), letters) in texts {
        let said = |drawn: String, why: String| Substitution { family: family.clone(), weight: *weight, italic: *italic, drawn, why };
        let drawn_in = faces::shown_as(family).map_or_else(|| "the interface font".to_owned(), str::to_owned);
        if !faces::installed(family) {
            found.push(said(drawn_in.clone(), "the family is not installed".to_owned()));
        } else if let Some(short) = faces::falls_short(family, *weight, *italic) {
            found.push(said(family.clone(), format!("the family {short}")));
        }
        for (font, lacking) in letters_from_elsewhere(family, *weight, *italic, letters) {
            let listed: Vec<String> = lacking.iter().map(|c| format!("{c} (U+{:04X})", u32::from(*c))).collect();
            match font {
                Some(font) => found.push(said(font, format!("{drawn_in} lacks {}", listed.join(", ")))),
                None => found.push(said("an empty box".to_owned(), format!("no font has {}", listed.join(", ")))),
            }
        }
    }
    found
}

/// The letters of `letters` that the face of `family` at `weight` lacks, by the font each is taken from
/// instead (`None`: from no font; egui draws an empty box).
// Human: egui tries the fonts after a face in order for a letter it lacks; this asks the fonts' own tables
// in the same order.
fn letters_from_elsewhere(family: &str, weight: u16, italic: bool, letters: &std::collections::BTreeSet<char>) -> Vec<(Option<String>, Vec<char>)> {
    use skrifa::MetadataProvider as _;
    let mut guard = lock(&BOUND);
    let Some(bound) = guard.as_mut() else { return Vec::new() };
    // The face, then the fonts egui tries after it; text in no face is in the interface's family.
    let mut chain: Vec<(String, Blob, u32)> = Vec::new();
    let names: Vec<String> = if let Some(face) = faces::pick(family, weight, italic) {
        let bytes = bound.files.get(&face.path).cloned().or_else(|| std::fs::read(&face.path).ok().map(|bytes| -> Blob { Arc::new(bytes) }));
        if let Some(bytes) = bytes {
            bound.files.insert(face.path.clone(), bytes.clone());
            chain.push((String::new(), bytes, face.index));
        }
        bound.fallback.clone()
    } else {
        let interface = if italic {
            FontFamily::Name(ITALIC_FAMILY.into())
        } else if weight >= 600 {
            FontFamily::Name(BOLD_FAMILY.into())
        } else if faces::looks_fixed(family) {
            FontFamily::Monospace
        } else {
            FontFamily::Proportional
        };
        bound.definitions.families.get(&interface).cloned().unwrap_or_default()
    };
    for name in names {
        if let Some(data) = bound.definitions.font_data.get(&name) {
            chain.push((bound.described.get(&name).cloned().unwrap_or(name), data.font.clone(), data.index));
        }
    }
    let maps: Vec<(String, Option<skrifa::charmap::Charmap<'_>>)> = chain
        .iter()
        .map(|(name, bytes, index)| (name.clone(), skrifa::FontRef::from_index((**bytes).as_ref(), *index).ok().map(|font| font.charmap())))
        .collect();
    let has =
        |map: &Option<skrifa::charmap::Charmap<'_>>, c: char| map.as_ref().is_some_and(|map| map.map(c).is_some_and(|glyph| glyph.to_u32() != 0));
    let mut from: Vec<(Option<String>, Vec<char>)> = Vec::new();
    for c in letters.iter().copied().filter(|c| !c.is_whitespace() && !c.is_control()) {
        let font = match maps.iter().position(|(_, map)| has(map, c)) {
            Some(0) => continue,
            Some(at) => maps.get(at).map(|(name, _)| name.clone()),
            None => None,
        };
        match from.iter_mut().find(|(had, _)| *had == font) {
            Some((_, lacking)) => lacking.push(c),
            None => from.push((font, vec![c])),
        }
    }
    from
}

/// Gives `ctx` the fonts the app's own context has: the interface's and every face of a design handed to it.
// Human: the faces a design's text is drawn in are chosen for all contexts at once (`choose`); another
// context draws them only when it has been given them too.
pub fn mirror(ctx: &egui::Context) {
    let definitions = lock(&BOUND).as_ref().map(|bound| bound.definitions.clone()).unwrap_or_default();
    ctx.set_fonts(definitions);
}

/// A whole number of `N` bytes at `at` in a font file, most significant byte first.
fn bytes_at<const N: usize>(file: &[u8], at: usize) -> Option<[u8; N]> {
    file.get(at..at.checked_add(N)?)?.try_into().ok()
}

/// Half of the line gap of face `index` in a font file, as a fraction of its size; 0 when the file can't be
/// read that far. The gap is the one egui adds to a line: the typographic one when the font asks for its
/// typographic metrics to be used, else the one of its `hhea` table.
fn half_line_gap(file: &[u8], index: u32) -> f32 {
    let read = || -> Option<f32> {
        let short = |at: usize| bytes_at::<2>(file, at).map(u16::from_be_bytes);
        let signed = |at: usize| bytes_at::<2>(file, at).map(i16::from_be_bytes);
        let long = |at: usize| bytes_at::<4>(file, at).map(u32::from_be_bytes).and_then(|value| usize::try_from(value).ok());
        // A collection starts with a list of where each of its faces begins.
        let start = if file.get(..4)? == b"ttcf" { long(12 + 4 * usize::try_from(index).ok()?)? } else { 0 };
        let table = |tag: &[u8; 4]| -> Option<usize> {
            (0..usize::from(short(start + 4)?))
                .map(|at| start + 12 + 16 * at)
                .find(|entry| file.get(*entry..*entry + 4) == Some(tag))
                .and_then(|entry| long(entry + 8))
        };
        let per_em = f32::from(short(table(b"head")? + 18)?);
        let typographic = table(b"OS/2").filter(|os2| short(os2 + 62).is_some_and(|selection| selection & 0x80 != 0));
        let gap = match typographic {
            Some(os2) => signed(os2 + 72)?,
            None => signed(table(b"hhea")? + 8)?,
        };
        (per_em > 0.0).then(|| (f32::from(gap) / per_em / 2.0).clamp(0.0, 0.5))
    };
    read().unwrap_or(0.0)
}

/// Where to look for the regular, bold and italic faces, first match wins.
// Human: macOS keeps Arial in Supplemental; Windows has it in its fonts folder (a bare file name here is
// looked for there, see `read`); the Linux paths are the common Liberation Sans (metric-compatible with Arial)
// for the Linux port later.
const CANDIDATES: [[&str; 3]; 3] = [
    [
        "/System/Library/Fonts/Supplemental/Arial.ttf",
        "/System/Library/Fonts/Supplemental/Arial Bold.ttf",
        "/System/Library/Fonts/Supplemental/Arial Italic.ttf",
    ],
    ["arial.ttf", "arialbd.ttf", "ariali.ttf"],
    [
        "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationSans-Italic.ttf",
    ],
];

/// Symbol faces tried after the text face, for interface glyphs Arial lacks (⌂ ▭ ◯ ☾ ☰ ▾).
const SYMBOL_FALLBACKS: [&str; 3] = ["/System/Library/Fonts/Apple Symbols.ttf", "seguisym.ttf", "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"];

/// The bytes of the font file `name`: a whole path, or a bare file name in Windows' fonts folder.
// Human: Windows says where it is installed in `SystemRoot` (usually `C:\Windows`); a Mac has no such variable,
// so the bare names are simply not found there.
fn read(name: &str) -> Option<Vec<u8>> {
    if name.contains(['/', '\\']) {
        return std::fs::read(name).ok();
    }
    let windows = std::env::var_os("SystemRoot").or_else(|| std::env::var_os("windir"))?;
    std::fs::read(std::path::Path::new(&windows).join("Fonts").join(name)).ok()
}

/// The symbol faces to try, in order: those in the folders added with `--fonts` (by the file names of
/// [`SYMBOL_FALLBACKS`]), then the system's.
// Human: a folder given with `--fonts` is meant to decide the look, so its symbol font goes ahead of the
// system's. Before, a Linux export given Apple Symbols still drew ⌘ from DejaVu Sans.
fn symbol_paths(added: &[PathBuf]) -> Vec<String> {
    let names = SYMBOL_FALLBACKS.map(|path| path.rsplit(['/', '\\']).next().unwrap_or(path));
    let given = added.iter().flat_map(|folder| names.map(|name| folder.join(name).to_string_lossy().into_owned()));
    given.chain(SYMBOL_FALLBACKS.map(str::to_owned)).collect()
}

/// The interface fonts, from the font files `read` finds: the system's sans-serif in regular, bold and italic
/// with the symbol faces after it, or egui's bundled face with the symbol faces when there is none. With them,
/// what each font is, for a summary that names the font a letter was taken from.
// Human: the symbol faces come after the text face in every family. Without a system sans-serif they were
// added to bold and italic only, and the regular text of a Linux computer without Liberation Sans drew ⌘ as an
// empty box.
fn interface_fonts(symbols: &[String], read: &dyn Fn(&str) -> Option<Vec<u8>>) -> (FontDefinitions, HashMap<String, String>) {
    let mut fonts = FontDefinitions::default();
    let mut described: HashMap<String, String> = fonts.font_data.keys().map(|name| (name.clone(), format!("egui's {name}"))).collect();
    let file_name = |path: &str| path.rsplit(['/', '\\']).next().unwrap_or(path).to_owned();
    let mut fallback: Vec<String> = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let mut taken = HashSet::new();
    for (n, path) in symbols.iter().enumerate() {
        if taken.contains(&file_name(path)) {
            continue;
        }
        if let Some(bytes) = read(path) {
            taken.insert(file_name(path));
            let name = format!("symbols-{n}");
            fonts.font_data.insert(name.clone(), Arc::new(FontData::from_owned(bytes)));
            described.insert(name.clone(), file_name(path));
            fallback.push(name);
        }
    }
    let found = CANDIDATES.iter().find_map(|[regular, bold, italic]| Some(([*regular, *bold, *italic], read(regular)?, read(bold), read(italic))));
    let mut family = |name: &str, path: &str, bytes: Option<Vec<u8>>, fonts: &mut FontDefinitions| {
        let mut list = Vec::new();
        if let Some(bytes) = bytes {
            fonts.font_data.insert(name.to_owned(), Arc::new(FontData::from_owned(bytes)));
            described.insert(name.to_owned(), file_name(path));
            list.push(name.to_owned());
        }
        list.extend(fallback.iter().cloned());
        list
    };
    if let Some(([regular_path, bold_path, italic_path], regular, bold, italic)) = found {
        let proportional = family("system-regular", regular_path, Some(regular), &mut fonts);
        let bold = family("system-bold", bold_path, bold, &mut fonts);
        let italic = family("system-italic", italic_path, italic, &mut fonts);
        fonts.families.insert(FontFamily::Proportional, proportional);
        fonts.families.insert(FontFamily::Name(BOLD_FAMILY.into()), bold);
        fonts.families.insert(FontFamily::Name(ITALIC_FAMILY.into()), italic);
    } else {
        log::warn!("no system sans-serif font found; using egui's bundled face (no bold or italic)");
        fonts.families.insert(FontFamily::Proportional, fallback.clone());
        fonts.families.insert(FontFamily::Name(BOLD_FAMILY.into()), fallback.clone());
        fonts.families.insert(FontFamily::Name(ITALIC_FAMILY.into()), fallback);
    }
    (fonts, described)
}

/// Installs the fonts into `ctx`. Logs once and keeps egui's face when no system font is found.
pub fn install(ctx: &egui::Context) {
    let (fonts, described) = interface_fonts(&symbol_paths(&faces::added_folders()), &read);
    let fallback = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    *lock(&BOUND) = Some(Bound {
        definitions: fonts.clone(),
        fallback,
        described,
        active: HashSet::new(),
        sent: Vec::new(),
        wanted: Vec::new(),
        broken: HashSet::new(),
        files: HashMap::new(),
    });
    CHANGES.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    ctx.set_fonts(fonts);
    // Human: the interface text is small (12 px); egui's defaults are larger.
    ctx.all_styles_mut(|style| {
        use egui::{FontId, TextStyle};
        style.text_styles.insert(TextStyle::Body, FontId::proportional(12.5));
        style.text_styles.insert(TextStyle::Button, FontId::proportional(12.5));
        style.text_styles.insert(TextStyle::Small, FontId::proportional(10.5));
        style.text_styles.insert(TextStyle::Heading, FontId::proportional(16.0));
        style.text_styles.insert(TextStyle::Monospace, FontId::monospace(12.0));
        style.spacing.item_spacing = egui::vec2(6.0, 5.0);
        style.spacing.button_padding = egui::vec2(6.0, 3.0);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A font file with only the tables the line gap is read from: 1000 units per em, an `hhea` gap of 200
    /// and a typographic gap of 100, which counts when `typographic` is set.
    fn font(typographic: bool) -> Vec<u8> {
        let mut file = vec![0, 1, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0];
        let tables: [(&[u8; 4], Vec<u8>); 3] = [
            (b"head", {
                let mut head = vec![0; 54];
                head[18..20].copy_from_slice(&1000_u16.to_be_bytes());
                head
            }),
            (b"hhea", {
                let mut hhea = vec![0; 36];
                hhea[8..10].copy_from_slice(&200_i16.to_be_bytes());
                hhea
            }),
            (b"OS/2", {
                let mut os2 = vec![0; 96];
                os2[62..64].copy_from_slice(&(if typographic { 0x80_u16 } else { 0 }).to_be_bytes());
                os2[72..74].copy_from_slice(&100_i16.to_be_bytes());
                os2
            }),
        ];
        let mut at = 12 + 16 * tables.len();
        for (tag, table) in &tables {
            file.extend_from_slice(*tag);
            file.extend_from_slice(&[0; 4]);
            file.extend_from_slice(&u32::try_from(at).unwrap().to_be_bytes());
            file.extend_from_slice(&u32::try_from(table.len()).unwrap().to_be_bytes());
            at += table.len();
        }
        for (_, table) in tables {
            file.extend(table);
        }
        file
    }

    #[test]
    fn the_symbol_faces_follow_the_text_face_in_every_family_with_or_without_a_system_font() {
        let symbols = SYMBOL_FALLBACKS[2];
        // A Linux computer with DejaVu Sans and no Liberation Sans: egui's face, then the symbol face.
        let (fonts, described) = interface_fonts(&symbol_paths(&[]), &|path| (path == symbols).then(|| b"font".to_vec()));
        for family in [FontFamily::Proportional, FontFamily::Name(BOLD_FAMILY.into()), FontFamily::Name(ITALIC_FAMILY.into())] {
            assert!(fonts.families.get(&family).is_some_and(|list| list.contains(&"symbols-2".to_owned())), "{family:?}");
        }
        assert_eq!(described.get("symbols-2").map(String::as_str), Some("DejaVuSans.ttf"));
        // With Liberation Sans too, it comes first and the symbol face still follows it.
        let liberation = CANDIDATES[2];
        let (fonts, _) = interface_fonts(&symbol_paths(&[]), &|path| (path == symbols || liberation.contains(&path)).then(|| b"font".to_vec()));
        let regular = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
        assert_eq!(regular.first().map(String::as_str), Some("system-regular"));
        assert!(regular.contains(&"symbols-2".to_owned()));
    }

    #[test]
    fn a_symbol_font_in_a_folder_given_with_fonts_goes_ahead_of_the_systems_and_is_read_once() {
        let given = PathBuf::from("/given");
        let paths = symbol_paths(std::slice::from_ref(&given));
        let apple = given.join("Apple Symbols.ttf").to_string_lossy().into_owned();
        assert_eq!(paths.first(), Some(&apple));
        assert_eq!(paths.len(), 2 * SYMBOL_FALLBACKS.len());
        // Linux with DejaVu Sans installed and Apple Symbols given: Apple Symbols comes first.
        let found = |path: &str| (path == apple || path == SYMBOL_FALLBACKS[2]).then(|| b"font".to_vec());
        let (fonts, described) = interface_fonts(&paths, &found);
        let regular = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
        let symbols: Vec<&str> = regular.iter().filter(|name| name.starts_with("symbols-")).map(String::as_str).collect();
        assert_eq!(symbols.iter().map(|name| described[*name].as_str()).collect::<Vec<_>>(), ["Apple Symbols.ttf", "DejaVuSans.ttf"]);
        // The same file in the given folder and the system's is read only from the given folder.
        let both = |path: &str| (path == apple || path == SYMBOL_FALLBACKS[0]).then(|| b"font".to_vec());
        let (fonts, _) = interface_fonts(&paths, &both);
        let regular = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
        assert_eq!(regular.iter().filter(|name| name.starts_with("symbols-")).count(), 1);
    }

    #[test]
    fn half_of_a_fonts_line_gap_goes_above_its_letters() {
        assert!((half_line_gap(&font(false), 0) - 0.1).abs() < 1e-6);
        assert!((half_line_gap(&font(true), 0) - 0.05).abs() < 1e-6);
        // A file that ends early, or is no font at all, moves nothing.
        assert!(half_line_gap(&font(false)[..40], 0).abs() < f32::EPSILON);
        assert!(half_line_gap(b"not a font", 0).abs() < f32::EPSILON);
    }
}
