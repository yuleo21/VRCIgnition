//! The application icon: the Keyway Hex mark from `assets/icon.svg`
//! (a solid hexagon with a vertical slot). The production
//! `assets/icon.ico` is embedded in the binary so the window, the
//! tray and the installer all show the same mark; build.rs also
//! compiles it into the exe as a Windows resource for the shell.

use eframe::egui;

/// The embedded `assets/icon.ico`: PNG entries for 16, 20, 24, 32,
/// 48, 64, 128 and 256 px. The 16 and 32 entries are their own
/// drawings (`assets/icon-16.svg`, `assets/icon-32.svg`); the rest
/// come from the master drawing (`assets/icon.svg`).
pub static ICON_ICO: &[u8] = include_bytes!("../assets/icon.ico");

/// The PNG bytes of the ICO entry that best serves `target` px: the
/// largest entry not bigger than the target, or the smallest bigger
/// one when every entry is bigger. Entries are PNG-compressed, as
/// written by the icon build. Returns None for a malformed ICO.
pub fn ico_entry(ico: &[u8], target: u32) -> Option<&[u8]> {
    if ico.len() < 6 || ico[0..2] != [0, 0] || ico[2..4] != [1, 0] {
        return None;
    }
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    let mut best_fit: Option<(u32, &[u8])> = None; // largest <= target
    let mut smallest: Option<(u32, &[u8])> = None; // smallest overall
    let mut largest: Option<(u32, &[u8])> = None;
    for i in 0..count {
        let at = 6 + i * 16;
        let entry = ico.get(at..at + 16)?;
        let size = match entry[0] {
            0 => 256,
            other => other as u32,
        };
        let len = u32::from_le_bytes(entry[8..12].try_into().ok()?) as usize;
        let offset = u32::from_le_bytes(entry[12..16].try_into().ok()?) as usize;
        let png = ico.get(offset..offset + len)?;
        if size <= target && best_fit.is_none_or(|(s, _)| size > s) {
            best_fit = Some((size, png));
        }
        if smallest.is_none_or(|(s, _)| size < s) {
            smallest = Some((size, png));
        }
        if largest.is_none_or(|(s, _)| size > s) {
            largest = Some((size, png));
        }
    }
    best_fit.or(smallest).or(largest).map(|(_, png)| png)
}

/// Decode one ICO entry's PNG to RGBA pixels.
fn decode_entry(target: u32) -> Option<(Vec<u8>, u32, u32)> {
    let png = ico_entry(ICON_ICO, target)?;
    let img = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .ok()?
        .into_rgba8();
    let (width, height) = img.dimensions();
    Some((img.into_raw(), width, height))
}

/// The window icon for the eframe viewport: the 256 px entry.
pub fn window_icon() -> Option<egui::IconData> {
    let (rgba, width, height) = decode_entry(256)?;
    Some(egui::IconData {
        rgba,
        width,
        height,
    })
}

/// The tray icon's pixels at the size the shell asks for: the ICO
/// entry best serving `target` px, decoded to RGBA.
#[cfg(windows)]
pub fn tray_icon_pixels(target: u32) -> Option<(Vec<u8>, u32, u32)> {
    decode_entry(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ico_entries_come_in_the_documented_sizes() {
        for (target, want) in [(16, 16), (20, 20), (24, 24), (32, 32), (256, 256)] {
            let (_, width, height) = decode_entry(target).expect("entry decodes");
            assert_eq!((width, height), (want, want), "target {target}");
        }
    }

    #[test]
    fn ico_entry_picks_the_largest_size_not_above_the_target() {
        // 40 px is served by the 32 entry, 100 px by the 64 entry,
        // and a target above the set by the 256 entry.
        for (target, want) in [(40, 32), (100, 64), (512, 256), (8, 16)] {
            let png = ico_entry(ICON_ICO, target).expect("an entry");
            let img = image::load_from_memory_with_format(png, image::ImageFormat::Png)
                .expect("entry is a PNG");
            assert_eq!(img.width(), want, "target {target}");
        }
    }

    #[test]
    fn window_icon_decodes_to_the_256_entry_with_the_mark_drawn() {
        let icon = window_icon().expect("window icon decodes");
        assert_eq!((icon.width, icon.height), (256, 256));
        // The hexagon is solid black: the centre column above the
        // slot is opaque, the slot is filled white, and the corner
        // outside the hexagon is transparent.
        let pixel = |x: u32, y: u32| {
            let i = ((y * icon.width + x) * 4) as usize;
            (
                icon.rgba[i],
                icon.rgba[i + 1],
                icon.rgba[i + 2],
                icon.rgba[i + 3],
            )
        };
        assert_eq!(pixel(128, 60), (0, 0, 0, 255));
        assert_eq!(pixel(128, 128), (255, 255, 255, 255));
        assert_eq!(pixel(0, 0).3, 0);
    }

    #[test]
    fn ico_entry_rejects_a_malformed_header() {
        assert!(ico_entry(&[], 32).is_none());
        assert!(ico_entry(&[1, 0, 1, 0, 1, 0], 32).is_none());
        assert!(ico_entry(&[0, 0, 2, 0, 1, 0], 32).is_none());
    }
}
