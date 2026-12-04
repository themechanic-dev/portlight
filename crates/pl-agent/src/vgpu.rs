//! The virtual graphics card's own limit, and a warning before screens outgrow it (19/11/2026, his idea:
//! "να ενημερώνει το χρήστη πως πρόκειται να γίνει crash στο VM επειδή οι οθόνες έχουν μεγάλη ανάλυση").
//!
//! QXL (Proxmox's SPICE display) keeps every screen in one shared "draw area" (surface 0): its driver
//! lays the screens side by side in one shadow surface, (sum of widths) × (tallest) × 4 bytes. The area is
//! 16 MiB unless the VM is given more display memory. Measured 19/11 on VM 301: 4 × 1024×768 (12.6 MB) and a
//! 2×2 of 1280×720 + 3 × 1024×768 (13.4 MB) work; 1920×1080 + 1280×720 + 1024×768 + 1600×900 (25.2 MB) froze
//! the compositor in the kernel (qxl_fence_wait) and the VM had to be powered off.
//!
//! The freeze happens the moment such a resolution is set, by the user in the settings or by a SPICE client:
//! nothing can be done after. So the agent tells the person at the screen in advance, once screens fill most
//! of the area, with the resolutions that are safe. Where Portlight itself sets resolutions (the remote
//! screens following the viewer's monitors, still to come), `safe_size` is the check before.

use std::fs::File;
use std::path::Path;

/// QXL's ROM starts "QXRO"; `surface0_area_size` (the draw area) is its 11th 32-bit field.
const QXL_ROM_MAGIC: &[u8; 4] = b"QXRO";
const SURFACE0_AREA_SIZE_AT: usize = 40;
const BYTES_PER_PIXEL: u64 = 4;
/// Screens filling this much of the area get the warning: from here a higher resolution or one more screen
/// usually does not fit.
pub const WARN_AT: f64 = 0.75;
/// What is called safe keeps this much of the area free: past the area the VM freezes, so the advice must
/// never sit at the edge (19/11, VM 301: 4 × 1360×768 is 99.6 % of 16 MiB; it was advised before this).
pub const SAFE_SHARE: f64 = 0.95;

/// The bytes of shared screen memory of the card behind `card` (/dev/dri/cardN), when it is a QXL card.
pub fn qxl_draw_area(card: &Path) -> Option<u64> {
    let name = card.file_name()?;
    let device = Path::new("/sys/class/drm").join(name).join("device");
    let driver = std::fs::read_link(device.join("driver")).ok()?;
    if driver.file_name()? != "qxl" {
        return None;
    }
    // BAR 2 is the ROM; root may map it.
    let rom = File::open(device.join("resource2")).ok()?;
    // SAFETY: a read-only map of the card's ROM, copied out at once.
    let map = unsafe { memmap2::MmapOptions::new().len(4096).map(&rom) }.ok()?;
    if &map[..4] != QXL_ROM_MAGIC {
        return None;
    }
    let size = u32::from_le_bytes(map[SURFACE0_AREA_SIZE_AT..SURFACE0_AREA_SIZE_AT + 4].try_into().ok()?);
    Some(u64::from(size))
}

/// What a set of screens (width, height) takes of QXL's draw area: side by side, the tallest's height.
pub fn need(sizes: &[(u32, u32)]) -> u64 {
    let width: u64 = sizes.iter().map(|(w, _)| u64::from(*w)).sum();
    let height = sizes.iter().map(|(_, h)| u64::from(*h)).max().unwrap_or(0);
    width * height * BYTES_PER_PIXEL
}

/// The largest of `modes` that `count` screens can all have and still leave a margin of `area` (SAFE_SHARE).
pub fn safe_size(count: usize, modes: &[(u32, u32)], area: u64) -> Option<(u32, u32)> {
    let room = (area as f64 * SAFE_SHARE) as u64;
    modes
        .iter()
        .copied()
        .filter(|&(w, h)| need(&vec![(w, h); count]) <= room)
        .max_by_key(|&(w, h)| (u64::from(w) * u64::from(h), w))
}

fn mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_048_576.0)
}

/// The warning for these screens, when there is one to give: (title, words). English, as everything the
/// apps show. Only for more than one screen: one screen too large for the card is refused by its driver.
pub fn warning(sizes: &[(u32, u32)], modes: &[(u32, u32)], area: u64) -> Option<(String, String)> {
    let used = need(sizes);
    if sizes.len() < 2 || area == 0 || (used as f64) < WARN_AT * area as f64 {
        return None;
    }
    let mut safe = Vec::new();
    for count in [sizes.len(), sizes.len() + 1] {
        match safe_size(count, modes, area) {
            Some((w, h)) => safe.push(format!("{count} screens up to {w}×{h} each")),
            None => safe.push(format!("not {count} screens")),
        }
    }
    let title = "Portlight: this VM's video memory is almost full".to_owned();
    let words = format!(
        "Its virtual graphics card (QXL) has {} for all screens together; these {} screens take {}. Going \
         beyond this freezes the VM the moment it is set: {}. For more, give the VM more display memory \
         (Proxmox: Hardware → Display → Memory).",
        mb(area),
        sizes.len(),
        mb(used),
        safe.join(", ")
    );
    Some((title, words))
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: u64 = 16 * 1_048_576; // read from VM 301's card, 19/11
    const MODES: [(u32, u32); 6] = [(2560, 1600), (1920, 1080), (1600, 900), (1280, 800), (1280, 720), (1024, 768)];

    #[test]
    fn the_layouts_measured_on_vm_301() {
        assert!(need(&[(1024, 768); 4]) <= AREA); // worked
        assert!(need(&[(1280, 720), (1024, 768), (1024, 768), (1024, 768)]) <= AREA); // worked
        assert!(need(&[(1920, 1080), (1280, 720), (1024, 768), (1600, 900)]) > AREA); // froze the VM
    }

    #[test]
    fn a_full_card_gets_a_warning_with_safe_sizes() {
        let (title, words) = warning(&[(1024, 768); 4], &MODES, AREA).unwrap();
        assert!(title.contains("almost full"));
        assert!(words.contains("16.0 MB") && words.contains("12.0 MB"), "{words}");
        // 4 × 1280×800 is 15.6 MB: it fits, but too near the edge (97.7 %); 4 × 1280×720 is 87.9 %.
        assert!(words.contains("4 screens up to 1280×720 each"), "{words}");
        assert!(words.contains("5 screens up to 1024×768 each"), "{words}"); // 15.0 MB, 93.8 %
    }

    #[test]
    fn room_to_spare_or_one_screen_no_warning() {
        assert!(warning(&[(1024, 768); 2], &MODES, AREA).is_none());
        assert!(warning(&[(1920, 1080)], &MODES, AREA).is_none());
        assert!(warning(&[(1024, 768); 4], &MODES, 64 * 1_048_576).is_none()); // a VM given 64 MB
    }

    #[test]
    fn the_safe_size_for_each_count() {
        assert_eq!(safe_size(2, &MODES, AREA), Some((1600, 900))); // 2 × 1920×1080 is 98.9 %: too near
        assert_eq!(safe_size(3, &MODES, AREA), Some((1280, 800))); // 3840×800×4 = 11.7 MB; 1600×900 is 16.5
        assert_eq!(safe_size(4, &[(1360, 768), (1024, 768)], AREA), Some((1024, 768))); // 1360×768: 99.6 %
        assert_eq!(safe_size(6, &MODES, AREA), None); // 6144×768×4 = 18 MB: none
    }
}
