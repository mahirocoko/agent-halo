# Agent Halo Native Design System

Agent Halo uses a **Native macOS OLED & Dynamic Glass** design system inspired by high-craft hardware-integrated notch apps, built directly in Rust/AppKit via the shared leaf crate [halo-design](file:///Users/mahiro/ghq/github.com/mahirocoko/agent-halo/apps/native/crates/halo-design/src/lib.rs). Every native surface (`halo-ui`, `halo-focus-ui`, `halo-system-ui`, `halo-setup`) draws from the same semantic tokens, matte dark surfaces, vibrancy melt backdrop, floating dock capsule, concentric rings, dot-matrix histograms, and SF Symbol / template icon primitives.

## Design Principles

1. **Concave OLED Black Notch (Lean Default) or Floating Dynamic Glass Island**:
   - **OLED Black (default & automatic Low Power / Reduce Transparency fallback)**: Deep solid `#000000 @ 0.99` with concave top-fillet shoulders (`16pt`) on notched MacBooks (or floating rounded corners on unnotched displays), paired with a solid dark floating pill dock and a crisp `0xffffff @ 0.10` lower hairline rim, persisted via `SettingKey::ShellFinish`. When macOS Low Power Mode or Reduce Transparency is active, `effective_finish()` automatically falls back to `OledBlack` without mutating the user's persisted preference.
   - **Dynamic Glass (optional in Setup → Display → Shell finish)**: Floating 4-rounded-corner Dynamic Island (`780pt` wide, `ISLAND_RADIUS = 28pt`, `ISLAND_TOP_INSET = 6pt`) backed by Apple's native macOS 26+ `NSGlassEffectView` (`style = Clear`, with automatic masked `NSVisualEffectView` fallback on macOS < 26) on both the main island (`28pt` radius) and detached floating pill dock (`18pt` radius). A smooth vertical melt gradient (`#000000 @ 0.98 → 0.42 → 0.00`) blends the dark upper zone seamlessly into live Liquid Glass wallpaper refraction below, framed by a razor-thin specular rim (`0xffffff @ 0.16`).
2. **Floating Bottom Pill Dock (Zero Wasted Header Chrome)**:
   - Navigation lives in a detached floating Liquid Glass pill (`36pt` tall, `18pt` radius) hovering `10pt` below the island body with a transparent air gap between them: `[ Usage | Focus | Runtime | Services ]  │  [⚙]  [✕]` in wide mode (`>= 480pt`, `28pt` active pill and circular tool buttons), shrinking cleanly to SF Symbol circles at narrow widths (`< 480pt`), and `[←] Setup [✕]` when Setup is open.
   - Tab order defaults to **`Usage → Focus → Runtime → Services`** so official coding agent usage is immediately glanceable on open.
3. **Translucent Fading Dark Cards & Calm Hairlines**:
   - Inner cards use dark obsidian (`CARD_BG = #0c0d11`, `RADIUS_CARD = 18pt`) fading vertically from `CARD_GLASS_ALPHA = 0.54` at top to `0.31` at bottom so the bottom half of every card melts naturally into behind-window Liquid Glass refraction, with hairline borders (`0xffffff @ 0.08`) and subtle top-edge sheen.
4. **Clear Accent & Button Hierarchy**:
   - **Context-tinted Primary Capsules**: Warm Amber (`#945100`) for Pomodoro Focus `Start`/`Pause`, Mint (`#0f766e`) for Break & Stopwatch `Start`/`Pause`, Cobalt Blue (`#0a60c2`) for active Settings / selected choice toggles, and Crimson (`#dc2626`) for destructive Stop/Force confirmations.
   - **Borderless Dark Secondary Pills**: `#1c1d22` resting / `#282a32` hover / `#323540` pressed with zero harsh borders.
5. **High-Contrast Data Visualization & Accessibility**:
   - **Usage (`292pt`)**: Compact Concentric Dual Progress Rings (`draw_concentric_rings`) wrapping centered official brand icons inside dark squircles (Codex `#389bff`, Antigravity `#5c8aff`, Claude `#f08a5d`, Cursor `#a1a1aa`), horizontal Quota Pace Bars (`draw_pace_bar`), click-to-detail view with segmented LED meters (`draw_segmented_led_bar`), zero-scroll single-page horizontal Usage Settings, and an offline local AI Receipt toggle (`[ Quota | Receipt ]`).
   - **Focus (`332pt`)**: Interactive scrubbable warm-amber Time Tape dial (`draw_time_tape_dial`, `1–120m` drag + scroll wheel + faded minute ticks + alignment haptics), giant tabular countdown (`#ff9500` / `#34d399`), 1-row action bar, circular Settings toggle, glowing amber cycle dots, and progressive-disclosure Stopwatch / compact Move tiles.
   - **Runtime & Services**: Periwinkle (`#818cf8`) Dot-Matrix LED histogram (`draw_dot_matrix_bars`), Mint (`#34d399`) segmented LED bars, single-header cards, and clean dark matte process/listener rows.
   - **Tray (`240pt`, opt-in)**: Hidden until `agent-halo.file-tray-enabled` is turned on in Setup → Display; renders staged local file tiles, drag-in/drag-out cues, and non-blocking archive status.
   - All tokens are unit-tested in `halo-design` for WCAG contrast (`>= 17:1` primary ink, `>= 7:1` secondary ink, `>= 5.5:1` data accents on `CARD_BG`).

## Shared Crate: `halo-design`

- [tokens.rs](file:///Users/mahiro/ghq/github.com/mahirocoko/agent-halo/apps/native/crates/halo-design/src/tokens.rs): Color, opacity, radius (`26 / 18 / 12 / 13 / 8`), spacing (`4 / 8 / 12 / 16`), and WCAG contrast checks.
- [paint.rs](file:///Users/mahiro/ghq/github.com/mahirocoko/agent-halo/apps/native/crates/halo-design/src/paint.rs): `rect`, `inset`, `color`, `rounded_path`, `fill_rounded`, `stroke_rounded`, `fill_vertical_gradient`, `draw_specular_top_glint`, `draw_glass_card`, `draw_card`, `draw_well`, `draw_dark_pill`, `draw_tinted_capsule`, `draw_primary_capsule`, `draw_glass_capsule`, `draw_circular_progress`, `draw_concentric_rings`, `draw_dot_matrix_bars`, `draw_segmented_led_bar`, `draw_pace_bar`, `draw_amber_dial_ruler`, `draw_time_tape_dial`, `draw_divider_grip`, and `clear_rect`.
- [icons.rs](file:///Users/mahiro/ghq/github.com/mahirocoko/agent-halo/apps/native/crates/halo-design/src/icons.rs): `sf_symbol_image`, `sf_symbol_view`, and `template_png_view`.
