// SPDX-License-Identifier: GPL-3.0-or-later

//! macOS menu bar: the live speed readout next to the tray icon.
//!
//! The readout is the newest Clash `/traffic` sample drawn as two stacked lines.
//! Because a status item clips the second line, icon and text are composed into
//! one image, which also keeps the label on the icon's centre line. A stopped
//! proxy service dims the text so its zeroes do not read as live traffic.
//!
//! Cross-platform parity: see `docs/architecture.md` ("Tray surfaces").

use crate::application::{cached_proxy_service_posture, current_settings, file_sig};
use crate::capture::TrafficCapture;
use crate::tray::TRAY_ID;
use crate::AppState;
use block2::RcBlock;
use ice_config::TrayDisplayMode;
use ice_core::{CoreStatus, TimedTrafficSample};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSAttributedStringNSStringDrawing, NSColor, NSFont, NSFontAttributeName, NSFontWeightRegular,
    NSForegroundColorAttributeName, NSImage, NSLineBreakMode, NSMutableParagraphStyle,
    NSParagraphStyleAttributeName, NSStatusBarButton, NSTextAlignment,
};
use objc2_foundation::{NSAttributedString, NSDictionary, NSPoint, NSRect, NSSize, NSString};
use std::cell::RefCell;
use std::time::Duration;
use tauri::tray::TrayIcon;
use tauri::{AppHandle, Manager, Wry};

thread_local! {
    /// The icon Tauri installed in the status item, kept aside so the readout
    /// can compose from it and restore it when the text clears. AppKit objects
    /// stay on the main thread, where the readout is applied.
    static PLAIN_ICON: RefCell<Option<Retained<NSImage>>> = const { RefCell::new(None) };
}

/// `/traffic` ticks once a second; a faster poll re-reads, a slower one drops.
const READOUT_INTERVAL: Duration = Duration::from_secs(1);

/// Older than this the stream is gone and the last rate must not linger.
const READOUT_STALE_MS: u64 = 5_000;

/// Two lines measure 22pt: clears the 18pt icon, fits the menu bar.
const READOUT_FONT_SIZE: f64 = 9.0;

/// `readout_cell_width` measures this same list, in this order.
const RATE_UNITS: [&str; 4] = ["B/s", "K/s", "M/s", "G/s"];

/// Figure space (U+2007) is one tabular digit wide, so a short number keeps its
/// unit in column without a leading zero.
const FIGURE_SPACE: char = '\u{2007}';

/// Matches the spacing a status item leaves between its image and its title.
const ICON_TEXT_GAP: f64 = 3.0;

/// Keeps the tallest glyphs off the image bounds, where rounding could clip.
const READOUT_PADDING: f64 = 0.5;

/// Keep the item in step with `/traffic`, the display mode, and core status.
pub fn spawn_watchdog(app: AppHandle) {
    let workers = app.state::<AppState>().workers.clone();
    workers.spawn("tray-speed", move |cancel| {
        // Sole writer of the readout, so the cache needs no lock; it keeps an
        // unchanged item from hopping to the main thread every second.
        let mut applied: Option<(TrayDisplayMode, Option<String>, bool)> = None;
        let mut settings_cache: Option<(
            Option<(std::time::SystemTime, u64)>,
            ice_config::AppSettings,
        )> = None;
        loop {
            if !cancel.wait(READOUT_INTERVAL) {
                break;
            }
            let Some(state) = app.try_state::<AppState>() else {
                // Tauri drops managed state while the app tears down.
                break;
            };
            // Settings are read here rather than pushed: the tray menu
            // watchdog does the same, and a failed read keeps the previous item.
            let sig = file_sig(&state.paths.settings());
            if settings_cache
                .as_ref()
                .is_none_or(|(cached, _)| *cached != sig)
            {
                let Ok(settings) = current_settings(&state.paths) else {
                    continue;
                };
                settings_cache = Some((sig, settings));
            }
            let settings = &settings_cache.as_ref().expect("settings loaded").1;
            let mode = settings.tray_display_mode;
            // Dims with the *proxy service*, not the core process — the same
            // posture Home's power control and the tray switch report.
            let running = state.core_snapshot.load().state.status == CoreStatus::Running;
            let tun_active = state.capture.active_backend() == TrafficCapture::Tun;
            let service_on = cached_proxy_service_posture(state.inner(), Some(settings), running)
                .engaged(tun_active);
            let readout = match mode {
                // No text to draw: skip the traffic read entirely.
                TrayDisplayMode::Icon => None,
                _ => Some(readout_text(state.traffic.latest_timed(), now_ms())),
            };
            let next = (mode, readout, service_on);
            if applied.as_ref() == Some(&next) {
                continue;
            }
            let Some(tray) = app.tray_by_id(TRAY_ID) else {
                continue;
            };
            // A failed apply keeps `applied` as it is, so the next tick retries.
            if set_readout(&tray, next.0, next.1.clone(), next.2) {
                applied = Some(next);
            }
        }
    });
}

/// Both are dynamic, so the bitmap still follows dark mode and desktop tinting.
fn readout_color(service_on: bool) -> Retained<NSColor> {
    if service_on {
        NSColor::labelColor()
    } else {
        NSColor::secondaryLabelColor()
    }
}

/// `↓ down ↑ up` in the units the Home chart prints.
///
/// A missing sample (no stream, or before the first tick) or one older than
/// [`READOUT_STALE_MS`] reads as zero rather than clearing the text: the item
/// keeps its width while the service toggles, and a wedged stream must not
/// leave the last rate on screen.
fn readout_text(latest: Option<TimedTrafficSample>, now_ms: u64) -> String {
    let live = latest.filter(|sample| now_ms.saturating_sub(sample.t) <= READOUT_STALE_MS);
    let (down, up) = live.map_or((0, 0), |sample| (sample.down, sample.up));
    format!("↓ {}\n↑ {}", format_rate(down), format_rate(up))
}

/// 1024-based, like the Home chart: one decimal in four characters, padded with
/// [`FIGURE_SPACE`] so the item holds one width. The unit steps at `99.95`,
/// where one decimal would round to `100.0` and need a fifth character.
fn format_rate(bytes_per_sec: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = KIB * 1024;
    const GIB: u64 = MIB * 1024;
    let bytes = bytes_per_sec as f64;
    let (unit, scaled) = if bytes < 99.95 {
        (0, bytes)
    } else if bytes < 99.95 * KIB as f64 {
        (1, bytes / KIB as f64)
    } else if bytes < 99.95 * MIB as f64 {
        (2, bytes / MIB as f64)
    } else {
        (3, bytes / GIB as f64)
    };
    let number = format!("{scaled:.1}");
    let pad = FIGURE_SPACE
        .to_string()
        .repeat(4usize.saturating_sub(number.chars().count()));
    format!("{pad}{number} {}", RATE_UNITS[unit])
}

/// Unix milliseconds, the clock the traffic monitor stamps samples with.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since_epoch| since_epoch.as_millis() as u64)
        .unwrap_or(0)
}

/// `false` keeps the previous item and retries on the next tick.
fn set_readout(
    tray: &TrayIcon<Wry>,
    mode: TrayDisplayMode,
    readout: Option<String>,
    service_on: bool,
) -> bool {
    tray.with_inner_tray_icon(move |tray| {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let Some(status_item) = tray.ns_status_item() else {
            return false;
        };
        let Some(button) = status_item.button(mtm) else {
            return false;
        };
        let icon = plain_icon(&button);
        let (with_icon, text) = item_content(mode, readout);
        // The text lives in the image, so the title stays empty: it would be
        // drawn at the top of the item, and AppKit measures it into the item's
        // width.
        button.setAttributedTitle(&empty_title());
        match text {
            Some(readout) => {
                let icon = if with_icon { icon } else { None };
                let image = composed_image(icon, &readout, readout_color(service_on));
                button.setImage(Some(&image));
            }
            None => button.setImage(icon.as_deref()),
        }
        true
    })
    .unwrap_or(false)
}

/// An item with neither icon nor text is an unclickable sliver, so `Speed`
/// falls back to the icon when no text arrives at all.
fn item_content(mode: TrayDisplayMode, readout: Option<String>) -> (bool, Option<String>) {
    match mode {
        TrayDisplayMode::Icon => (true, None),
        TrayDisplayMode::IconAndSpeed => (true, readout),
        TrayDisplayMode::Speed => match readout {
            Some(readout) => (false, Some(readout)),
            None => (true, None),
        },
    }
}

/// `None` when the tray has no icon.
fn plain_icon(button: &NSStatusBarButton) -> Option<Retained<NSImage>> {
    PLAIN_ICON.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = button.image();
        }
        slot.clone()
    })
}

/// Clears a title a status item would draw above the image.
fn empty_title() -> Retained<NSAttributedString> {
    NSAttributedString::from_nsstring(&NSString::from_str(""))
}

/// Icon and the two lines share one centre line; the fixed cell
/// ([`readout_cell_width`]) keeps the width stable as the rate moves.
fn composed_image(
    icon: Option<Retained<NSImage>>,
    readout: &str,
    color: Retained<NSColor>,
) -> Retained<NSImage> {
    let text = attributed_readout(readout, color);
    let text_size = text.size();
    let cell_width = readout_cell_width();
    let icon_size = icon
        .as_deref()
        .map(NSImage::size)
        .unwrap_or(NSSize::new(0.0, 0.0));
    let text_x = if icon.is_some() {
        icon_size.width + ICON_TEXT_GAP
    } else {
        0.0
    };
    let width = text_x + cell_width;
    let height = text_size.height.max(icon_size.height) + 2.0 * READOUT_PADDING;
    let handler = RcBlock::new(move |_rect: NSRect| -> Bool {
        // Inside the image the y axis grows up from the bottom edge, and both
        // the icon and the text block are placed by their own height, so the
        // two share one centre line however tall the other measures.
        if let Some(icon) = icon.as_deref() {
            let rect = NSRect::new(
                NSPoint::new(0.0, (height - icon_size.height) / 2.0),
                icon_size,
            );
            icon.drawInRect(rect);
        }
        // Left-aligned in the cell so `↓` and `↑` share one column when the two
        // lines use different units; the extra width is right padding.
        text.drawInRect(NSRect::new(
            NSPoint::new(text_x, (height - text_size.height) / 2.0),
            NSSize::new(cell_width, text_size.height),
        ));
        Bool::YES
    });
    NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(width, height), false, &handler)
}

/// The unit letter is proportional, so the widest unit sets the cell width.
fn readout_cell_width() -> f64 {
    const ARROWS: [&str; 2] = ["↓", "↑"];
    ARROWS
        .iter()
        .flat_map(|arrow| {
            RATE_UNITS.iter().map(move |unit| {
                // The widest reading of every unit: two digits, one decimal, no
                // padding. A short number fills the same cell with figure spaces.
                attributed_readout(&format!("{arrow} 99.9 {unit}"), NSColor::labelColor())
                    .size()
                    .width
            })
        })
        .fold(0.0_f64, f64::max)
}

/// Tabular figures, so `11.1` is exactly as wide as `88.8` (the proportional
/// system font spans 41.86pt to 48.38pt for the same readings).
fn readout_font() -> Retained<NSFont> {
    // SAFETY: AppKit declares the weight as a constant `CGFloat`; reading it
    // neither mutates nor races with anything.
    let weight = unsafe { NSFontWeightRegular };
    NSFont::monospacedDigitSystemFontOfSize_weight(READOUT_FONT_SIZE, weight)
}

/// Left-aligned so the arrows stay in one column; AppKit stacks with the
/// font's own compact leading.
fn attributed_readout(readout: &str, color: Retained<NSColor>) -> Retained<NSAttributedString> {
    let paragraph = NSMutableParagraphStyle::new();
    paragraph.setAlignment(NSTextAlignment::Left);
    paragraph.setLineBreakMode(NSLineBreakMode::ByWordWrapping);
    let font = readout_font();
    let values: [&AnyObject; 3] = [&font, &paragraph, &color];
    // SAFETY: AppKit's attribute-name constants are `&'static` keys, valid for
    // as long as the dictionary that copies them.
    let keys = unsafe {
        [
            NSFontAttributeName,
            NSParagraphStyleAttributeName,
            NSForegroundColorAttributeName,
        ]
    };
    let attributes = NSDictionary::from_slices(&keys, &values);
    let text = NSString::from_str(readout);
    // SAFETY: each key is AppKit's attribute name, and each carries the value
    // AppKit documents it to take (an `NSFont`, an `NSParagraphStyle`, an
    // `NSColor`).
    unsafe { NSAttributedString::new_with_attributes(&text, &attributes) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tick(up: u64, down: u64, t: u64) -> TimedTrafficSample {
        TimedTrafficSample { up, down, t }
    }

    #[test]
    fn rates_step_up_a_unit_at_a_hundred() {
        // A number below ten keeps its cell with figure spaces, not zeroes.
        assert_eq!(format_rate(0), "\u{2007}0.0 B/s");
        assert_eq!(format_rate(3), "\u{2007}3.0 B/s");
        assert_eq!(format_rate(47), "47.0 B/s");
        assert_eq!(format_rate(99), "99.0 B/s");
        // Just over 100 B: a fraction of a KB, not three digits of bytes.
        assert_eq!(format_rate(100), "\u{2007}0.1 K/s");
        assert_eq!(format_rate(1023), "\u{2007}1.0 K/s");
        assert_eq!(format_rate(47 * 1024 + 204), "47.2 K/s");
        // The same step at 100 KB, and the same again at 100 MB.
        assert_eq!(format_rate(100 * 1024), "\u{2007}0.1 M/s");
        assert_eq!(format_rate(1024 * 1024), "\u{2007}1.0 M/s");
        assert_eq!(format_rate(3 * 1024 * 1024 / 2), "\u{2007}1.5 M/s");
        assert_eq!(format_rate(100 * 1024 * 1024), "\u{2007}0.1 G/s");
    }

    #[test]
    fn rates_step_up_before_rounding_to_a_fifth_character() {
        // 99.95 of a unit is where a tenth rounds to `100.0` — a digit more
        // than the readout keeps room for — so the step lands there.
        assert_eq!(format_rate(99), "99.0 B/s");
        assert_eq!(format_rate(100), "\u{2007}0.1 K/s");
        assert_eq!(format_rate(102_348), "99.9 K/s");
        assert_eq!(format_rate(102_349), "\u{2007}0.1 M/s");
        assert_eq!(format_rate(104_805_171), "99.9 M/s");
        assert_eq!(format_rate(104_805_172), "\u{2007}0.1 G/s");
    }

    #[test]
    fn rates_fill_one_number_cell_without_a_leading_zero() {
        let probes = [
            0,
            1,
            47,
            99,
            100,
            1_024,
            47 * 1_024,
            99 * 1_024,
            102_348,
            102_349,
            1024 * 1024,
            47 * 1024 * 1024,
            99 * 1024 * 1024,
            100 * 1024 * 1024,
            1024 * 1024 * 1024,
        ];
        for bytes in probes {
            let text = format_rate(bytes);
            let (cell, unit) = text
                .split_once(' ')
                .unwrap_or_else(|| panic!("{bytes}: {text} has no unit"));
            // One four-character cell whatever the reading: figure spaces stand
            // in for the digits a number below ten does not use.
            assert_eq!(cell.chars().count(), 4, "{bytes}: {cell:?}");
            assert!(
                cell.chars()
                    .all(|c| c == FIGURE_SPACE || c.is_ascii_digit() || c == '.'),
                "{bytes}: {cell:?}"
            );
            let number = cell.trim_start_matches(FIGURE_SPACE);
            let (whole, fraction) = number
                .split_once('.')
                .unwrap_or_else(|| panic!("{bytes}: {number} has no decimal"));
            // `0.5` and `47.2`, never `05.5` or `005.5`.
            assert!(
                (1..=2).contains(&whole.len()) && (whole.len() == 1 || !whole.starts_with('0')),
                "{bytes}: {number}"
            );
            assert_eq!(fraction.len(), 1, "{bytes}: {number}");
            assert!(RATE_UNITS.contains(&unit), "{bytes}: {unit}");
        }
    }

    #[test]
    fn rates_step_through_the_measured_units() {
        // `readout_cell_width` reserves room for exactly `RATE_UNITS`, and
        // `format_rate` prints exactly `RATE_UNITS`, in the same order: a unit
        // added to one list and not the other would let the item change width.
        let units: Vec<String> = [0, 100, 100 * 1024, 100 * 1024 * 1024]
            .into_iter()
            .map(|bytes| {
                format_rate(bytes)
                    .split(' ')
                    .nth(1)
                    .expect("rate text is `number unit`")
                    .to_string()
            })
            .collect();
        assert_eq!(units, RATE_UNITS);
    }

    #[test]
    fn readout_stacks_down_over_up() {
        assert_eq!(
            readout_text(Some(tick(1024, 2 * 1024 * 1024, 1_000)), 1_500),
            "↓ \u{2007}2.0 M/s\n↑ \u{2007}1.0 K/s"
        );
    }

    #[test]
    fn readout_has_no_gap_without_a_stream() {
        // A monitor without a stream or before its first tick (service stopped
        // or just started) reads zero: the item keeps the readout — and with it
        // its width — instead of dropping the text on every service toggle.
        assert_eq!(
            readout_text(None, 1_500),
            "↓ \u{2007}0.0 B/s\n↑ \u{2007}0.0 B/s".to_string()
        );
    }

    #[test]
    fn readout_zeroes_a_stale_sample() {
        let sample = tick(1024, 2 * 1024 * 1024, 1_000);
        // The last tick is still live at the threshold and reads zero one tick
        // later, instead of showing a rate the stream stopped updating.
        assert_eq!(
            readout_text(Some(sample), 1_000 + READOUT_STALE_MS),
            "↓ \u{2007}2.0 M/s\n↑ \u{2007}1.0 K/s"
        );
        assert_eq!(
            readout_text(Some(sample), 1_001 + READOUT_STALE_MS),
            "↓ \u{2007}0.0 B/s\n↑ \u{2007}0.0 B/s"
        );
    }

    #[test]
    fn display_modes_pick_the_parts_of_the_item() {
        let readout = "↓ \u{2007}2.0 M/s\n↑ \u{2007}1.0 K/s".to_string();
        // Icon + speed: both, whatever the stream does — a detached stream
        // reads zero (see `readout_has_no_gap_without_a_stream`) rather than
        // leaving the watchdog with no text to hand over.
        assert_eq!(
            item_content(TrayDisplayMode::IconAndSpeed, Some(readout.clone())),
            (true, Some(readout.clone()))
        );
        // Icon only: the readout is never drawn, so a detached stream and a
        // running one look the same.
        assert_eq!(
            item_content(TrayDisplayMode::Icon, Some(readout.clone())),
            (true, None)
        );
        // Speed only: the text without the icon, which is what keeps the item
        // clickable while no stream is attached; the icon is still the last
        // resort if a caller hands it no text at all.
        assert_eq!(
            item_content(TrayDisplayMode::Speed, Some(readout.clone())),
            (false, Some(readout))
        );
        assert_eq!(item_content(TrayDisplayMode::Speed, None), (true, None));
    }
}
