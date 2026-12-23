# Movement Break contract

## Current exercise set

Movement Break (`halo-movement`) is an optional on-device exercise lane inside the floating Pet window designed to interrupt long stretches of sitting:

- **10 Squats** — standing → calibrated squat depth → standing cycles.
- **10 Overhead Reaches** — both hands below shoulders → both hands overhead → both hands lowered cycles.

There are two deliberate entry paths:

1. **Focus completion:** when **Setup → Pet → Offer movement after Focus** is enabled, a Focus-completion Pet offers a camera-free exercise chooser. Completing 10 reps hands the prepared break back to `halo-app`.
2. **Manual movement:** **Focus → Move** launches **10 Squats** or **10 Overhead Reaches** directly (or opens the manual companion) without touching Pomodoro state.

Only a deliberate click on **10 Squats** or **10 Overhead Reaches** requests camera access and starts native pose tracking. Passive summons, choosers, and Setup previews never open the camera.

## Privacy and native camera ownership

- **Offer movement after Focus** is opt-in and defaults to Off.
- Camera capture uses native macOS **AVFoundation** (`AVCaptureSession`), and pose detection uses on-device **Apple Vision** (`VNDetectHumanBodyPoseRequest`) directly in Rust/Objective-C (`halo-movement`). There is no WebView, no `getUserMedia`, and no bundled WASM/MediaPipe runtime.
- Agent Halo does not record audio, save frames, encode video, keep camera history, or send frames over the network.
- Capture stops immediately on completion, Cancel/Close, Hide, Pet disable, Reset all, permission denial, or app exit.
- The bundle declares a truthful `NSCameraUsageDescription` in `apps/native/packaging/Info.plist`.

## Pose and repetition rules

### Squat

Uses the midpoint of both detected shoulders. After 7 stable standing calibration samples, a tracked white line follows shoulder height against a fixed 86%-frame green target. A rep counts only after reaching at least 90% of target depth with dwell and returning to the top 24% zone with dwell. Tracking loss pauses and clears an incomplete rep.

### Overhead Reach

Requires both shoulders and both wrists to remain visible. A rep counts only after both hands start at least 5% below shoulders, rise at least 8% above shoulders with dwell, and return below shoulders with dwell. A single raised hand never counts.

## Ownership, window, and verification

- `halo-focus` / `halo-app` remain the only Pomodoro state owners. A completed Focus-completion exercise dispatches one validated action; manual movement returns to the manual companion without touching Pomodoro.
- The exercise surface uses a `600 × 420` logical px floating `NSPanel` with live mirrored preview, guide lines, rep counter, and progress bar; it can be dragged or nudged with arrow keys and saves its anchor through the Pet anchor store.
- Pose updates and errors never reactivate Agent Halo or steal macOS foreground focus.
- Verify counter logic and native compile/FFI safety with `cargo test --locked --manifest-path apps/native/Cargo.toml -p halo-movement` and `apps/native/verify.sh check`. Real-camera rep counting remains a supervised foreground check.
