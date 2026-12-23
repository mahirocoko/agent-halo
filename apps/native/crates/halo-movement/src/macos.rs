use std::sync::mpsc;

use block2::RcBlock;
use objc2::{MainThreadMarker, runtime::Bool};
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeVideo};
use objc2_foundation::{NSBundle, NSString, ns_string};
use objc2_quartz_core::CALayer;

use crate::controller::{Controller, Permission, Platform};
use crate::{AttemptId, CameraError, Exercise, MovementSnapshot};

mod capture;
mod vision;

use capture::NativeCapture;

/// Visible video rectangle in preview-layer coordinates.
pub type PreviewRect = objc2_foundation::NSRect;

/// Own one camera lane on the AppKit main thread. Constructing it is camera-free.
///
/// Call [Self::select_exercise] from the exact exercise action and [Self::poll]
/// from the host's main-thread timer while the attempt surface is mounted. The
/// crate never calls into AppKit or changes window focus.
pub struct MovementCamera {
    controller: Controller<MacPlatform>,
    _main_thread: MainThreadMarker,
}

impl MovementCamera {
    pub fn new(main_thread: MainThreadMarker) -> Self {
        Self {
            controller: Controller::new(MacPlatform),
            _main_thread: main_thread,
        }
    }

    /// Starts or replaces the attempt after the user explicitly chooses an exercise.
    /// A deliberate retry should call this again with the same exercise.
    pub fn select_exercise(&mut self, exercise: Exercise) -> AttemptId {
        self.controller.select_exercise(exercise)
    }

    /// Drives permission, preview attachment, and UI snapshots on the main thread.
    /// Active capture independently stops on completion, cancellation, or failure.
    pub fn poll(&mut self) {
        self.controller.poll();
    }

    pub fn snapshot(&self) -> Option<MovementSnapshot> {
        self.controller.snapshot
    }

    /// Attach this layer as a sublayer of a layer-backed AppKit view and size it
    /// with that view. The layer is removed automatically when the attempt exits.
    pub fn preview_layer(&self) -> Option<&CALayer> {
        self.controller.capture.as_ref()?.1.preview_layer()
    }

    /// Call after sizing the layer. Position guides by their top-origin fractions
    /// within this rectangle, accounting for the host's vertical axis direction.
    pub fn preview_rect(&self) -> Option<PreviewRect> {
        self.controller.capture.as_ref()?.1.preview_rect()
    }

    /// Returns one completion edge after the camera worker has stopped.
    /// The host owns any matching Pet, Focus, or break action.
    pub fn take_completion(&mut self) -> Option<AttemptId> {
        self.controller.completion.take()
    }

    /// Route Cancel, Close, Hide, Pet disable, Reset all, and app exit here.
    /// Hides and removes the preview immediately and signals background teardown.
    /// Dropping the object requests the same teardown.
    pub fn stop(&mut self) {
        self.controller.stop();
    }

    /// After stopping, poll until this returns true if the host needs to await
    /// release before finishing shutdown.
    pub fn capture_released(&self) -> bool {
        self.controller.capture.is_none()
    }
}

struct MacPlatform;

impl Platform for MacPlatform {
    type Capture = NativeCapture;

    fn request_permission(&mut self) -> Permission {
        // Avoid invoking TCC in an unbundled binary or an app missing the required key.
        let description = NSBundle::mainBundle()
            .objectForInfoDictionaryKey(ns_string!("NSCameraUsageDescription"))
            .and_then(|value| value.downcast::<NSString>().ok());
        if !description.is_some_and(|value| !value.to_string().trim().is_empty()) {
            return Permission::Resolved(Err(CameraError::MissingUsageDescription));
        }

        // SAFETY: The AVFoundation constant is initialized and the callback only
        // sends a value through a thread-safe channel. It cannot start capture.
        unsafe {
            let Some(media) = AVMediaTypeVideo else {
                return Permission::Resolved(Err(CameraError::Unavailable));
            };
            match AVCaptureDevice::authorizationStatusForMediaType(media) {
                AVAuthorizationStatus::Authorized => Permission::Resolved(Ok(())),
                AVAuthorizationStatus::Denied => Permission::Resolved(Err(CameraError::Denied)),
                AVAuthorizationStatus::Restricted => {
                    Permission::Resolved(Err(CameraError::Restricted))
                }
                AVAuthorizationStatus::NotDetermined => {
                    let (send, receive) = mpsc::channel();
                    let callback = RcBlock::new(move |granted: Bool| {
                        let _ = send.send(if granted.as_bool() {
                            Ok(())
                        } else {
                            Err(CameraError::Denied)
                        });
                    });
                    AVCaptureDevice::requestAccessForMediaType_completionHandler(media, &callback);
                    Permission::Pending(receive)
                }
                _ => Permission::Resolved(Err(CameraError::Unavailable)),
            }
        }
    }

    fn start(&mut self, exercise: Exercise) -> Result<Self::Capture, CameraError> {
        NativeCapture::spawn(exercise)
    }
}
