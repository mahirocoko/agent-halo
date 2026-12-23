use halo_movement::{AttemptId, CameraStatus, MovementCamera, TrackerUpdate};
use halo_pet::Exercise;
use objc2::MainThreadMarker;
use objc2_foundation::NSRect;
use objc2_quartz_core::CALayer;

#[derive(Clone, Copy)]
pub(crate) struct CameraFrame {
    pub status: CameraStatus,
    pub tracking: TrackerUpdate,
}

pub(crate) trait Camera {
    fn start(&mut self, exercise: Exercise);
    fn poll(&mut self);
    fn frame(&self) -> Option<CameraFrame>;
    fn take_completed(&mut self) -> bool;
    fn preview_layer(&self) -> Option<&CALayer>;
    fn preview_rect(&self) -> Option<NSRect>;
    fn stop(&mut self);
    fn released(&self) -> bool;
}

pub(crate) struct NativeCamera {
    camera: MovementCamera,
    active: Option<AttemptId>,
}

impl NativeCamera {
    pub fn new(mtm: MainThreadMarker) -> Self {
        Self {
            camera: MovementCamera::new(mtm),
            active: None,
        }
    }
}

impl Camera for NativeCamera {
    fn start(&mut self, exercise: Exercise) {
        let exercise = match exercise {
            Exercise::Squat => halo_movement::Exercise::Squat,
            Exercise::OverheadReach => halo_movement::Exercise::OverheadReach,
        };
        self.active = Some(self.camera.select_exercise(exercise));
    }

    fn poll(&mut self) {
        self.camera.poll();
    }

    fn frame(&self) -> Option<CameraFrame> {
        let snapshot = self.camera.snapshot()?;
        (self.active == Some(snapshot.attempt)).then_some(CameraFrame {
            status: snapshot.status,
            tracking: snapshot.tracking,
        })
    }

    fn take_completed(&mut self) -> bool {
        self.camera
            .take_completion()
            .is_some_and(|attempt| self.active == Some(attempt))
    }

    fn preview_layer(&self) -> Option<&CALayer> {
        self.camera.preview_layer()
    }

    fn preview_rect(&self) -> Option<NSRect> {
        self.camera.preview_rect()
    }

    fn stop(&mut self) {
        self.active = None;
        self.camera.stop();
    }

    fn released(&self) -> bool {
        self.camera.capture_released()
    }
}
