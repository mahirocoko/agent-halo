//! Native macOS Droppy-inspired OLED & Dynamic Glass design tokens shared across Agent Halo.

/// Pure pitch-black shell base when collapsed or fused to the top MacBook camera bezel.
pub const SHELL_COLLAPSED_BG: u32 = 0x000000;
/// Top camera-zone pitch black that melts downward into Dynamic Glass.
pub const SHELL_TOP_BG: u32 = 0x000000;
/// Deep obsidian-black glass base layered over live `NSVisualEffectView` vibrancy.
pub const SHELL_BG: u32 = 0x06080f;
/// Solid OLED Black shell option (no transparency).
pub const SHELL_OLED_BG: u32 = 0x000000;
/// Dynamic Glass vertical melt stops (opaque jet-black camera top -> completely clear Liquid Glass below).
pub const SHELL_GLASS_TOP_ALPHA: f64 = 0.98;
pub const SHELL_GLASS_MID_ALPHA: f64 = 0.42;
/// Bottom melt alpha over real `NSGlassEffectView` Liquid Glass (0.0 = crystal-clear refractive glass).
pub const SHELL_GLASS_ALPHA: f64 = 0.0;

/// Floating bottom pill dock surfaces (pure refractive Liquid Glass in Dynamic Glass mode).
pub const DOCK_GLASS_BG: u32 = 0x090b12;
pub const DOCK_GLASS_ALPHA: f64 = 0.14;
pub const DOCK_OLED_BG: u32 = 0x060608;
pub const DOCK_OLED_ALPHA: f64 = 0.98;

/// Deep matte Droppy inner card surfaces (fading smoothly toward translucent glass at the bottom).
pub const CARD_BG: u32 = 0x0c0d11;
/// Top card opacity over Dynamic Glass shell (melts lighter toward bottom so refraction breathes through).
pub const CARD_GLASS_ALPHA: f64 = 0.54;
/// Subtle secondary card / sidebar surface.
pub const CARD_SIDEBAR_BG: u32 = 0x090a0e;
/// Slightly elevated hover / confirmation callout surface.
pub const CARD_ELEVATED_BG: u32 = 0x16171d;

/// Delicate hairline border & specular rim tokens (never loud wireframe boxes).
pub const BORDER_RGB: u32 = 0xffffff;
pub const BORDER_HAIRLINE_ALPHA: f64 = 0.08;
pub const BORDER_SPECULAR_TOP_ALPHA: f64 = 0.14;
pub const BORDER_STRONG_ALPHA: f64 = 0.18;
pub const DIVIDER_ALPHA: f64 = 0.08;

/// Inner metric well / row tile fill and border.
pub const WELL_RGB: u32 = 0xffffff;
pub const WELL_FILL_ALPHA: f64 = 0.055;
pub const WELL_BORDER_ALPHA: f64 = 0.06;

/// Droppy borderless dark secondary pill / circular icon button fills.
pub const PILL_DARK_BG: u32 = 0x1c1d22;
pub const PILL_DARK_HOVER: u32 = 0x282a32;
pub const PILL_DARK_PRESSED: u32 = 0x323540;

/// High-contrast ink hierarchy on OLED & Dynamic Glass surfaces.
pub const INK_PRIMARY: u32 = 0xfafafa;
pub const INK_SECONDARY: u32 = 0x9ca3af;
pub const INK_MUTED: u32 = 0x6b7280;
/// Inverse dark ink on bright frosted primary capsules.
pub const INK_INVERSE: u32 = 0x0a0b0e;

/// Frosted silver-white primary capsule tokens.
pub const ACTION_PRIMARY_TOP: u32 = 0xf8fafc;
pub const ACTION_PRIMARY_BOTTOM: u32 = 0xdbe3ee;
pub const ACTION_PRIMARY_BG: u32 = 0xebf0f6;
pub const ACTION_PRIMARY_PRESSED_TOP: u32 = 0xdbe3ee;
pub const ACTION_PRIMARY_PRESSED_BOTTOM: u32 = 0xbecad9;
pub const ACTION_PRIMARY_PRESSED: u32 = 0xcbd5e1;

/// Droppy tinted primary capsules (warm amber Pomodoro, cobalt active icon, mint Stopwatch).
pub const ACTION_AMBER_BG: u32 = 0x945100;
pub const ACTION_AMBER_PRESSED: u32 = 0x764000;
pub const ACTION_BLUE_BG: u32 = 0x0a60c2;
pub const ACTION_BLUE_PRESSED: u32 = 0x084d9c;
pub const ACTION_MINT_BG: u32 = 0x0f766e;
pub const ACTION_MINT_PRESSED: u32 = 0x0d5d56;

/// Secondary dark-glass control opacities.
pub const ACTION_SECONDARY_RGB: u32 = 0xffffff;
pub const ACTION_SECONDARY_ALPHA: f64 = 0.09;
pub const ACTION_SECONDARY_HOVER_ALPHA: f64 = 0.15;
pub const ACTION_SECONDARY_PRESSED_ALPHA: f64 = 0.21;
pub const ACTION_SECONDARY_BORDER_ALPHA: f64 = 0.08;
pub const ACTION_DISABLED_ALPHA: f64 = 0.04;

pub const ACTION_DANGER_BG: u32 = 0xdc2626;
pub const ACTION_DANGER_PRESSED: u32 = 0xb91c1c;
pub const ACTION_ACTIVE_BG: u32 = 0x12352c;
pub const ACTION_ACTIVE_BORDER: u32 = 0x34d399;

/// Droppy-calibrated provider & surface accents (vivid on pitch-black / matte charcoal).
pub const ACCENT_CODEX: u32 = 0x389bff;
pub const ACCENT_ANTIGRAVITY: u32 = 0x5c8aff;
pub const ACCENT_CLAUDE: u32 = 0xf08a5d;
pub const ACCENT_CURSOR: u32 = 0xa1a1aa;

pub const ACCENT_POMODORO: u32 = 0xff9500;
pub const ACCENT_STOPWATCH: u32 = 0x34d399;
pub const ACCENT_MOVE: u32 = 0x818cf8;
pub const ACCENT_RUNTIME: u32 = 0x818cf8;
pub const ACCENT_SERVICES: u32 = 0x34d399;
pub const ACCENT_SETUP: u32 = 0x9ca3af;

/// Semantic status colors.
pub const STATUS_HEALTHY: u32 = 0x34d399;
pub const STATUS_WARNING: u32 = 0xff9500;
pub const STATUS_DANGER: u32 = 0xf87171;
pub const STATUS_NEUTRAL: u32 = 0x9ca3af;

/// Smooth macOS Droppy notch & card corner radii scale.
pub const RADIUS_SHELL: f64 = 26.0;
pub const RADIUS_CARD: f64 = 18.0;
pub const RADIUS_WELL: f64 = 12.0;
pub const RADIUS_CONTROL: f64 = 13.0;
pub const RADIUS_SMALL: f64 = 8.0;

/// Spacing scale.
pub const SPACE_XS: f64 = 4.0;
pub const SPACE_SM: f64 = 8.0;
pub const SPACE_MD: f64 = 12.0;
pub const SPACE_LG: f64 = 16.0;

/// Relative sRGB luminance (WCAG 2.1).
pub fn luminance(rgb: u32) -> f64 {
    let channel = |shift: u32| {
        let value = f64::from((rgb >> shift) & 0xff) / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

/// WCAG contrast ratio between two opaque sRGB hex colors.
pub fn contrast_ratio(one: u32, two: u32) -> f64 {
    let (a, b) = (luminance(one), luminance(two));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn droppy_tokens_meet_high_contrast_targets() {
        assert!(contrast_ratio(INK_PRIMARY, SHELL_BG) >= 18.0);
        assert!(contrast_ratio(INK_PRIMARY, CARD_BG) >= 17.0);
        assert!(contrast_ratio(INK_SECONDARY, CARD_BG) >= 7.0);
        assert!(contrast_ratio(INK_INVERSE, ACTION_PRIMARY_BG) >= 15.0);
        assert!(contrast_ratio(INK_PRIMARY, ACTION_AMBER_BG) >= 5.0);
        assert!(contrast_ratio(INK_PRIMARY, ACTION_BLUE_BG) >= 5.5);
        assert!(contrast_ratio(INK_PRIMARY, ACTION_MINT_BG) >= 5.0);
        assert!(contrast_ratio(INK_PRIMARY, ACTION_DANGER_BG) >= 4.5);
        for accent in [
            ACCENT_CODEX,
            ACCENT_ANTIGRAVITY,
            ACCENT_CLAUDE,
            ACCENT_CURSOR,
            ACCENT_POMODORO,
            ACCENT_STOPWATCH,
            ACCENT_RUNTIME,
            ACCENT_SERVICES,
        ] {
            assert!(
                contrast_ratio(accent, CARD_BG) >= 5.5,
                "Accent 0x{accent:06x} contrast below 5.5:1 on CARD_BG"
            );
        }
    }
}
