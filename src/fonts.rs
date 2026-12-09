//! System font loading for the GUI: candidates are parsed before
//! adoption, and an adopted font is the whole file mapped read-only
//! instead of copied into private memory.

use eframe::egui;

use crate::i18n;
use crate::logger::Logger;

#[cfg(test)]
mod test_fixture;

/// A system font candidate and its face index. Japanese candidates come
/// first; the Windows Japanese fonts ship as .ttc collections, so the index
/// is needed to select the face.
struct FontCandidate {
    path: &'static str,
    index: u32,
}

/// An adopted font: the whole file, memory-mapped read-only for the
/// process lifetime, and the face to use within it.
#[derive(Clone, Copy)]
struct FontSource {
    bytes: &'static [u8],
    index: u32,
    path: &'static str,
}

/// The fonts adopted for this process: the system font and the separate
/// monospace face when one was adopted. Resolved at most once, because
/// adopting a font leaks its mapping for the process lifetime (see
/// map_font_file): resolving again on every window recreation would
/// accumulate one mapping per font per recreation.
struct AdoptedFonts {
    system: FontSource,
    monospace: Option<FontSource>,
}

static ADOPTED_FONTS: std::sync::OnceLock<Option<AdoptedFonts>> = std::sync::OnceLock::new();

#[cfg(test)]
static FONT_RESOLUTIONS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn adopted_fonts(logger: Option<&Logger>) -> Option<&'static AdoptedFonts> {
    ADOPTED_FONTS
        .get_or_init(|| {
            #[cfg(test)]
            FONT_RESOLUTIONS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            resolve_adopted_fonts(logger)
        })
        .as_ref()
}

fn resolve_adopted_fonts(logger: Option<&Logger>) -> Option<AdoptedFonts> {
    let system = system_font_source_logged(logger)?;
    if let Some(logger) = logger {
        let index = system.index.to_string();
        let size = system.bytes.len().to_string();
        logger.push(i18n::tf(
            "log.font.loaded",
            &[("path", system.path), ("index", &index), ("size", &size)],
        ));
    }
    // A monospace candidate that is the system font itself needs no
    // second registration under another name.
    let monospace = monospace_font_source_logged(logger)
        .filter(|mono| mono.path != system.path || mono.index != system.index);
    Some(AdoptedFonts { system, monospace })
}

const JP_FONT_CANDIDATES: &[FontCandidate] = &[
    // Meiryo's kana fill the full em width and its strokes are heavier than
    // Yu Gothic's, so text stays legible at egui's small default sizes,
    // where Yu Gothic Medium renders thin and cramped (egui applies no hinting).
    FontCandidate {
        path: r"C:\Windows\Fonts\meiryo.ttc",
        index: 0,
    },
    // Keep the other Japanese fonts as fallbacks if Meiryo is unavailable.
    FontCandidate {
        path: r"C:\Windows\Fonts\YuGothM.ttc",
        index: 1,
    },
    FontCandidate {
        path: r"C:\Windows\Fonts\YuGothR.ttc",
        index: 1,
    },
    FontCandidate {
        path: r"C:\Windows\Fonts\YuGothM.ttc",
        index: 0,
    },
    FontCandidate {
        path: r"C:\Windows\Fonts\BIZ-UDGothicR.ttc",
        index: 0,
    },
    FontCandidate {
        path: r"C:\Windows\Fonts\msgothic.ttc",
        index: 0,
    },
    FontCandidate {
        path: "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        index: 0,
    },
    FontCandidate {
        path: "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        index: 0,
    },
    FontCandidate {
        path: "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
        index: 0,
    },
    FontCandidate {
        path: "/usr/share/fonts/truetype/fonts-japanese-gothic.ttf",
        index: 0,
    },
];

// Keep controls readable if no Japanese font is installed. Japanese glyph
// coverage still depends on one of the preferred candidates above.
const FALLBACK_FONT_CANDIDATES: &[FontCandidate] = &[
    FontCandidate {
        path: r"C:\Windows\Fonts\segoeui.ttf",
        index: 0,
    },
    FontCandidate {
        path: r"C:\Windows\Fonts\arial.ttf",
        index: 0,
    },
    FontCandidate {
        path: "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
        index: 0,
    },
    FontCandidate {
        path: "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        index: 0,
    },
    FontCandidate {
        path: "/usr/share/fonts/truetype/liberation2/LiberationSans-Regular.ttf",
        index: 0,
    },
];

// Monospace candidates for the log panel: a real monospace face comes
// first, so ASCII digits and letters line up. The system font stays in
// the Monospace family after it as the fallback for Japanese text.
const MONO_FONT_CANDIDATES: &[FontCandidate] = &[
    FontCandidate {
        path: r"C:\Windows\Fonts\consola.ttf",
        index: 0,
    },
    FontCandidate {
        path: r"C:\Windows\Fonts\msgothic.ttc",
        index: 0,
    },
    FontCandidate {
        path: "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
        index: 0,
    },
    FontCandidate {
        path: "/usr/share/fonts/truetype/liberation2/LiberationMono-Regular.ttf",
        index: 0,
    },
];

/// Whether font bytes pass ab_glyph's preflight parser at the given face
/// index. epaint 0.34.3 uses skrifa instead, so this reduces obviously bad
/// candidates but does not guarantee that epaint will accept the font; its
/// face construction can still fail when the registered font is first used.
fn jp_font_parses(bytes: &[u8], index: u32) -> bool {
    ab_glyph::FontRef::try_from_slice_and_index(bytes, index).is_ok()
}

/// Maps the first installed Japanese font candidate that parses. Tests use
/// this Japanese-only list to verify glyph coverage.
#[cfg(test)]
fn jp_font_source() -> Option<FontSource> {
    jp_font_source_logged(None)
}

fn jp_font_source_logged(logger: Option<&Logger>) -> Option<FontSource> {
    font_source_from_candidates(JP_FONT_CANDIDATES, logger)
}

fn system_font_source_logged(logger: Option<&Logger>) -> Option<FontSource> {
    jp_font_source_logged(logger)
        .or_else(|| font_source_from_candidates(FALLBACK_FONT_CANDIDATES, logger))
}

fn monospace_font_source_logged(logger: Option<&Logger>) -> Option<FontSource> {
    font_source_from_candidates(MONO_FONT_CANDIDATES, logger)
}

/// The Monospace family's font names, in order: the monospace face when
/// one was adopted, then the system font, which supplies the Japanese
/// glyphs the monospace face lacks.
fn monospace_family_names(has_monospace_font: bool) -> Vec<String> {
    if has_monospace_font {
        vec!["monospace_font".to_owned(), "system_font".to_owned()]
    } else {
        vec!["system_font".to_owned()]
    }
}

fn font_source_from_candidates(
    candidates: &[FontCandidate],
    logger: Option<&Logger>,
) -> Option<FontSource> {
    for candidate in candidates {
        let Ok(file) = std::fs::File::open(candidate.path) else {
            continue;
        };
        if let Some(bytes) = map_font_file(&file, candidate.index) {
            return Some(FontSource {
                bytes,
                index: candidate.index,
                path: candidate.path,
            });
        }
        if let Some(logger) = logger {
            logger.push(i18n::tf(
                "log.font.candidate_skipped",
                &[("path", candidate.path)],
            ));
        }
    }
    None
}

/// Maps a font file read-only and, if the requested face parses, keeps the
/// mapping for the process lifetime. A rejected file is unmapped again.
///
/// Mapping instead of reading matters for memory: file-backed read-only
/// pages are not private memory and are not charged to commit, and only
/// the pages the rasterizer touches are brought into the working set. A
/// collection is mapped whole and the face is selected by index, so no
/// per-face copy is needed either.
fn map_font_file(file: &std::fs::File, index: u32) -> Option<&'static [u8]> {
    // SAFETY: a mapping is only sound while nobody modifies the file in
    // place. The candidates are fixed, system-owned font files: Windows
    // refuses to truncate a file that has a mapped view, and system
    // updates replace font files instead of rewriting them.
    let mapping = unsafe { memmap2::Mmap::map(file) }.ok()?;
    if !jp_font_parses(&mapping, index) {
        return None;
    }
    let mapping: &'static memmap2::Mmap = Box::leak(Box::new(mapping));
    Some(&mapping[..])
}

fn system_font_definitions(logger: Option<&Logger>) -> Option<egui::FontDefinitions> {
    let adopted = adopted_fonts(logger)?;
    Some(font_definitions_from_sources(
        adopted.system,
        adopted.monospace,
    ))
}

#[cfg(test)]
fn font_definitions_from_source(source: FontSource) -> egui::FontDefinitions {
    font_definitions_from_sources(source, None)
}

fn font_definitions_from_sources(
    source: FontSource,
    monospace_source: Option<FontSource>,
) -> egui::FontDefinitions {
    // Borrowed static data: epaint's FontData clones share the mapping.
    let mut data = egui::FontData::from_static(source.bytes);
    data.index = source.index;
    let mut fonts = egui::FontDefinitions::empty();
    fonts
        .font_data
        .insert("system_font".to_owned(), data.into());
    fonts.families.insert(
        egui::FontFamily::Proportional,
        vec!["system_font".to_owned()],
    );
    if let Some(monospace_source) = monospace_source {
        let mut monospace_data = egui::FontData::from_static(monospace_source.bytes);
        monospace_data.index = monospace_source.index;
        fonts
            .font_data
            .insert("monospace_font".to_owned(), monospace_data.into());
    }
    fonts.families.insert(
        egui::FontFamily::Monospace,
        monospace_family_names(fonts.font_data.contains_key("monospace_font")),
    );
    fonts
}

pub(crate) fn setup_fonts(ctx: &egui::Context, logger: &Logger) {
    if let Some(fonts) = system_font_definitions(Some(logger)) {
        ctx.set_fonts(fonts);
    } else {
        logger.push(i18n::t("log.font.none").to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn font_data_borrows_the_mapping_and_keeps_the_face_index() {
        static BYTES: [u8; 5] = [0, 1, 2, 3, 4];
        let definitions = font_definitions_from_source(FontSource {
            bytes: &BYTES,
            index: 1,
            path: "unused",
        });
        let data = &definitions.font_data["system_font"];
        assert_eq!(data.index, 1);
        let cloned = egui::FontData::clone(data);
        assert!(matches!(&cloned.font, std::borrow::Cow::Borrowed(_)));
        assert_eq!(cloned.font.as_ptr(), BYTES.as_ptr());
    }

    #[test]
    fn system_font_definitions_register_only_one_font_for_both_families() {
        let Some(source) = system_font_source_logged(None) else {
            return;
        };
        let definitions = font_definitions_from_source(source);
        assert_eq!(definitions.font_data.len(), 1);
        assert!(definitions.font_data.contains_key("system_font"));
        assert_eq!(
            definitions.families.get(&egui::FontFamily::Proportional),
            Some(&vec!["system_font".to_owned()])
        );
        assert_eq!(
            definitions.families.get(&egui::FontFamily::Monospace),
            Some(&vec!["system_font".to_owned()])
        );
    }

    #[test]
    fn jp_font_candidates_start_with_meiryo() {
        let candidate = JP_FONT_CANDIDATES
            .first()
            .expect("the Japanese font candidate list is not empty");
        assert_eq!(candidate.path, r"C:\Windows\Fonts\meiryo.ttc");
        assert_eq!(candidate.index, 0);
    }

    #[test]
    fn mono_font_candidates_start_with_consolas_then_ms_gothic() {
        let first = MONO_FONT_CANDIDATES
            .first()
            .expect("the monospace font candidate list is not empty");
        assert_eq!(first.path, r"C:\Windows\Fonts\consola.ttf");
        assert_eq!(first.index, 0);
        let second = MONO_FONT_CANDIDATES
            .get(1)
            .expect("the monospace font candidate list has a second entry");
        assert_eq!(second.path, r"C:\Windows\Fonts\msgothic.ttc");
        assert_eq!(second.index, 0);
    }

    #[test]
    fn monospace_family_puts_the_monospace_font_first_and_keeps_the_system_font() {
        assert_eq!(
            monospace_family_names(true),
            vec!["monospace_font".to_owned(), "system_font".to_owned()]
        );
        assert_eq!(
            monospace_family_names(false),
            vec!["system_font".to_owned()]
        );
    }

    #[test]
    fn font_definitions_with_a_monospace_source_register_it_first_for_monospace_only() {
        static SYSTEM_BYTES: [u8; 5] = [0, 1, 2, 3, 4];
        static MONO_BYTES: [u8; 4] = [5, 6, 7, 8];
        let definitions = font_definitions_from_sources(
            FontSource {
                bytes: &SYSTEM_BYTES,
                index: 1,
                path: "system",
            },
            Some(FontSource {
                bytes: &MONO_BYTES,
                index: 0,
                path: "mono",
            }),
        );
        assert_eq!(definitions.font_data.len(), 2);
        assert_eq!(definitions.font_data["monospace_font"].index, 0);
        assert_eq!(
            definitions.families.get(&egui::FontFamily::Proportional),
            Some(&vec!["system_font".to_owned()])
        );
        assert_eq!(
            definitions.families.get(&egui::FontFamily::Monospace),
            Some(&vec!["monospace_font".to_owned(), "system_font".to_owned()])
        );
    }

    #[test]
    fn jp_font_face_parses_with_full_width_kana_advance() {
        // The metric assertions run against the embedded subset fixture
        // (test_fixture.rs), not a host font: legitimate Japanese fonts
        // disagree on the kana advance — a CI host measured 0.816 em for
        // its installed font — so asserting 1 em against whichever font
        // a machine happens to have makes the result host-dependent.
        // The fixture's kana advance is exactly 1 em by construction.
        let font = ab_glyph::FontRef::try_from_slice(test_fixture::JP_SUBSET_FONT)
            .expect("the fixture font must parse");
        use ab_glyph::Font as _;
        let upem = font.units_per_em().expect("font has units per em");
        assert!(upem > 0.0);
        let glyph = font.glyph_id('あ');
        assert_ne!(glyph.0, 0, "font has a glyph for あ");
        assert_ne!(
            font.glyph_id('A').0,
            0,
            "font has a glyph for Latin UI text"
        );
        let ratio = font.h_advance_unscaled(glyph) / upem;
        assert!(
            (0.9..=1.1).contains(&ratio),
            "full-width kana advance should be about 1 em, got ratio {ratio}"
        );
    }

    #[test]
    fn jp_font_source_has_japanese_glyphs_when_installed() {
        // Host-adoption smoke check, kept free of metric assertions:
        // when one of the candidate fonts is installed, the adopted
        // face must actually carry Japanese glyphs. Skips on machines
        // with none of the candidate fonts installed.
        let Some(source) = jp_font_source() else {
            return;
        };
        let font = ab_glyph::FontRef::try_from_slice_and_index(source.bytes, source.index)
            .expect("the chosen Japanese font must parse");
        use ab_glyph::Font as _;
        assert_ne!(font.glyph_id('あ').0, 0, "font has a glyph for あ");
        assert_ne!(
            font.glyph_id('A').0,
            0,
            "font has a glyph for Latin UI text"
        );
    }

    #[test]
    fn jp_font_parses_rejects_a_corrupt_buffer() {
        // The adoption check the production path runs: bytes
        // that are not a font at all must not parse, at any face
        // index, so a corrupt candidate file is skipped instead
        // of reaching epaint.
        let garbage: Vec<u8> = (0..256).map(|i| (i * 37 % 251) as u8).collect();
        assert!(!jp_font_parses(&garbage, 0));
        assert!(!jp_font_parses(&garbage, 1));
        assert!(!jp_font_parses(&[], 0));
        // And a real candidate, when one is installed here,
        // parses — the check must not reject everything.
        if let Some(source) = jp_font_source() {
            assert!(jp_font_parses(source.bytes, source.index));
        }
    }

    #[test]
    fn adopted_font_is_the_whole_file_mapped() {
        let Some(source) = system_font_source_logged(None) else {
            return;
        };
        let on_disk = std::fs::read(source.path).expect("the adopted font file is readable");
        assert!(
            source.bytes == on_disk.as_slice(),
            "the registered bytes must be the unmodified font file"
        );
    }

    #[test]
    fn repeated_font_setup_resolves_and_maps_only_once() {
        // Window recreation calls setup_fonts every time; the adopted
        // fonts must come from the one process-wide resolution, so the
        // mapping behind them is created at most once.
        let first = adopted_fonts(None).map(|adopted| adopted.system.bytes.as_ptr());
        let resolutions = FONT_RESOLUTIONS.load(std::sync::atomic::Ordering::SeqCst);
        assert!(resolutions <= 1, "fonts resolved {resolutions} times");
        for _ in 0..3 {
            let again = adopted_fonts(None).map(|adopted| adopted.system.bytes.as_ptr());
            assert_eq!(again, first, "later setups must reuse the same mapping");
        }
        assert_eq!(
            FONT_RESOLUTIONS.load(std::sync::atomic::Ordering::SeqCst),
            resolutions,
            "later setups must not resolve the fonts again"
        );
    }

    #[test]
    fn font_candidates_that_do_not_parse_are_skipped() {
        let dir = std::env::temp_dir().join(format!("vrc-ignition-font-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create the temp folder");
        let garbage = dir.join("garbage.ttc");
        let empty = dir.join("empty.ttf");
        let invalid_font: Vec<u8> = (0..256).map(|i| (i * 37 % 251) as u8).collect();
        std::fs::write(&garbage, invalid_font).expect("write garbage");
        std::fs::write(&empty, b"").expect("write empty file");
        let leak = |path: &Path| -> &'static str {
            Box::leak(path.to_string_lossy().into_owned().into_boxed_str())
        };
        let candidates = [
            FontCandidate {
                path: leak(&dir.join("missing.ttf")),
                index: 0,
            },
            FontCandidate {
                path: leak(&garbage),
                index: 0,
            },
            FontCandidate {
                path: leak(&empty),
                index: 0,
            },
        ];
        assert!(font_source_from_candidates(&candidates, None).is_none());
        // Rejected files are unmapped, so they can be removed (Windows
        // would otherwise refuse).
        std::fs::remove_dir_all(&dir).expect("remove the temp folder");
    }

    #[test]
    fn jp_font_layout_gives_full_width_rows() {
        // Lays out five full-width kana through egui's own text layout and
        // checks the row comes out at about five em wide. Uses the fixture
        // font, whose kana advance is exactly 1 em, so the expected width
        // does not depend on the host's installed Japanese fonts.
        let definitions = font_definitions_from_source(FontSource {
            bytes: test_fixture::JP_SUBSET_FONT,
            index: 0,
            path: "test fixture",
        });
        let mut fonts = egui::epaint::text::Fonts::new(
            egui::epaint::text::TextOptions {
                max_texture_side: 1024,
                ..Default::default()
            },
            definitions,
        );
        let font_id = egui::FontId::proportional(14.0);
        assert!(fonts.has_glyphs(&font_id, "あ"));
        let galley = fonts.with_pixels_per_point(1.0).layout(
            "あああああ".to_owned(),
            font_id,
            egui::Color32::WHITE,
            1_000.0,
        );
        let width = galley.size().x;
        assert!(
            (60.0..=80.0).contains(&width),
            "five kana at 14 px should lay out near 70 px wide, got {width}"
        );
    }
}
