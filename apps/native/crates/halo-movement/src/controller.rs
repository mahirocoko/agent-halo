use std::fmt;
use std::sync::mpsc::{Receiver, TryRecvError};

use crate::{Exercise, TrackerUpdate};

/// Identifies a selection for the lifetime of one movement controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttemptId(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraError {
    Denied,
    Restricted,
    Unavailable,
    Busy,
    MissingUsageDescription,
    Configuration,
    Preview,
    Startup,
    Interrupted,
    FrameTimeout,
    PoseInference,
    PoseTimeout,
    Worker,
}

impl fmt::Display for CameraError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::Denied => "Camera access is denied. Enable it in macOS System Settings.",
            Self::Restricted => "Camera access is restricted on this Mac.",
            Self::Unavailable => "No video camera is available.",
            Self::Busy => "Another Movement Break is using the camera.",
            Self::MissingUsageDescription => "This app is missing its Camera usage description.",
            Self::Configuration => "The camera could not be configured.",
            Self::Preview => "The camera preview could not be connected.",
            Self::Startup => "The camera could not start.",
            Self::Interrupted => "The camera was interrupted or disconnected.",
            Self::FrameTimeout => "The camera stopped delivering usable frames.",
            Self::PoseInference => "Local pose tracking stopped.",
            Self::PoseTimeout => "Local pose tracking did not respond.",
            Self::Worker => "The camera worker stopped unexpectedly.",
        })
    }
}

impl std::error::Error for CameraError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraStatus {
    RequestingPermission,
    Starting,
    Tracking,
    Completed,
    Failed(CameraError),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MovementSnapshot {
    pub attempt: AttemptId,
    pub exercise: Exercise,
    pub status: CameraStatus,
    pub tracking: TrackerUpdate,
}

pub(crate) enum Permission {
    Resolved(Result<(), CameraError>),
    Pending(Receiver<Result<(), CameraError>>),
}

pub(crate) enum CaptureEvent {
    Progress(TrackerUpdate),
    Stopped(Result<Option<TrackerUpdate>, CameraError>),
}

pub(crate) trait Capture {
    fn poll(&mut self) -> Option<CaptureEvent>;
    fn stop(&mut self);
}

pub(crate) trait Platform {
    type Capture: Capture;

    fn request_permission(&mut self) -> Permission;
    fn start(&mut self, exercise: Exercise) -> Result<Self::Capture, CameraError>;
}

pub(crate) struct Controller<P: Platform> {
    platform: P,
    next_id: u64,
    pub(crate) snapshot: Option<MovementSnapshot>,
    pending: Option<Permission>,
    pub(crate) capture: Option<(AttemptId, P::Capture)>,
    pub(crate) completion: Option<AttemptId>,
}

impl<P: Platform> Controller<P> {
    pub(crate) fn new(platform: P) -> Self {
        Self {
            platform,
            next_id: 0,
            snapshot: None,
            pending: None,
            capture: None,
            completion: None,
        }
    }

    pub(crate) fn select_exercise(&mut self, exercise: Exercise) -> AttemptId {
        self.stop();
        self.next_id = self
            .next_id
            .checked_add(1)
            .expect("attempt identifier exhausted");
        let attempt = AttemptId(self.next_id);
        self.snapshot = Some(MovementSnapshot {
            attempt,
            exercise,
            status: CameraStatus::RequestingPermission,
            tracking: TrackerUpdate::initial(exercise),
        });
        self.pending = Some(self.platform.request_permission());
        self.poll();
        attempt
    }

    pub(crate) fn stop(&mut self) {
        self.snapshot = None;
        self.pending = None;
        self.completion = None;
        if let Some((_, capture)) = &mut self.capture {
            capture.stop();
        }
    }

    pub(crate) fn poll(&mut self) {
        if let Some((attempt, capture)) = &mut self.capture
            && let Some(event) = capture.poll()
        {
            let current = self
                .snapshot
                .as_mut()
                .filter(|state| state.attempt == *attempt);
            match event {
                CaptureEvent::Progress(update) => {
                    if let Some(current) = current {
                        current.status = CameraStatus::Tracking;
                        current.tracking = update;
                    }
                }
                CaptureEvent::Stopped(result) => {
                    if let Some(current) = current {
                        match result {
                            Ok(Some(update)) => {
                                current.status = CameraStatus::Completed;
                                current.tracking = update;
                                self.completion = Some(current.attempt);
                            }
                            Ok(None) => self.snapshot = None,
                            Err(error) => current.status = CameraStatus::Failed(error),
                        }
                    }
                    self.capture = None;
                }
            }
        }

        let Some(pending) = &self.pending else { return };
        let decision = match pending {
            Permission::Resolved(decision) => *decision,
            Permission::Pending(receiver) => match receiver.try_recv() {
                Ok(decision) => decision,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => Err(CameraError::Worker),
            },
        };

        let Some(current) = &mut self.snapshot else {
            return;
        };
        match decision {
            Err(error) => {
                self.pending = None;
                current.status = CameraStatus::Failed(error);
            }
            Ok(()) if self.capture.is_some() => {
                self.pending = Some(Permission::Resolved(Ok(())));
                current.status = CameraStatus::Starting;
            }
            Ok(()) => {
                self.pending = None;
                current.status = CameraStatus::Starting;
                match self.platform.start(current.exercise) {
                    Ok(capture) => self.capture = Some((current.attempt, capture)),
                    Err(error) => current.status = CameraStatus::Failed(error),
                }
            }
        }
    }
}

impl<P: Platform> Drop for Controller<P> {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;
    use std::sync::mpsc;

    use super::*;
    use crate::TrackerEvent;

    #[derive(Default)]
    struct Scenario {
        permission_requests: usize,
        started: Vec<Exercise>,
        stop_requests: usize,
        events: VecDeque<CaptureEvent>,
        permissions: VecDeque<Permission>,
    }

    struct FakePlatform(Rc<RefCell<Scenario>>);

    struct FakeCapture {
        scenario: Rc<RefCell<Scenario>>,
        stopping: bool,
    }

    impl Platform for FakePlatform {
        type Capture = FakeCapture;

        fn request_permission(&mut self) -> Permission {
            let mut scenario = self.0.borrow_mut();
            scenario.permission_requests += 1;
            scenario
                .permissions
                .pop_front()
                .expect("scripted permission result")
        }

        fn start(&mut self, exercise: Exercise) -> Result<FakeCapture, CameraError> {
            self.0.borrow_mut().started.push(exercise);
            Ok(FakeCapture {
                scenario: self.0.clone(),
                stopping: false,
            })
        }
    }

    impl Capture for FakeCapture {
        fn poll(&mut self) -> Option<CaptureEvent> {
            self.scenario.borrow_mut().events.pop_front()
        }

        fn stop(&mut self) {
            if !self.stopping {
                self.stopping = true;
                self.scenario.borrow_mut().stop_requests += 1;
            }
        }
    }

    fn controller(
        permissions: impl IntoIterator<Item = Permission>,
    ) -> (Controller<FakePlatform>, Rc<RefCell<Scenario>>) {
        let scenario = Rc::new(RefCell::new(Scenario {
            permissions: permissions.into_iter().collect(),
            ..Scenario::default()
        }));
        (Controller::new(FakePlatform(scenario.clone())), scenario)
    }

    #[test]
    fn passive_poll_is_camera_free_and_cancel_discards_late_permission() {
        let (permission, response) = mpsc::channel();
        let (mut controller, scenario) = controller([Permission::Pending(response)]);
        controller.poll();
        assert_eq!(scenario.borrow().permission_requests, 0);
        assert!(controller.snapshot.is_none());
        let selection = controller.select_exercise(Exercise::Squat);
        assert_eq!(scenario.borrow().permission_requests, 1);
        assert_eq!(
            controller.snapshot.unwrap().status,
            CameraStatus::RequestingPermission
        );
        assert_eq!(controller.snapshot.unwrap().attempt, selection);
        assert!(scenario.borrow().started.is_empty());
        controller.stop();
        assert!(permission.send(Ok(())).is_err());
        controller.poll();
        assert!(scenario.borrow().started.is_empty());
        assert!(controller.snapshot.is_none());
    }

    #[test]
    fn permission_denial_has_no_capture_and_fresh_selection_can_retry() {
        let (mut controller, scenario) = controller([
            Permission::Resolved(Err(CameraError::Denied)),
            Permission::Resolved(Ok(())),
        ]);
        controller.select_exercise(Exercise::Squat);
        assert_eq!(
            controller.snapshot.unwrap().status,
            CameraStatus::Failed(CameraError::Denied)
        );
        assert!(scenario.borrow().started.is_empty());
        controller.select_exercise(Exercise::OverheadReach);
        assert_eq!(scenario.borrow().started, [Exercise::OverheadReach]);
        drop(controller);
        assert_eq!(scenario.borrow().stop_requests, 1);
    }

    #[test]
    fn replacement_waits_for_release_and_suppresses_stale_completion() {
        let (mut controller, scenario) =
            controller([Permission::Resolved(Ok(())), Permission::Resolved(Ok(()))]);
        let previous = controller.select_exercise(Exercise::Squat);
        let current = controller.select_exercise(Exercise::OverheadReach);
        assert_ne!(previous, current);
        assert_eq!(scenario.borrow().started, [Exercise::Squat]);
        assert_eq!(scenario.borrow().stop_requests, 1);

        scenario
            .borrow_mut()
            .events
            .push_back(CaptureEvent::Stopped(Ok(Some(completed(Exercise::Squat)))));
        controller.poll();
        assert_eq!(
            scenario.borrow().started,
            [Exercise::Squat, Exercise::OverheadReach]
        );
        assert_eq!(controller.snapshot.unwrap().attempt, current);
        assert!(controller.completion.is_none());

        scenario
            .borrow_mut()
            .events
            .push_back(CaptureEvent::Stopped(Ok(Some(completed(
                Exercise::OverheadReach,
            )))));
        controller.poll();
        assert!(controller.capture.is_none());
        assert_eq!(controller.snapshot.unwrap().status, CameraStatus::Completed);
        assert_eq!(controller.completion.take(), Some(current));
        controller.poll();
        assert!(controller.completion.is_none());
    }

    #[test]
    fn progress_and_runtime_failure_preserve_attempt_identity_and_release_handle() {
        let (mut controller, scenario) = controller([Permission::Resolved(Ok(()))]);
        let current = controller.select_exercise(Exercise::Squat);
        scenario.borrow_mut().events.extend([
            CaptureEvent::Progress(TrackerUpdate {
                rep_count: 1,
                ..TrackerUpdate::initial(Exercise::Squat)
            }),
            CaptureEvent::Stopped(Err(CameraError::PoseInference)),
        ]);
        controller.poll();
        assert_eq!(controller.snapshot.unwrap().status, CameraStatus::Tracking);
        controller.poll();
        assert_eq!(
            controller.snapshot.unwrap().status,
            CameraStatus::Failed(CameraError::PoseInference)
        );
        assert_eq!(controller.snapshot.unwrap().attempt, current);
        assert_eq!(controller.snapshot.unwrap().tracking.rep_count, 1);
        assert!(controller.capture.is_none());
        assert!(controller.completion.is_none());
    }

    fn completed(exercise: Exercise) -> TrackerUpdate {
        TrackerUpdate {
            event: TrackerEvent::Completed,
            rep_count: exercise.target_reps(),
            progress: 1.0,
            ..TrackerUpdate::initial(exercise)
        }
    }
}
