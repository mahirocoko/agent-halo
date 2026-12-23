use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use block2::RcBlock;
use dispatch2::{DispatchQoS, DispatchQueue, GlobalQueueIdentifier, MainThreadBound};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2::{AnyThread, ClassType, DefinedClass, MainThreadMarker, define_class, msg_send};
use objc2_av_foundation::{
    AVCaptureConnection, AVCaptureDevice, AVCaptureDeviceInput, AVCaptureDevicePosition,
    AVCaptureDeviceTypeBuiltInWideAngleCamera, AVCaptureOutput, AVCaptureSession,
    AVCaptureSessionDidStopRunningNotification, AVCaptureSessionPreset640x480,
    AVCaptureSessionRuntimeErrorNotification, AVCaptureSessionWasInterruptedNotification,
    AVCaptureVideoDataOutput, AVCaptureVideoDataOutputSampleBufferDelegate,
    AVCaptureVideoPreviewLayer, AVMediaTypeVideo,
};
use objc2_core_foundation::{CFRetained, CGAffineTransform};
use objc2_core_media::CMSampleBuffer;
use objc2_foundation::{
    NSNotification, NSNotificationCenter, NSObject, NSObjectProtocol, NSPoint, NSSize,
};
use objc2_quartz_core::CALayer;

use crate::controller::{Capture, CaptureEvent};
use crate::{CameraError, Exercise, Pose, PreviewRect, Tracker, TrackerEvent, TrackerUpdate};

use super::vision;

const INFERENCE_INTERVAL: Duration = Duration::from_millis(80);
const FRAME_TIMEOUT: Duration = Duration::from_secs(8);
const POSE_TIMEOUT: Duration = Duration::from_secs(60);
const WATCH_INTERVAL: Duration = Duration::from_millis(250);

static CAPTURE_IN_USE: AtomicBool = AtomicBool::new(false);
static INFERENCE_IN_USE: AtomicBool = AtomicBool::new(false);

struct CaptureLease;

impl CaptureLease {
    fn acquire() -> Result<Self, CameraError> {
        CAPTURE_IN_USE
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| Self)
            .map_err(|_| CameraError::Busy)
    }
}

impl Drop for CaptureLease {
    fn drop(&mut self) {
        CAPTURE_IN_USE.store(false, Ordering::Release);
    }
}

struct SessionForPreview(Retained<AVCaptureSession>);

// SAFETY: The worker hands the main thread one retained reference to a stopped,
// fully configured session and waits for Start or Stop. Main only connects a
// preview layer before replying. Session configuration and running remain
// serialized on the worker, and AVFoundation handles live preview delivery.
unsafe impl Send for SessionForPreview {}

enum WorkerEvent {
    Prepared(SessionForPreview),
    Finished(Result<Option<TrackerUpdate>, CameraError>),
}

// Keep the preview alive through worker teardown even if its AppKit owner drops.
// Releasing on the main queue avoids dropping a CALayer from the worker.
struct PreviewRetention(Option<MainThreadBound<Retained<AVCaptureVideoPreviewLayer>>>);

impl Drop for PreviewRetention {
    fn drop(&mut self) {
        if let Some(layer) = self.0.take() {
            DispatchQueue::main().exec_async(move || {
                let mtm = MainThreadMarker::new().expect("main dispatch queue");
                let layer = layer.into_inner(mtm);
                // SAFETY: The worker has finished operating on the session.
                unsafe { layer.setSession(None) };
            });
        }
    }
}

enum Command {
    Start(PreviewRetention),
    Stop,
    Complete(TrackerUpdate),
    Fail(CameraError),
}

#[derive(Default)]
struct Shared {
    cancelled: AtomicBool,
    latest: Mutex<Option<TrackerUpdate>>,
    health: Mutex<Health>,
}

#[derive(Default)]
struct Health {
    last_frame: Option<Instant>,
    last_pose: Option<Instant>,
}

impl Health {
    fn timeout(&self, started: Instant) -> Option<CameraError> {
        if self.last_frame.unwrap_or(started).elapsed() >= FRAME_TIMEOUT {
            Some(CameraError::FrameTimeout)
        } else if self.last_pose.unwrap_or(started).elapsed() >= POSE_TIMEOUT {
            Some(CameraError::PoseTimeout)
        } else {
            None
        }
    }
}

pub(super) struct NativeCapture {
    commands: Sender<Command>,
    events: Receiver<WorkerEvent>,
    shared: Arc<Shared>,
    preview: Option<Retained<AVCaptureVideoPreviewLayer>>,
    setup_error: Option<CameraError>,
}

impl NativeCapture {
    pub(super) fn spawn(exercise: Exercise) -> Result<Self, CameraError> {
        let lease = CaptureLease::acquire()?;
        let (commands, instructions) = mpsc::channel();
        let (publish, events) = mpsc::channel();
        let shared = Arc::new(Shared::default());
        let worker_shared = shared.clone();
        let signals = commands.clone();
        thread::Builder::new()
            .name("halo-movement-capture".into())
            .spawn(move || {
                let result = autoreleasepool(|_| {
                    run_capture(exercise, &instructions, &publish, signals, worker_shared)
                });
                drop(lease);
                let _ = publish.send(WorkerEvent::Finished(result));
            })
            .map_err(|_| CameraError::Worker)?;

        Ok(Self {
            commands,
            events,
            shared,
            preview: None,
            setup_error: None,
        })
    }

    pub(super) fn preview_layer(&self) -> Option<&CALayer> {
        self.preview
            .as_deref()
            .map(AVCaptureVideoPreviewLayer::as_super)
    }

    pub(super) fn preview_rect(&self) -> Option<PreviewRect> {
        let layer = self.preview.as_ref()?;
        // SAFETY: This is the main-thread preview for the owned capture session.
        unsafe {
            if !layer.isPreviewing() {
                return None;
            }
            let rect = layer.rectForMetadataOutputRectOfInterest(PreviewRect::new(
                NSPoint::new(0.0, 0.0),
                NSSize::new(1.0, 1.0),
            ));
            (!rect.is_empty()).then_some(rect)
        }
    }

    fn attach_preview(&mut self, prepared: SessionForPreview) -> Result<(), CameraError> {
        // SAFETY: The worker awaits the main-thread preview handshake before
        // starting the session. Adding the preview uses the same video input.
        unsafe {
            let layer = AVCaptureVideoPreviewLayer::initWithSession(
                AVCaptureVideoPreviewLayer::alloc(),
                &prepared.0,
            );
            let Some(connection) = layer.connection() else {
                layer.setSession(None);
                return Err(CameraError::Preview);
            };
            if connection.isVideoMirroringSupported() {
                connection.setAutomaticallyAdjustsVideoMirroring(false);
                connection.setVideoMirrored(true);
            } else {
                layer.setAffineTransform(CGAffineTransform {
                    a: -1.0,
                    b: 0.0,
                    c: 0.0,
                    d: 1.0,
                    tx: 0.0,
                    ty: 0.0,
                });
            }
            let mtm = MainThreadMarker::new().expect("preview is attached on the main thread");
            let hold = PreviewRetention(Some(MainThreadBound::new(layer.clone(), mtm)));
            self.preview = Some(layer);
            self.commands
                .send(Command::Start(hold))
                .map_err(|_| CameraError::Worker)
        }
    }

    fn hide_preview(&self) {
        if let Some(layer) = &self.preview {
            layer.setHidden(true);
            layer.removeFromSuperlayer();
        }
    }

    fn finish(&mut self, result: Result<Option<TrackerUpdate>, CameraError>) -> CaptureEvent {
        self.hide_preview();
        if let Some(layer) = self.preview.take() {
            // SAFETY: The worker has finished all session operations.
            unsafe { layer.setSession(None) };
        }
        CaptureEvent::Stopped(self.setup_error.take().map_or(result, Err))
    }
}

impl Capture for NativeCapture {
    fn poll(&mut self) -> Option<CaptureEvent> {
        loop {
            match self.events.try_recv() {
                Ok(WorkerEvent::Prepared(prepared)) => {
                    if !self.shared.cancelled.load(Ordering::Acquire)
                        && let Err(error) = self.attach_preview(prepared)
                    {
                        self.setup_error = Some(error);
                        self.stop();
                    }
                }
                Ok(WorkerEvent::Finished(result)) => return Some(self.finish(result)),
                Err(TryRecvError::Disconnected) => {
                    return Some(self.finish(Err(CameraError::Worker)));
                }
                Err(TryRecvError::Empty) => break,
            }
        }
        self.shared
            .latest
            .lock()
            .unwrap()
            .take()
            .map(CaptureEvent::Progress)
    }

    fn stop(&mut self) {
        self.hide_preview();
        if !self.shared.cancelled.swap(true, Ordering::AcqRel) {
            let _ = self.commands.send(Command::Stop);
        }
    }
}

impl Drop for NativeCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_capture(
    exercise: Exercise,
    instructions: &Receiver<Command>,
    events: &Sender<WorkerEvent>,
    signals: Sender<Command>,
    shared: Arc<Shared>,
) -> Result<Option<TrackerUpdate>, CameraError> {
    if shared.cancelled.load(Ordering::Acquire) {
        return Ok(None);
    }

    let _preview;
    let graph = CameraGraph::configure()?;
    let session = &graph.session;
    let output = &graph.output;
    if shared.cancelled.load(Ordering::Acquire)
        || events
            .send(WorkerEvent::Prepared(SessionForPreview(session.clone())))
            .is_err()
    {
        return Ok(None);
    }
    _preview = match instructions.recv() {
        Ok(Command::Start(preview)) => preview,
        _ => return Ok(None),
    };

    let queue = DispatchQueue::new("com.agenthalo.movement.video", None);
    let delegate = FrameDelegate::new(exercise, shared.clone(), signals.clone());
    let center = NSNotificationCenter::defaultCenter();

    // SAFETY: The worker owns all session operations while running. The strong
    // delegate and its serial queue outlive registration and pending callbacks.
    unsafe {
        let callback = RcBlock::new(move |_: NonNull<NSNotification>| {
            let _ = signals.send(Command::Fail(CameraError::Interrupted));
        });
        let observers = [
            AVCaptureSessionRuntimeErrorNotification,
            AVCaptureSessionDidStopRunningNotification,
            AVCaptureSessionWasInterruptedNotification,
        ]
        .map(|name| {
            center.addObserverForName_object_queue_usingBlock(
                Some(name),
                Some(session),
                None,
                &callback,
            )
        });
        output.setSampleBufferDelegate_queue(
            Some(ProtocolObject::from_ref(&*delegate)),
            Some(&queue),
        );

        let result = if shared.cancelled.load(Ordering::Acquire) {
            Ok(None)
        } else {
            session.startRunning();
            if session.isRunning() {
                await_stop(instructions, &shared)
            } else {
                Err(CameraError::Startup)
            }
        };

        shared.cancelled.store(true, Ordering::Release);
        for observer in &observers {
            center.removeObserver(observer.as_ref());
        }
        output.setSampleBufferDelegate_queue(None, None);
        session.stopRunning();
        queue.exec_sync(|| {});
        result
    }
}

struct CameraGraph {
    session: Retained<AVCaptureSession>,
    input: Retained<AVCaptureDeviceInput>,
    output: Retained<AVCaptureVideoDataOutput>,
}

impl CameraGraph {
    fn configure() -> Result<Self, CameraError> {
        // SAFETY: This new session and its connections are owned by the worker.
        // Device discovery happens only after the selected attempt is authorized.
        unsafe {
            let media = AVMediaTypeVideo.ok_or(CameraError::Unavailable)?;
            let device = AVCaptureDevice::defaultDeviceWithDeviceType_mediaType_position(
                AVCaptureDeviceTypeBuiltInWideAngleCamera,
                Some(media),
                AVCaptureDevicePosition::Front,
            )
            .or_else(|| AVCaptureDevice::defaultDeviceWithMediaType(media))
            .ok_or(CameraError::Unavailable)?;
            let input = AVCaptureDeviceInput::deviceInputWithDevice_error(&device)
                .map_err(|_| CameraError::Configuration)?;
            let session = AVCaptureSession::new();
            let output = AVCaptureVideoDataOutput::new();
            output.setAlwaysDiscardsLateVideoFrames(true);

            if !session.canAddInput(&input) {
                return Err(CameraError::Configuration);
            }
            session.addInput(&input);
            if session.canSetSessionPreset(AVCaptureSessionPreset640x480) {
                session.setSessionPreset(AVCaptureSessionPreset640x480);
            }
            if !session.canAddOutput(&output) {
                return Err(CameraError::Configuration);
            }
            session.addOutput(&output);
            if let Some(connection) = output.connectionWithMediaType(media)
                && connection.isVideoMirroringSupported()
            {
                connection.setAutomaticallyAdjustsVideoMirroring(false);
                connection.setVideoMirrored(false);
            }
            Ok(Self {
                session,
                input,
                output,
            })
        }
    }
}

impl Drop for CameraGraph {
    fn drop(&mut self) {
        // SAFETY: The graph is dismantled on its worker, after the preview
        // handshake and after any registered delegate has been drained.
        unsafe {
            self.session.removeOutput(&self.output);
            self.session.removeInput(&self.input);
        }
    }
}

fn await_stop(
    instructions: &Receiver<Command>,
    shared: &Shared,
) -> Result<Option<TrackerUpdate>, CameraError> {
    let start = Instant::now();
    loop {
        if shared.cancelled.load(Ordering::Acquire) {
            return Ok(None);
        }
        match instructions.recv_timeout(WATCH_INTERVAL) {
            Ok(Command::Stop) | Err(RecvTimeoutError::Disconnected) => return Ok(None),
            Ok(Command::Complete(update)) => return Ok(Some(update)),
            Ok(Command::Fail(error)) => return Err(error),
            Ok(Command::Start(_)) => {}
            Err(RecvTimeoutError::Timeout) => {
                if let Some(error) = shared.health.lock().unwrap().timeout(start) {
                    return Err(error);
                }
            }
        }
    }
}

// Only one sample can be queued or analyzed, including across capture replacements.
struct InferenceSlot;

impl InferenceSlot {
    fn acquire() -> Option<Self> {
        INFERENCE_IN_USE
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for InferenceSlot {
    fn drop(&mut self) {
        INFERENCE_IN_USE.store(false, Ordering::Release);
    }
}

struct VideoSample(CFRetained<CMSampleBuffer>);

// SAFETY: AVFoundation permits retaining a sample beyond its callback. The
// retained sample has one Rust owner and the Vision worker only reads it.
unsafe impl Send for VideoSample {}

impl VideoSample {
    fn retain(sample: &CMSampleBuffer) -> Self {
        // SAFETY: AVFoundation lends a live sample for the delegate callback.
        Self(unsafe { CFRetained::retain(NonNull::from(sample)) })
    }

    fn detect(&self) -> Result<Pose, CameraError> {
        vision::detect(&self.0)
    }
}

struct DelegateState {
    last_scheduled: Mutex<Option<Instant>>,
    analysis: Arc<Analysis>,
}

struct Analysis {
    tracker: Mutex<Tracker>,
    started: Instant,
    finished: AtomicBool,
    shared: Arc<Shared>,
    signals: Sender<Command>,
}

define_class!(
    // SAFETY: NSObject has no special subclassing requirements. All delegate
    // state is synchronized, and AVFoundation calls it on the registered queue.
    #[unsafe(super = NSObject)]
    #[ivars = DelegateState]
    struct FrameDelegate;

    unsafe impl NSObjectProtocol for FrameDelegate {}

    unsafe impl AVCaptureVideoDataOutputSampleBufferDelegate for FrameDelegate {
        #[unsafe(method(captureOutput:didOutputSampleBuffer:fromConnection:))]
        fn process_frame(
            &self,
            _output: &AVCaptureOutput,
            sample: &CMSampleBuffer,
            _connection: &AVCaptureConnection,
        ) {
            self.ivars().submit(sample);
        }
    }
);

impl FrameDelegate {
    fn new(exercise: Exercise, shared: Arc<Shared>, signals: Sender<Command>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(DelegateState {
            last_scheduled: Mutex::new(None),
            analysis: Arc::new(Analysis {
                tracker: Mutex::new(Tracker::new(exercise)),
                started: Instant::now(),
                finished: AtomicBool::new(false),
                shared,
                signals,
            }),
        });
        // SAFETY: The allocation's Rust ivars are initialized and NSObject's init is valid.
        unsafe { msg_send![super(this), init] }
    }
}

impl DelegateState {
    fn submit(&self, sample: &CMSampleBuffer) {
        if self.analysis.inactive() {
            return;
        }
        let now = Instant::now();
        self.analysis.shared.health.lock().unwrap().last_frame = Some(now);

        let mut last = self.last_scheduled.lock().unwrap();
        if last.is_some_and(|last| now - last < INFERENCE_INTERVAL) {
            return;
        }
        let Some(slot) = InferenceSlot::acquire() else {
            return;
        };
        *last = Some(now);

        let sample = VideoSample::retain(sample);
        let analysis = self.analysis.clone();
        // Keep the capture delegate short. Slow Vision requests cannot hold
        // capture teardown, and incoming frames cannot create an inference backlog.
        DispatchQueue::global_queue(GlobalQueueIdentifier::QualityOfService(
            DispatchQoS::UserInitiated,
        ))
        .exec_async(move || {
            autoreleasepool(|_| {
                if !analysis.inactive() {
                    analysis.process(&sample, now);
                }
                drop(sample);
            });
            drop(slot);
        });
    }
}

impl Analysis {
    fn inactive(&self) -> bool {
        self.finished.load(Ordering::Acquire) || self.shared.cancelled.load(Ordering::Acquire)
    }

    fn process(&self, sample: &VideoSample, captured_at: Instant) {
        let result = sample.detect();
        if self.inactive() {
            return;
        }
        let command = match result {
            Ok(pose) => {
                self.shared.health.lock().unwrap().last_pose = Some(Instant::now());
                let update = self
                    .tracker
                    .lock()
                    .unwrap()
                    .update(captured_at - self.started, pose);
                if update.event == TrackerEvent::Completed {
                    Command::Complete(update)
                } else {
                    *self.shared.latest.lock().unwrap() = Some(update);
                    return;
                }
            }
            Err(error) => Command::Fail(error),
        };
        self.finished.store(true, Ordering::Release);
        let _ = self.signals.send(command);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_lease_prevents_two_simultaneous_sessions() {
        let first = CaptureLease::acquire().unwrap();
        assert_eq!(CaptureLease::acquire().err(), Some(CameraError::Busy));
        drop(first);
        assert!(CaptureLease::acquire().is_ok());
    }

    #[test]
    fn worker_observes_terminal_commands_without_any_ui_polling() {
        let (send, receive) = mpsc::channel();
        let update = TrackerUpdate::initial(Exercise::Squat);
        send.send(Command::Complete(update)).unwrap();
        assert_eq!(await_stop(&receive, &Shared::default()), Ok(Some(update)));

        send.send(Command::Fail(CameraError::Interrupted)).unwrap();
        assert_eq!(
            await_stop(&receive, &Shared::default()),
            Err(CameraError::Interrupted)
        );

        send.send(Command::Stop).unwrap();
        assert_eq!(await_stop(&receive, &Shared::default()), Ok(None));
    }

    #[test]
    fn worker_times_out_when_camera_stops_delivering_frames() {
        let (_send, receive) = mpsc::channel();
        let shared = Shared {
            health: Mutex::new(Health {
                last_frame: Some(Instant::now() - FRAME_TIMEOUT),
                ..Health::default()
            }),
            ..Shared::default()
        };
        assert_eq!(
            await_stop(&receive, &shared),
            Err(CameraError::FrameTimeout)
        );
    }
    #[test]
    fn pose_startup_has_its_own_watchdog_while_camera_frames_keep_arriving() {
        let now = Instant::now();
        let health = Health {
            last_frame: Some(now),
            last_pose: None,
        };
        assert_eq!(health.timeout(now - Duration::from_secs(23)), None);
        assert_eq!(
            health.timeout(now - POSE_TIMEOUT),
            Some(CameraError::PoseTimeout)
        );
    }

    #[test]
    fn delegate_runs_vision_on_generated_video_without_a_camera() {
        autoreleasepool(|_| {
            let shared = Arc::new(Shared::default());
            let (send, receive) = mpsc::channel();
            let delegate = FrameDelegate::new(Exercise::Squat, shared.clone(), send);
            let cold = submit_blank_frame(&delegate, &shared, &receive);
            thread::sleep(INFERENCE_INTERVAL);
            let warm = submit_blank_frame(&delegate, &shared, &receive);
            eprintln!(
                "Vision 640×480 blank sample through delegate: first {cold:?}, second {warm:?}"
            );
        });
    }

    fn submit_blank_frame(
        delegate: &FrameDelegate,
        shared: &Shared,
        terminal: &Receiver<Command>,
    ) -> Duration {
        let sample = vision::tests::black_sample();
        let started = Instant::now();
        delegate.ivars().submit(&sample);
        drop(sample);

        while started.elapsed() < POSE_TIMEOUT {
            if let Ok(Command::Fail(error)) = terminal.try_recv() {
                panic!("Vision rejected synthetic sample: {error}");
            }
            if let Some(update) = shared.latest.lock().unwrap().take() {
                assert_eq!(update.event, TrackerEvent::TrackingLost);
                assert_eq!(update.rep_count, 0);
                assert_eq!(update.tracking_line_y, None);
                assert_eq!(update.target_line_y, Some(0.86));
                return started.elapsed();
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("Vision did not finish the synthetic sample");
    }
}
