//! Shared macOS AppKit geometry and Droppy-grade OLED / Dynamic Glass drawing helpers.

use objc2::AnyThread;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSBezierPath, NSColor, NSCompositingOperation, NSGradient, NSGradientDrawingOptions,
    NSGraphicsContext, NSLineCapStyle,
};
use objc2_foundation::{NSPoint, NSRect, NSSize};

use crate::tokens;

/// Construct an `NSRect` with non-negative dimensions.
pub fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(
        NSPoint::new(x, y),
        NSSize::new(width.max(0.0), height.max(0.0)),
    )
}

/// Shrink a rectangle symmetrically on all sides.
pub fn inset(bounds: NSRect, amount: f64) -> NSRect {
    rect(
        bounds.origin.x + amount,
        bounds.origin.y + amount,
        bounds.size.width - 2.0 * amount,
        bounds.size.height - 2.0 * amount,
    )
}

/// Create an sRGB `NSColor` from a 24-bit hex literal and alpha.
pub fn color(rgb: u32, alpha: f64) -> Retained<NSColor> {
    let channel = |shift: u32| f64::from((rgb >> shift) & 0xff) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(
        channel(16),
        channel(8),
        channel(0),
        alpha.clamp(0.0, 1.0),
    )
}

/// Build a rounded rectangle path with radius safely clamped to half the shorter edge.
pub fn rounded_path(frame: NSRect, radius: f64) -> Retained<NSBezierPath> {
    let clamped = radius
        .max(0.0)
        .min(frame.size.width / 2.0)
        .min(frame.size.height / 2.0);
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(frame, clamped, clamped)
}

/// Fill a rounded rectangle if it has positive area.
pub fn fill_rounded(frame: NSRect, radius: f64, rgb: u32, alpha: f64) {
    if frame.size.width <= 0.0 || frame.size.height <= 0.0 {
        return;
    }
    color(rgb, alpha).setFill();
    rounded_path(frame, radius).fill();
}

/// Stroke an inset 1pt-aligned rounded rectangle border.
pub fn stroke_rounded(frame: NSRect, radius: f64, rgb: u32, alpha: f64, line_width: f64) {
    let target = inset(frame, line_width / 2.0);
    if target.size.width <= 0.0 || target.size.height <= 0.0 {
        return;
    }
    let path = rounded_path(target, (radius - line_width / 2.0).max(0.0));
    path.setLineWidth(line_width);
    color(rgb, alpha).setStroke();
    path.stroke();
}

/// Fill a rounded rectangle with a subtle vertical `NSGradient` (top-to-bottom in flipped coords).
pub fn fill_vertical_gradient(
    frame: NSRect,
    radius: f64,
    top_rgb: u32,
    top_alpha: f64,
    bottom_rgb: u32,
    bottom_alpha: f64,
) {
    if frame.size.width <= 0.0 || frame.size.height <= 0.0 {
        return;
    }
    let start = color(top_rgb, top_alpha);
    let end = color(bottom_rgb, bottom_alpha);
    if let Some(gradient) =
        NSGradient::initWithStartingColor_endingColor(NSGradient::alloc(), &start, &end)
    {
        NSGraphicsContext::saveGraphicsState_class();
        rounded_path(frame, radius).addClip();
        gradient.drawFromPoint_toPoint_options(
            NSPoint::new(frame.origin.x, frame.origin.y),
            NSPoint::new(frame.origin.x, frame.origin.y + frame.size.height),
            NSGradientDrawingOptions::empty(),
        );
        NSGraphicsContext::restoreGraphicsState_class();
    } else {
        fill_rounded(frame, radius, top_rgb, top_alpha);
    }
}

/// Draw a subtle 1pt top-edge specular highlight inside a rounded card or pill.
pub fn draw_specular_top_glint(bounds: NSRect, radius: f64, alpha: f64) {
    let margin = (radius * 0.72).clamp(8.0, (bounds.size.width * 0.25).max(8.0));
    let width = bounds.size.width - 2.0 * margin;
    if width <= 4.0 || bounds.size.height <= 4.0 {
        return;
    }
    let line = rect(bounds.origin.x + margin, bounds.origin.y + 0.5, width, 1.0);
    fill_rounded(line, 0.5, tokens::BORDER_RGB, alpha);
}

/// Paint a calm Droppy glass card: deep charcoal top fading gently toward translucent lower glass
/// so behind-window Liquid Glass refraction breathes through while preserving crisp legibility.
pub fn draw_glass_card(bounds: NSRect, radius: f64, bg_rgb: u32, alpha: f64) {
    if bounds.size.width <= 1.0 || bounds.size.height <= 1.0 {
        return;
    }
    let bottom_alpha = (alpha * 0.58).clamp(0.0, 1.0);
    fill_vertical_gradient(bounds, radius, bg_rgb, alpha, bg_rgb, bottom_alpha);
    fill_vertical_gradient(
        rect(
            bounds.origin.x,
            bounds.origin.y,
            bounds.size.width,
            (bounds.size.height * 0.28).min(36.0),
        ),
        radius,
        tokens::BORDER_RGB,
        0.032,
        tokens::BORDER_RGB,
        0.0,
    );
    stroke_rounded(
        bounds,
        radius,
        tokens::BORDER_RGB,
        tokens::BORDER_HAIRLINE_ALPHA,
        1.0,
    );
    draw_specular_top_glint(bounds, radius, tokens::BORDER_SPECULAR_TOP_ALPHA);
}

/// Paint a Droppy card surface.
pub fn draw_card(bounds: NSRect, radius: f64, bg_rgb: u32, _accent: Option<u32>) {
    draw_glass_card(bounds, radius, bg_rgb, tokens::CARD_GLASS_ALPHA);
}

/// Paint a calm borderless inner well or row tile inside a card.
pub fn draw_well(bounds: NSRect, radius: f64) {
    if bounds.size.width <= 1.0 || bounds.size.height <= 1.0 {
        return;
    }
    fill_rounded(bounds, radius, tokens::WELL_RGB, tokens::WELL_FILL_ALPHA);
    stroke_rounded(
        bounds,
        radius,
        tokens::BORDER_RGB,
        tokens::WELL_BORDER_ALPHA,
        1.0,
    );
}

/// Paint a Droppy borderless dark secondary pill or circular icon button.
pub fn draw_dark_pill(bounds: NSRect, rgb: u32, alpha: f64) {
    if bounds.size.width <= 2.0 || bounds.size.height <= 2.0 {
        return;
    }
    let radius = bounds.size.height / 2.0;
    fill_rounded(bounds, radius, rgb, alpha);
}

/// Paint a Droppy tinted primary capsule button (warm amber Pomodoro, cobalt blue, or mint).
pub fn draw_tinted_capsule(bounds: NSRect, bg_rgb: u32, pressed_rgb: u32, pressed: bool) {
    if bounds.size.width <= 2.0 || bounds.size.height <= 2.0 {
        return;
    }
    let radius = bounds.size.height / 2.0;
    let fill = if pressed { pressed_rgb } else { bg_rgb };
    fill_rounded(bounds, radius, fill, 0.98);
    draw_specular_top_glint(bounds, radius, if pressed { 0.08 } else { 0.16 });
}

/// Paint a frosted silver-white primary capsule button.
pub fn draw_primary_capsule(bounds: NSRect, pressed: bool) {
    if bounds.size.width <= 2.0 || bounds.size.height <= 2.0 {
        return;
    }
    let radius = bounds.size.height / 2.0;
    let (top, bottom) = if pressed {
        (
            tokens::ACTION_PRIMARY_PRESSED_TOP,
            tokens::ACTION_PRIMARY_PRESSED_BOTTOM,
        )
    } else {
        (tokens::ACTION_PRIMARY_TOP, tokens::ACTION_PRIMARY_BOTTOM)
    };
    fill_vertical_gradient(bounds, radius, top, 1.0, bottom, 1.0);
    stroke_rounded(bounds, radius, tokens::BORDER_RGB, 0.45, 1.0);
}

/// Paint a translucent frosted glass capsule button or pill chip.
pub fn draw_glass_capsule(bounds: NSRect, fill_alpha: f64, border_alpha: f64) {
    if bounds.size.width <= 2.0 || bounds.size.height <= 2.0 {
        return;
    }
    let radius = bounds.size.height / 2.0;
    fill_rounded(bounds, radius, tokens::ACTION_SECONDARY_RGB, fill_alpha);
    if border_alpha > 0.0 {
        stroke_rounded(bounds, radius, tokens::BORDER_RGB, border_alpha, 1.0);
    }
}

/// Paint a single circular progress ring starting at 12 o'clock sweeping clockwise.
pub fn draw_circular_progress(bounds: NSRect, fraction: f64, line_width: f64, accent_rgb: u32) {
    let side = bounds.size.width.min(bounds.size.height);
    if side <= line_width * 2.0 + 4.0 {
        return;
    }
    let center = NSPoint::new(
        bounds.origin.x + bounds.size.width / 2.0,
        bounds.origin.y + bounds.size.height / 2.0,
    );
    let radius = (side - line_width) / 2.0;

    let track = NSBezierPath::bezierPath();
    track.appendBezierPathWithArcWithCenter_radius_startAngle_endAngle_clockwise(
        center, radius, 0.0, 360.0, false,
    );
    track.setLineWidth(line_width);
    color(accent_rgb, 0.18).setStroke();
    track.stroke();

    let clamped = fraction.clamp(0.0, 1.0);
    if clamped > 0.001 {
        let start_deg = -90.0;
        let end_deg = start_deg + 360.0 * clamped;
        let arc = NSBezierPath::bezierPath();
        arc.appendBezierPathWithArcWithCenter_radius_startAngle_endAngle_clockwise(
            center, radius, start_deg, end_deg, false,
        );
        arc.setLineWidth(line_width);
        arc.setLineCapStyle(NSLineCapStyle::Round);
        color(accent_rgb, 0.98).setStroke();
        arc.stroke();
    }
}

/// Paint Droppy's signature Concentric Dual Progress Rings (outer primary quota + optional inner
/// secondary quota + centered dark squircle badge backing for the provider logo).
pub fn draw_concentric_rings(
    bounds: NSRect,
    outer_fraction: Option<f64>,
    inner_fraction: Option<f64>,
    accent_rgb: u32,
) {
    let side = bounds.size.width.min(bounds.size.height);
    if side < 36.0 {
        return;
    }
    let center = NSPoint::new(
        bounds.origin.x + bounds.size.width / 2.0,
        bounds.origin.y + bounds.size.height / 2.0,
    );
    let outer_w = (side * 0.072).clamp(4.5, 6.2);
    let outer_r = (side - outer_w) / 2.0;

    // Outer brand-tinted dark track.
    let outer_track = NSBezierPath::bezierPath();
    outer_track.appendBezierPathWithArcWithCenter_radius_startAngle_endAngle_clockwise(
        center, outer_r, 0.0, 360.0, false,
    );
    outer_track.setLineWidth(outer_w);
    color(accent_rgb, 0.22).setStroke();
    outer_track.stroke();

    if let Some(fraction) = outer_fraction.map(|f| f.clamp(0.0, 1.0))
        && fraction > 0.001
    {
        let arc = NSBezierPath::bezierPath();
        arc.appendBezierPathWithArcWithCenter_radius_startAngle_endAngle_clockwise(
            center,
            outer_r,
            -90.0,
            -90.0 + 360.0 * fraction,
            false,
        );
        arc.setLineWidth(outer_w);
        arc.setLineCapStyle(NSLineCapStyle::Round);
        color(accent_rgb, 0.98).setStroke();
        arc.stroke();
    }

    // Inner ring (shown whenever a secondary metric exists, or subtle inner track if dual).
    if let Some(inner_val) = inner_fraction {
        let inner_w = (outer_w * 0.84).max(3.8);
        let ring_gap = (side * 0.045).clamp(3.0, 4.5);
        let inner_r = outer_r - (outer_w + inner_w) / 2.0 - ring_gap;
        if inner_r > 14.0 {
            let inner_track = NSBezierPath::bezierPath();
            inner_track.appendBezierPathWithArcWithCenter_radius_startAngle_endAngle_clockwise(
                center, inner_r, 0.0, 360.0, false,
            );
            inner_track.setLineWidth(inner_w);
            color(accent_rgb, 0.14).setStroke();
            inner_track.stroke();

            let clamped = inner_val.clamp(0.0, 1.0);
            if clamped > 0.001 {
                let arc = NSBezierPath::bezierPath();
                arc.appendBezierPathWithArcWithCenter_radius_startAngle_endAngle_clockwise(
                    center,
                    inner_r,
                    -90.0,
                    -90.0 + 360.0 * clamped,
                    false,
                );
                arc.setLineWidth(inner_w);
                arc.setLineCapStyle(NSLineCapStyle::Round);
                color(accent_rgb, 0.72).setStroke();
                arc.stroke();
            }
        }
    }

    // Centered dark squircle backing behind the provider icon.
    let badge = (side * 0.34).clamp(22.0, 32.0);
    let badge_rect = rect(center.x - badge / 2.0, center.y - badge / 2.0, badge, badge);
    fill_rounded(badge_rect, badge * 0.26, 0x131419, 0.96);
    stroke_rounded(badge_rect, badge * 0.26, tokens::BORDER_RGB, 0.08, 1.0);
}

/// Paint Droppy's signature System Stats Dot-Matrix LED Histogram (`rows` × `columns.len()`).
/// Each value in `columns` is in `0.0..=1.0`; the rightmost active column tips white.
pub fn draw_dot_matrix_bars(bounds: NSRect, columns: &[f64], rows: usize, accent_rgb: u32) {
    if columns.is_empty() || rows == 0 || bounds.size.width < 12.0 || bounds.size.height < 12.0 {
        return;
    }
    let cols = columns.len();
    let gap_x = 2.5;
    let gap_y = 2.5;
    let cell_w = ((bounds.size.width - gap_x * (cols.saturating_sub(1)) as f64) / cols as f64)
        .clamp(2.0, 8.0);
    let cell_h = ((bounds.size.height - gap_y * (rows.saturating_sub(1)) as f64) / rows as f64)
        .clamp(3.0, 11.0);
    let total_w = cell_w * cols as f64 + gap_x * (cols.saturating_sub(1)) as f64;
    let start_x = bounds.origin.x + (bounds.size.width - total_w) / 2.0;
    let radius = (cell_w * 0.42).min(2.2);

    for (col_idx, &value) in columns.iter().enumerate() {
        let lit = (value.clamp(0.0, 1.0) * rows as f64).round() as usize;
        let is_live = col_idx + 1 == cols;
        let x = start_x + col_idx as f64 * (cell_w + gap_x);
        for row_idx in 0..rows {
            // Row 0 is bottom in visual histogram; flipped coordinates place bottom at largest Y.
            let y = bounds.origin.y + (rows - 1 - row_idx) as f64 * (cell_h + gap_y);
            let cell = rect(x, y, cell_w, cell_h);
            if row_idx < lit {
                let (rgb, alpha) = if is_live {
                    (tokens::INK_PRIMARY, 0.96)
                } else {
                    (accent_rgb, 0.92)
                };
                fill_rounded(cell, radius, rgb, alpha);
            } else {
                fill_rounded(cell, radius, tokens::BORDER_RGB, 0.075);
            }
        }
    }
}

/// Paint Droppy's horizontal Segmented Pill LED Bar (as used on the RAM card).
pub fn draw_segmented_led_bar(bounds: NSRect, fraction: f64, segments: usize, accent_rgb: u32) {
    if segments == 0 || bounds.size.width < 12.0 || bounds.size.height < 4.0 {
        return;
    }
    let gap = 2.5;
    let seg_w = ((bounds.size.width - gap * (segments.saturating_sub(1)) as f64) / segments as f64)
        .max(2.0);
    let lit = (fraction.clamp(0.0, 1.0) * segments as f64).round() as usize;
    let radius = (seg_w * 0.42).min(bounds.size.height * 0.45);
    for idx in 0..segments {
        let x = bounds.origin.x + idx as f64 * (seg_w + gap);
        let seg = rect(x, bounds.origin.y, seg_w, bounds.size.height);
        if idx < lit {
            fill_rounded(seg, radius, accent_rgb, 0.96);
        } else {
            fill_rounded(seg, radius, tokens::BORDER_RGB, 0.08);
        }
    }
}

/// Paint a quota burn-rate Pace Bar showing consumed fraction filled in `accent_rgb`
/// with a crisp bright vertical tick marker at `elapsed_fraction` of the reset window.
pub fn draw_pace_bar(bounds: NSRect, used_fraction: f64, elapsed_fraction: f64, accent_rgb: u32) {
    if bounds.size.width < 16.0 || bounds.size.height < 4.0 {
        return;
    }
    let bar_h = (bounds.size.height - 4.0).clamp(4.0, 8.0);
    let bar_y = bounds.origin.y + (bounds.size.height - bar_h) / 2.0;
    let track = rect(bounds.origin.x, bar_y, bounds.size.width, bar_h);
    let radius = bar_h / 2.0;
    fill_rounded(track, radius, tokens::BORDER_RGB, 0.12);

    let used = used_fraction.clamp(0.0, 1.0);
    if used > 0.005 {
        let fill_w = (bounds.size.width * used).max(bar_h.min(bounds.size.width));
        fill_rounded(
            rect(bounds.origin.x, bar_y, fill_w, bar_h),
            radius,
            accent_rgb,
            0.94,
        );
    }

    let elapsed = elapsed_fraction.clamp(0.0, 1.0);
    let marker_w = 2.0;
    let marker_x = (bounds.origin.x + bounds.size.width * elapsed - marker_w / 2.0).clamp(
        bounds.origin.x,
        bounds.origin.x + bounds.size.width - marker_w,
    );
    fill_rounded(
        rect(marker_x, bounds.origin.y, marker_w, bounds.size.height),
        1.0,
        tokens::INK_PRIMARY,
        0.95,
    );
}

/// Paint Droppy's interactive Pomodoro Time Tape dial with minute labels (`10 15 20 25 30 35 40`),
/// symmetric quadratic edge fade, taller 5-minute major ticks, crisp white center needle,
/// and upward indicator triangle underneath.
pub fn draw_time_tape_dial(
    bounds: NSRect,
    active_minutes: f64,
    min_minutes: f64,
    max_minutes: f64,
    progress_fraction: f64,
    accent_rgb: u32,
    show_labels: bool,
) {
    if bounds.size.width < 60.0 || bounds.size.height < 24.0 {
        return;
    }
    let center_x = bounds.origin.x + bounds.size.width / 2.0;
    let label_band = if show_labels && bounds.size.height >= 42.0 {
        15.0
    } else {
        0.0
    };
    let tick_top = bounds.origin.y + label_band + 2.0;
    let major_h = (bounds.size.height - label_band - 12.0).clamp(11.0, 22.0);
    let minor_h = (major_h * 0.70).max(8.0);
    let spacing = 7.5;
    let half_ticks = ((bounds.size.width / 2.0 - 8.0) / spacing).floor() as i32;
    let half_ticks = half_ticks.clamp(4, 24);
    let total_ticks = half_ticks * 2 + 1;
    let lit_cutoff = (progress_fraction.clamp(0.0, 1.0) * f64::from(total_ticks)).round() as i32;
    let rounded_center = active_minutes.round() as i32;

    if label_band > 0.0 {
        use objc2::runtime::{AnyClass, AnyObject};
        use objc2_app_kit::{NSFont, NSFontWeightBold, NSFontWeightMedium};
        use objc2_foundation::NSString;
        // SAFETY: AppKit font weights are process-lifetime constants.
        let (bold, medium) = unsafe { (NSFontWeightBold, NSFontWeightMedium) };
        let font_key = NSString::from_str("NSFont");
        let fg_key = NSString::from_str("NSColor");
        let dict_cls = AnyClass::get(c"NSMutableDictionary");
        let min_i = min_minutes.ceil() as i32;
        let max_i = max_minutes.floor() as i32;
        let snapped_frac = active_minutes - active_minutes.round();
        for offset in -half_ticks..=half_ticks {
            let minute = rounded_center + offset;
            if minute < min_i || minute > max_i || minute % 5 != 0 {
                continue;
            }
            let x = center_x + (f64::from(offset) - snapped_frac) * spacing;
            if x < bounds.origin.x + 12.0 || x > bounds.origin.x + bounds.size.width - 12.0 {
                continue;
            }
            let dist = ((x - center_x).abs() / (bounds.size.width / 2.0)).clamp(0.0, 1.0);
            let fade = (1.0 - dist * dist * 0.85).clamp(0.15, 0.96);
            let is_center = offset == 0;
            let text_str = NSString::from_str(&minute.to_string());
            let font = NSFont::monospacedDigitSystemFontOfSize_weight(
                if is_center { 10.5 } else { 9.5 },
                if is_center { bold } else { medium },
            );
            let fg = color(
                if is_center {
                    tokens::INK_PRIMARY
                } else {
                    accent_rgb
                },
                if is_center { 0.98 } else { fade },
            );
            let Some(dict_cls) = dict_cls else {
                continue;
            };
            // SAFETY: Cocoa dictionary & string drawing with validated NSFont and NSColor attributes.
            unsafe {
                let attrs: *mut AnyObject = objc2::msg_send![dict_cls, dictionary];
                if attrs.is_null() {
                    continue;
                }
                let _: () = objc2::msg_send![attrs, setObject: &*font, forKey: &*font_key];
                let _: () = objc2::msg_send![attrs, setObject: &*fg, forKey: &*fg_key];
                let size: NSSize = objc2::msg_send![&*text_str, sizeWithAttributes: attrs];
                let pt = NSPoint::new(
                    x - size.width / 2.0,
                    bounds.origin.y + (label_band - size.height) / 2.0,
                );
                let _: () = objc2::msg_send![&*text_str, drawAtPoint: pt, withAttributes: attrs];
            }
        }
    }

    let snapped_frac = active_minutes - active_minutes.round();
    for offset in -half_ticks..=half_ticks {
        let idx = offset + half_ticks;
        let x = center_x + (f64::from(offset) - snapped_frac) * spacing;
        if x < bounds.origin.x + 2.0 || x > bounds.origin.x + bounds.size.width - 2.0 {
            continue;
        }
        let minute = rounded_center + offset;
        let dist = ((x - center_x).abs() / (bounds.size.width / 2.0)).clamp(0.0, 1.0);
        let fade = (1.0 - dist * dist * 0.80).clamp(0.18, 1.0);
        let is_center = offset == 0;
        let is_major = minute % 5 == 0;
        let in_range = minute >= min_minutes.ceil() as i32 && minute <= max_minutes.floor() as i32;
        let tick_w = if is_center { 2.4 } else { 1.8 };
        let h = if is_center || is_major {
            major_h
        } else {
            minor_h
        };
        let y = tick_top + (major_h - h) / 2.0;
        let (rgb, alpha) = if is_center {
            (tokens::INK_PRIMARY, 0.98)
        } else if !in_range && show_labels {
            (accent_rgb, 0.12 * fade)
        } else if progress_fraction > 0.001 && idx < lit_cutoff {
            (accent_rgb, 0.96 * fade)
        } else if show_labels && offset < 0 {
            (accent_rgb, if is_major { 0.90 } else { 0.78 } * fade)
        } else if show_labels && offset > 0 {
            (accent_rgb, if is_major { 0.44 } else { 0.28 } * fade)
        } else if is_major {
            (accent_rgb, 0.62 * fade)
        } else {
            (accent_rgb, 0.36 * fade)
        };
        fill_rounded(
            rect(x - tick_w / 2.0, y, tick_w, h),
            tick_w / 2.0,
            rgb,
            alpha,
        );
    }

    // Crisp upward indicator triangle right under the active center tick.
    let tip_y = tick_top + major_h + 3.0;
    let tri = NSBezierPath::bezierPath();
    tri.moveToPoint(NSPoint::new(center_x, tip_y));
    tri.lineToPoint(NSPoint::new(center_x - 4.0, tip_y + 5.5));
    tri.lineToPoint(NSPoint::new(center_x + 4.0, tip_y + 5.5));
    tri.closePath();
    color(accent_rgb, 0.98).setFill();
    tri.fill();
}

/// Paint Droppy's signature Pomodoro horizontal tick-ruler dial (`02-pomodoro-3x.webp`)
/// with symmetric amber brightness falloff, taller 5-minute major ticks, crisp bright white
/// center tick, and upward orange indicator triangle underneath.
pub fn draw_amber_dial_ruler(bounds: NSRect, progress_fraction: f64, accent_rgb: u32) {
    draw_time_tape_dial(
        bounds,
        25.0,
        1.0,
        120.0,
        progress_fraction,
        accent_rgb,
        false,
    );
}

/// Paint a centered vertical resize grip pill inside a split divider.
pub fn draw_divider_grip(bounds: NSRect, active: bool) {
    let grip_height = 24.0_f64.min((bounds.size.height - 16.0).max(0.0));
    if grip_height <= 4.0 {
        return;
    }
    let x = bounds.origin.x + (bounds.size.width - 2.0) / 2.0;
    let y = bounds.origin.y + (bounds.size.height - grip_height) / 2.0;
    fill_rounded(
        rect(x, y, 2.0, grip_height),
        1.0,
        tokens::INK_PRIMARY,
        if active { 0.68 } else { 0.14 },
    );
}

/// Clear a custom-shaped window backing store to transparent before repainting its silhouette.
pub fn clear_rect(bounds: NSRect) {
    if let Some(context) = NSGraphicsContext::currentContext() {
        context.saveGraphicsState();
        context.setCompositingOperation(NSCompositingOperation::Copy);
        NSColor::clearColor().setFill();
        NSBezierPath::fillRect(bounds);
        context.restoreGraphicsState();
    }
}
