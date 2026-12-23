# Completion Pet

Agent Halo uses **Pet** as its native floating companion (`halo-pet`, built on a borderless transparent `NSPanel`). The selectable global roster contains **Halo Bot** (default, composed from the 43-part MIT Pixabots catalog with 10,752 combinations) and **Haloform** (canonical 96×96 CRT sprite strips).

## Summon purposes

- **Focus completion** — a naturally completed Focus phase may summon one floating Pet with **Start Short break** (or **Start Long break**), **Later**, **Close**, and—when **Offer movement after Focus** is enabled—a camera-free movement chooser. Skip, Restart, Reset all, Pause, and app launch never trigger this summon.
- **Break completion** — a naturally completed Short or Long break may summon one floating Pet with **Start Focus**, **Later**, and **Close**. It does not offer movement.
- **Manual companion** — the **Focus → Move** card can show the companion at any time or launch **10 Squats** / **10 Overhead Reaches** directly. Manual companions persist until **Hide** and never mutate Pomodoro state. An automatic Focus completion preserves an already-visible manual companion and leaves the scheduled silent macOS notification as fallback.
- **Setup preview** — **Setup → Pet → Show Pet** opens a dismiss-only preview that cannot start a break or movement session.

## Ownership and notification fallback

`halo-focus` and `halo-app` remain the sole Pomodoro state owners. `halo-pet` is a projection and action-dispatch surface only: it never mutates Pomodoro storage or schedules notifications directly.

When Completion Pet is enabled, starting a Pomodoro phase schedules a silent `UNUserNotificationCenter` notification 5 seconds after the true deadline as a fallback. At natural completion inside the 3-second handoff window, `halo-app` cancels that notification and summons the floating Pet. If cancellation cannot be claimed in time or the Pet cannot show, the silent notification remains the fallback so completion is delivered once, never twice.

## Window, positioning, and interaction

- Passive summons open non-focusable (`non-activating NSPanel`) and never steal foreground focus from the active macOS app.
- Deliberate user clicks on the Pet focus its radial actions or movement controls.
- Floating scale supports `1×`, `1.5×`, and `2×` (default `2×`).
- Default position sits near the selected display's visible bottom-right corner; dragging persists a normalized anchor clamped to the target display configured in **Setup → Display**.
- Halo Bot loadout stores a four-character base36 ID (`eyes / heads / body / top`, default `3051`) validated against the 43-part catalog bounds (`16 × 8 × 7 × 12 = 10,752`).
- Native assets live under `apps/native/resources/mascots/` and are bundled into `Agent Halo.app/Contents/Resources/`.

## Verification

- `cargo test --locked --manifest-path apps/native/Cargo.toml -p halo-pet -p halo-focus`
- `apps/native/verify.sh smoke` exercises summon/dismiss/preview/anchor persistence without stealing macOS foreground focus.
