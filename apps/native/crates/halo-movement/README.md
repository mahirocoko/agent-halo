# Native Movement Break

`halo-movement` is a standalone Rust workspace for native Squat and Overhead Reach attempts. The tracker accepts top-origin normalized observations and returns up to 10 repetitions, guide positions, and progress. The macOS camera adapter uses one video input and renders its mirrored `AVCaptureVideoPreviewLayer` while Apple Vision processes the same source through a serial data output. At most one sample is retained in memory while Vision works. Camera teardown runs independently of that request. No audio input, frame history, file writes, or network path is configured.

## AppKit integration

1. Own one `MovementCamera` on the main thread. Construction and polling an idle controller leave the camera untouched. Call `select_exercise` only from a specific exercise button or its deliberate retry.
2. Poll on the main thread while an attempt is presented. Mount `preview_layer` as a sublayer and size it with the host. Use `preview_rect` to align the guide fractions inside the visible, aspect-fit video. Show status from `snapshot`. The app must ship `NSCameraUsageDescription` explaining that capture starts after selection and tracking stays on the Mac.
3. Call `stop` on Cancel, Close, Hide, Pet disable, Reset all, and app exit. This removes the layer immediately and requests worker teardown. For orderly app termination, continue polling for `capture_released`. A new selection waits for the previous worker to release capture. A permission result from a cancelled selection cannot start that attempt.
4. Consume `take_completion` once and match its attempt ID to the active Pet purpose. The host owns Focus, Pomodoro, and completion routing. The camera worker stops on completion or native failure independently of UI polling.

## Vision and the current MediaPipe path

| | Native Vision | Current MediaPipe |
| --- | --- | --- |
| Input and preview | AVFoundation video input with a mirrored native layer | WebView `getUserMedia` with a mirrored video element |
| Inference | On-device `VNDetectHumanBodyPoseRequest` on sampled frames, limited to one analysis per 80 ms with frames dropped while inference is busy | Bundled Pose Landmarker Lite through the CPU WebAssembly runtime in VIDEO mode, limited to one analysis per 80 ms |
| Joint mapping | Both shoulders and wrists, converted from bottom-origin Vision coordinates. Multiple detected people pause tracking. | Both shoulders and wrists from a single returned pose, with top-origin coordinates and MediaPipe visibility |
| Assets | Uses the macOS Vision framework and its body-pose model | The current checkout contains about 27 MiB of pose model, WASM, and loader assets |

The counter retains the existing movement thresholds, calibration, and minimum dwell. A missing pose or a 700 ms gap between observations clears the unfinished traversal. The next repetition starts from standing for a squat or hands below the shoulders for a reach. Completed repetitions and established squat calibration are preserved. Vision confidence and MediaPipe visibility use different models. The initial 0.55 cutoff needs foreground validation for wrist occlusion, framing, and rep cadence before promotion. Synthetic checks cover behavior and an actual Vision request on a generated frame. Accuracy, comparative speed, TCC, live mirror alignment, and physical camera release need an integrated foreground run.

Apple documents the supported joints and coordinate origin. [Detecting Human Body Poses in Images](https://developer.apple.com/documentation/vision/detecting-human-body-poses-in-images)

From the repository root, run `cargo test --locked --manifest-path apps/native/crates/halo-movement/Cargo.toml` on macOS. The tests use synthetic pose fixtures, a generated video sample, and simulated permission and capture events. They never open the camera or invoke TCC.
