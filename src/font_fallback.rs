//! Finds system fonts for characters the bundled fonts can't draw.
//!
//! Track titles can contain any Unicode. After each frame the text that was
//! painted is scanned for characters it hasn't seen before. A background thread
//! looks for an installed font with the ones the bundled fonts lack and adds it
//! behind them, so placeholder boxes fill in shortly after they first appear.

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui::epaint::text::{FontData, FontDefinitions, FontTweak, VariationCoords};
use eframe::egui::{self, FullOutput, Shape};
use skrifa::MetadataProvider;
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};

/// Loaded fonts stay in memory, so don't pull in huge collections.
const MAX_FONT_BYTES: u64 = 64 * 1024 * 1024;

/// Marks the fonts added here, as opposed to the bundled ones.
const NAME_PREFIX: &str = "system:";

pub fn install(ctx: &egui::Context) {
    let (tx, rx) = channel();
    let worker_ctx = ctx.clone();
    let spawned = std::thread::Builder::new()
        .name("aurora-font-fallback".into())
        .spawn(move || worker(&worker_ctx, &rx));
    if spawned.is_ok() {
        ctx.add_plugin(FontFallback { seen: HashSet::new(), tx, font_key: 0 });
    }
}

struct FontFallback {
    /// Characters already sent. Each one is looked up at most once.
    seen: HashSet<char>,
    tx: Sender<Vec<char>>,
    font_key: u64,
}

impl egui::Plugin for FontFallback {
    fn debug_name(&self) -> &'static str { "aurora-font-fallback" }

    fn on_begin_pass(&mut self, ui: &mut egui::Ui) {
        // Text measured with the placeholder glyph has the wrong width.
        let key = crate::theme::font_cache_key(ui.ctx());
        if key != self.font_key {
            self.font_key = key;
            crate::widgets::clear_text_metrics(ui.ctx());
        }
    }

    fn output_hook(&mut self, output: &mut FullOutput) {
        let mut new = Vec::new();
        for clipped in &output.shapes {
            collect_new_chars(&clipped.shape, &mut self.seen, &mut new);
        }
        if !new.is_empty() {
            let _ = self.tx.send(new);
        }
    }
}

fn collect_new_chars(shape: &Shape, seen: &mut HashSet<char>, new: &mut Vec<char>) {
    match shape {
        Shape::Vec(shapes) => {
            for s in shapes {
                collect_new_chars(s, seen, new);
            }
        }
        Shape::Text(text) if !text.galley.job.text.is_ascii() => {
            new.extend(text.galley.job.text.chars().filter(|&c| wants_glyph(c) && seen.insert(c)));
        }
        _ => {}
    }
}

/// Private-use characters mean something different in every font, so a glyph
/// from an unrelated one would be noise. egui draws the thin space itself.
fn wants_glyph(c: char) -> bool {
    !c.is_ascii()
        && !c.is_control()
        && c != '\u{2009}'
        && !matches!(c, '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..='\u{10FFFF}')
}

/// A font file worth trying. Lower tiers are preferred.
#[derive(Debug, PartialEq)]
struct Candidate {
    path: PathBuf,
    index: u32,
    tier: usize,
}

struct SystemFont {
    name: String,
    bytes: Cow<'static, [u8]>,
    index: u32,
    tier: usize,
    /// Drawn to look like a bitmap font.
    pixelated: bool,
    /// How many characters it covers.
    coverage: usize,
}

impl SystemFont {
    /// Returns `None` if the file is unusable or lacks `c`.
    fn load(candidate: &Candidate, c: char) -> Option<Self> {
        let Candidate { path, index, tier } = candidate;
        if std::fs::metadata(path).ok()?.len() > MAX_FONT_BYTES {
            return None;
        }
        let bytes = std::fs::read(path).ok()?;
        // egui panics on fonts it can't parse. This rejects those as well.
        if !font_has(&bytes, *index, c) {
            return None;
        }
        let font = skrifa::FontRef::from_index(&bytes, *index).ok()?;
        let coverage = font.charmap().mappings().count();
        let pixelated = is_pixelated(&font);
        Some(Self {
            name: font_name(path, *index),
            bytes: Cow::Owned(bytes),
            index: *index,
            tier: *tier,
            pixelated,
            coverage,
        })
    }

    /// Fonts stay loaded until exit, and egui copies any that aren't static.
    fn keep(mut self) -> Self {
        self.bytes = Cow::Borrowed(self.bytes.into_owned().leak());
        self
    }

    fn has(&self, c: char) -> bool { font_has(&self.bytes, self.index, c) }

    /// The order egui tries the loaded fonts in. Within a tier, fonts made for
    /// one script look better than catch-all ones, so smaller ones go first.
    fn rank(&self) -> (bool, usize, usize) { (self.pixelated, self.tier, self.coverage) }

    fn data(&self) -> FontData {
        FontData {
            font: self.bytes.clone(),
            index: self.index,
            // Variable fonts often default to their thinnest weight.
            tweak: FontTweak {
                coords: VariationCoords::new([(b"wght", 400.0)]),
                ..Default::default()
            },
        }
    }
}

fn font_name(path: &Path, index: u32) -> String {
    format!("{NAME_PREFIX}{}#{index}", path.display())
}

fn font_has(bytes: &[u8], index: u32, c: char) -> bool {
    skrifa::FontRef::from_index(bytes, index)
        .ok()
        .and_then(|font| font.charmap().map(c))
        .is_some_and(|glyph| glyph != skrifa::GlyphId::NOTDEF)
}

/// Pixel fonts look wrong at most sizes. Their outlines are made of squares, so
/// nearly every detailed glyph has only horizontal and vertical lines. In other
/// fonts few do, even with box-drawing characters.
fn is_pixelated(font: &skrifa::FontRef) -> bool {
    const SAMPLES: usize = 64;
    let charmap = font.charmap();
    let glyphs = font.outline_glyphs();
    let step = (charmap.mappings().count() / SAMPLES).max(1);
    let (mut detailed, mut blocky) = (0, 0);
    for (_, id) in charmap.mappings().step_by(step) {
        let mut pen = BlockyPen::default();
        let settings = DrawSettings::unhinted(Size::unscaled(), LocationRef::default());
        if glyphs.get(id).is_none_or(|glyph| glyph.draw(settings, &mut pen).is_err()) {
            continue;
        }
        if pen.lines > 8 || pen.slanted {
            detailed += 1;
            blocky += usize::from(!pen.slanted);
        }
    }
    blocky * 2 > detailed
}

/// Notes whether an outline has anything but horizontal and vertical lines.
#[derive(Default)]
struct BlockyPen {
    at: (f32, f32),
    lines: usize,
    slanted: bool,
}

impl OutlinePen for BlockyPen {
    fn move_to(&mut self, x: f32, y: f32) { self.at = (x, y); }

    fn line_to(&mut self, x: f32, y: f32) {
        self.lines += 1;
        self.slanted |= x != self.at.0 && y != self.at.1;
        self.at = (x, y);
    }

    fn quad_to(&mut self, _: f32, _: f32, x: f32, y: f32) {
        self.slanted = true;
        self.at = (x, y);
    }

    fn curve_to(&mut self, _: f32, _: f32, _: f32, _: f32, x: f32, y: f32) {
        self.slanted = true;
        self.at = (x, y);
    }

    fn close(&mut self) {}
}

/// Whether every font family can draw `c` without help from system fonts.
fn bundled_fonts_have(fonts: &FontDefinitions, c: char) -> bool {
    fonts.families.values().all(|names| {
        names
            .iter()
            .filter(|name| !name.starts_with(NAME_PREFIX))
            .filter_map(|name| fonts.font_data.get(name))
            .any(|data| font_has(&data.font, data.index, c))
    })
}

fn worker(ctx: &egui::Context, rx: &Receiver<Vec<char>>) {
    let mut loaded: Vec<SystemFont> = Vec::new();
    let mut searched_blocks = HashSet::new();
    while let Ok(mut chars) = rx.recv() {
        // Changing fonts rebuilds the glyph atlas, so handle a burst in one go.
        chars.extend(rx.try_iter().flatten());
        let mut fonts = ctx.fonts(|f| f.definitions().clone());
        let before = loaded.len();
        for c in chars {
            if bundled_fonts_have(&fonts, c) {
                continue;
            }
            // A font loaded for another script may have this character too, but
            // there can be a better match. Search once per 128 characters.
            let new_block = searched_blocks.insert(c as u32 >> 7);
            if new_block || !loaded.iter().any(|font| !font.pixelated && font.has(c)) {
                loaded.extend(find_font(c, &loaded));
            }
        }
        if loaded.len() == before {
            continue;
        }
        loaded.sort_by_key(SystemFont::rank);
        for font in &loaded {
            fonts.font_data.entry(font.name.clone()).or_insert_with(|| Arc::new(font.data()));
        }
        for names in fonts.families.values_mut() {
            names.retain(|name| !name.starts_with(NAME_PREFIX));
            names.extend(loaded.iter().map(|font| font.name.clone()));
        }
        ctx.set_fonts(fonts);
        ctx.request_repaint();
    }
}

/// Loads the best system font with `c`, unless that one is loaded already.
/// Settles for a pixel font only if there is nothing else.
fn find_font(c: char, loaded: &[SystemFont]) -> Option<SystemFont> {
    let mut pixelated = None;
    let mut pixelated_loaded = false;
    for candidate in candidates(c) {
        let name = font_name(&candidate.path, candidate.index);
        if let Some(font) = loaded.iter().find(|font| font.name == name) {
            if font.has(c) {
                if !font.pixelated {
                    return None;
                }
                pixelated_loaded = true;
            }
            continue;
        }
        match SystemFont::load(&candidate, c) {
            Some(font) if !font.pixelated => return Some(font.keep()),
            Some(font) if pixelated.is_none() => pixelated = Some(font),
            _ => {}
        }
    }
    pixelated.filter(|_| !pixelated_loaded).map(SystemFont::keep)
}

/// Lists the installed fonts with `c`, best first.
#[cfg(not(target_os = "windows"))]
fn candidates(c: char) -> Vec<Candidate> {
    let run = |program: &str, format: &str, pattern: &str| {
        std::process::Command::new(program)
            .args(["--format", format, pattern])
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .unwrap_or_default()
    };
    // egui can't draw colour glyphs; they would come out blank.
    let filter = format!("charset={:x}:color=false:outline=true", c as u32);
    let fonts = run(
        "fc-list",
        "%{slant}\t%{width}\t%{weight}\t%{index}\t%{family[0]}\t%{file}\n",
        &format!(":{filter}"),
    );
    let pattern = format!("sans-serif:{filter}:weight=80:slant=0");
    let favorite = run("fc-match", "%{index}\t%{file}", &pattern);
    rank_candidates(&fonts, &favorite)
}

/// Noto Sans covers the most scripts in one consistent style, so it goes ahead
/// of the user's default font, which often has just a few of the characters in
/// a title. `favorite` is fontconfig's choice and wins within a tier.
#[cfg(not(target_os = "windows"))]
fn family_tier(family: &str) -> usize {
    const FIRST: [&str; 4] =
        ["Noto Sans", "Noto Sans Symbols", "Noto Sans Symbols 2", "Noto Sans Math"];
    if let Some(tier) = FIRST.iter().position(|&name| name == family) {
        return tier;
    }
    let rest = if family.starts_with("Noto Sans CJK") {
        1
    } else if family.starts_with("Noto Sans Mono") {
        3
    } else if family.starts_with("Noto Sans ") {
        0
    } else if family.starts_with("Noto ") {
        2
    } else if family == "DejaVu Sans" {
        4
    } else {
        5
    };
    FIRST.len() + rest
}

#[cfg(not(target_os = "windows"))]
fn rank_candidates(fonts: &str, favorite: &str) -> Vec<Candidate> {
    // The upper bits select a named style of a variable font.
    let face_index = |index: &str| Some(index.parse::<u32>().ok()? & 0xFFFF);
    let favorite =
        favorite.split_once('\t').and_then(|(index, file)| Some((face_index(index)?, file)));
    let mut ranked: Vec<_> = fonts
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(6, '\t');
            // A variable font lists a range here, which includes the regular
            // style, so anything that isn't a number counts as a match.
            let mut distance = |regular: f32| {
                let value = fields.next()?.parse::<f32>().unwrap_or(regular);
                Some((value - regular).abs() as u32)
            };
            let style = (distance(0.0)?, distance(100.0)?, distance(80.0)?);
            let index = face_index(fields.next()?)?;
            let family = fields.next()?;
            let file = fields.next()?;
            let other = favorite != Some((index, file));
            Some((family_tier(family), other, style, family, file, index))
        })
        .collect();
    ranked.sort_unstable();
    let mut seen = HashSet::new();
    ranked
        .into_iter()
        .filter(|&(.., file, index)| seen.insert((file, index)))
        .map(|(tier, .., file, index)| Candidate { path: PathBuf::from(file), index, tier })
        .collect()
}

/// The fonts Windows ships for scripts and symbols the bundled fonts lack.
#[cfg(target_os = "windows")]
fn candidates(_c: char) -> Vec<Candidate> {
    const FONTS: &[(&str, u32)] = &[
        ("segoeui.ttf", 0),
        ("seguisym.ttf", 0),
        ("malgun.ttf", 0),
        ("msyh.ttc", 0),
        ("msjh.ttc", 0),
        ("LeelawUI.ttf", 0),
        ("Nirmala.ttc", 0),
        ("Nirmala.ttf", 0),
        ("ebrima.ttf", 0),
        ("gadugi.ttf", 0),
        ("mmrtext.ttf", 0),
        ("javatext.ttf", 0),
        ("himalaya.ttf", 0),
        ("monbaiti.ttf", 0),
        ("msyi.ttf", 0),
        ("phagspa.ttf", 0),
        ("taile.ttf", 0),
        ("ntailu.ttf", 0),
        ("mvboli.ttf", 0),
        ("sylfaen.ttf", 0),
        ("cambria.ttc", 1),
        ("simsunb.ttf", 0),
        ("seguihis.ttf", 0),
    ];
    let windir = std::env::var_os("WINDIR").unwrap_or_else(|| r"C:\Windows".into());
    let dir = PathBuf::from(windir).join("Fonts");
    FONTS.iter().map(|&(file, index)| Candidate { path: dir.join(file), index, tier: 0 }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(ctx: &egui::Context, text: &str) -> FullOutput {
        ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.label(text);
        })
    }

    #[test]
    fn bundled_fonts_cover_common_title_characters() {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        let _ = frame(&ctx, "");
        let fonts = ctx.fonts(|f| f.definitions().clone());
        for c in "Aé夜の🎵❤\u{FE0F}\u{E0067}\u{3164}\u{200B}\u{FEFF}".chars() {
            assert!(bundled_fonts_have(&fonts, c), "missing {c:?}");
        }
        for c in "한𝓣ไ".chars() {
            assert!(!bundled_fonts_have(&fonts, c), "unexpected {c:?}");
        }
    }

    #[test]
    fn sends_each_new_character_once() {
        let ctx = egui::Context::default();
        let (tx, rx) = channel();
        ctx.add_plugin(FontFallback { seen: HashSet::new(), tx, font_key: 0 });
        let _ = frame(&ctx, "Aé 한\u{E000}한 𝓣");
        assert_eq!(rx.try_recv().unwrap(), ['é', '한', '𝓣']);
        let _ = frame(&ctx, "𝓣 한");
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn tells_pixel_fonts_apart() {
        for asset in ["Go-Regular.ttf", "SourceHanSansJP-Regular.otf", "VavinCondensed-Regular.ttf"] {
            let bytes = crate::assets::asset_bytes(&format!("fonts/{asset}")).unwrap();
            assert!(!is_pixelated(&skrifa::FontRef::new(bytes).unwrap()), "{asset}");
        }
        let mut stairs = BlockyPen::default();
        stairs.line_to(1.0, 0.0);
        stairs.line_to(1.0, 1.0);
        assert!(!stairs.slanted);
        stairs.line_to(2.0, 2.0);
        assert!(stairs.slanted);
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn prefers_noto_and_regular_styles() {
        let fonts = "0\t100\t80\t0\tCozetteVector\t/f/cozette.otf\n\
                     0\t100\t80\t0\tMy Default\t/f/default.ttf\n\
                     0\t100\t80\t0\tDejaVu Sans\t/f/dejavu.ttf\n\
                     0\t100\t80\t4\tNoto Sans CJK HK\t/f/cjk.ttc\n\
                     0\t100\t80\t262145\tNoto Sans CJK KR\t/f/cjk.ttc\n\
                     100\t100\t80\t0\tNoto Sans\t/f/noto-italic.ttf\n\
                     0\t100\t200\t458752\tNoto Sans\t/f/noto.ttf\n\
                     0\t[62.5 100]\t[0 210]\t0\tNoto Sans\t/f/noto.ttf\n\
                     broken line\n";
        let ranked = rank_candidates(fonts, "262145\t/f/cjk.ttc");
        let order: Vec<_> =
            ranked.iter().map(|font| (font.path.to_str().unwrap(), font.index)).collect();
        assert_eq!(
            order,
            [
                ("/f/noto.ttf", 0),
                ("/f/noto-italic.ttf", 0),
                ("/f/cjk.ttc", 1),
                ("/f/cjk.ttc", 4),
                ("/f/dejavu.ttf", 0),
                ("/f/cozette.otf", 0),
                ("/f/default.ttf", 0),
            ]
        );
    }
}
