use std::time::Duration;

const TARGET_REPS: u8 = 10;
const SQUAT_TARGET_Y: f64 = 0.86;
const CALIBRATION_SAMPLES: usize = 7;
const MIN_CONFIDENCE: f64 = 0.55;
const DWELL: Duration = Duration::from_millis(160);
const MAX_SAMPLE_GAP: Duration = Duration::from_millis(700);
const REACH_DOWN: f64 = -0.05;
const REACH_UP: f64 = 0.08;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exercise {
    Squat,
    OverheadReach,
}

impl Exercise {
    pub const fn target_reps(self) -> u8 {
        TARGET_REPS
    }

    pub const fn initial_guidance(self) -> &'static str {
        match self {
            Self::Squat => "Stand tall to begin",
            Self::OverheadReach => "Keep both shoulders and hands visible",
        }
    }

    const fn tracking_lost_guidance(self) -> &'static str {
        match self {
            Self::Squat => "Keep both shoulders inside the camera",
            Self::OverheadReach => "Keep both shoulders and hands inside the camera",
        }
    }

    const fn completion_guidance(self) -> &'static str {
        match self {
            Self::Squat => "10 squats complete",
            Self::OverheadReach => "10 overhead reaches complete",
        }
    }
}

/// Normalized vertical position from the top of the source image and detector confidence.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Landmark {
    pub y: f64,
    pub confidence: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pose {
    pub left_shoulder: Option<Landmark>,
    pub right_shoulder: Option<Landmark>,
    pub left_wrist: Option<Landmark>,
    pub right_wrist: Option<Landmark>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackerEvent {
    None,
    Rep,
    Completed,
    TrackingLost,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackerUpdate {
    pub event: TrackerEvent,
    pub rep_count: u8,
    pub target_reps: u8,
    pub guidance: &'static str,
    /// Overlay positions from the top of the source image, clamped to its bounds.
    pub tracking_line_y: Option<f64>,
    pub target_line_y: Option<f64>,
    pub progress: f64,
}

impl TrackerUpdate {
    pub(crate) fn initial(exercise: Exercise) -> Self {
        Self {
            event: TrackerEvent::None,
            rep_count: 0,
            target_reps: exercise.target_reps(),
            guidance: exercise.initial_guidance(),
            tracking_line_y: None,
            target_line_y: (exercise == Exercise::Squat).then_some(SQUAT_TARGET_Y),
            progress: 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Phase {
    Waiting,
    Ready,
    OutboundCandidate(Duration),
    Outbound,
    ReturnCandidate(Duration),
}

#[derive(Debug)]
enum Measurement {
    Squat(f64),
    Reach {
        shoulder_y: f64,
        wrist_y: f64,
        left_raise: f64,
        right_raise: f64,
    },
}

/// Counts a single fixed set from successive pose observations, independently of camera access.
#[derive(Debug)]
pub struct Tracker {
    exercise: Exercise,
    phase: Phase,
    calibration: [f64; CALIBRATION_SAMPLES],
    calibration_len: usize,
    standing_y: Option<f64>,
    last_sample: Option<Duration>,
    update: TrackerUpdate,
}

impl Tracker {
    pub fn new(exercise: Exercise) -> Self {
        Self {
            exercise,
            phase: Phase::Waiting,
            calibration: [0.0; CALIBRATION_SAMPLES],
            calibration_len: 0,
            standing_y: None,
            last_sample: None,
            update: TrackerUpdate::initial(exercise),
        }
    }

    pub fn snapshot(&self) -> TrackerUpdate {
        self.update
    }

    /// Use a monotonic timestamp. Duplicate/out-of-order observations do not advance a dwell.
    pub fn update(&mut self, now: Duration, pose: Pose) -> TrackerUpdate {
        self.update.event = TrackerEvent::None;
        if self.update.rep_count == TARGET_REPS || self.last_sample.is_some_and(|last| now <= last)
        {
            return self.update;
        }
        if self
            .last_sample
            .is_some_and(|last| now - last >= MAX_SAMPLE_GAP)
        {
            self.reset_incomplete();
        }
        self.last_sample = Some(now);

        let Some(measurement) = self.measure(pose) else {
            self.reset_incomplete();
            self.update.event = TrackerEvent::TrackingLost;
            self.update.tracking_line_y = None;
            self.update.target_line_y =
                (self.exercise == Exercise::Squat).then_some(SQUAT_TARGET_Y);
            self.update.guidance = self.exercise.tracking_lost_guidance();
            return self.update;
        };

        let (outbound, returned) = match measurement {
            Measurement::Squat(shoulder_y) => {
                self.update.tracking_line_y = Some(shoulder_y);
                let Some(standing_y) = self.standing_y else {
                    self.calibrate(shoulder_y);
                    self.update.guidance = self.guidance();
                    return self.update;
                };
                let span = (SQUAT_TARGET_Y - standing_y).max(0.05);
                self.update.progress = ((shoulder_y - standing_y) / span).clamp(0.0, 1.0);
                if matches!(self.phase, Phase::Ready) && self.update.progress < 0.12 {
                    self.standing_y = Some(standing_y * 0.96 + shoulder_y * 0.04);
                }
                (self.update.progress >= 0.9, self.update.progress <= 0.24)
            }
            Measurement::Reach {
                shoulder_y,
                wrist_y,
                left_raise,
                right_raise,
            } => {
                self.update.tracking_line_y = Some(wrist_y);
                self.update.target_line_y = Some((shoulder_y - REACH_UP).clamp(0.0, 1.0));
                let raise = left_raise.min(right_raise);
                self.update.progress =
                    ((raise - REACH_DOWN) / (REACH_UP - REACH_DOWN)).clamp(0.0, 1.0);
                (raise >= REACH_UP, left_raise.max(right_raise) <= REACH_DOWN)
            }
        };

        match self.phase {
            Phase::Waiting if returned => self.phase = Phase::Ready,
            Phase::Ready if outbound => self.phase = Phase::OutboundCandidate(now),
            Phase::OutboundCandidate(_) if !outbound => self.phase = Phase::Ready,
            Phase::OutboundCandidate(since) if now - since >= DWELL => self.phase = Phase::Outbound,
            Phase::Outbound if returned => self.phase = Phase::ReturnCandidate(now),
            Phase::ReturnCandidate(_) if !returned => self.phase = Phase::Outbound,
            Phase::ReturnCandidate(since) if now - since >= DWELL => {
                self.phase = Phase::Ready;
                self.update.rep_count += 1;
                self.update.event = TrackerEvent::Rep;
                if self.update.rep_count == TARGET_REPS {
                    self.update.event = TrackerEvent::Completed;
                    self.update.progress = 1.0;
                    self.update.tracking_line_y = None;
                    self.update.target_line_y = None;
                }
            }
            _ => {}
        }
        self.update.guidance = self.guidance();
        self.update
    }

    fn measure(&self, pose: Pose) -> Option<Measurement> {
        fn visible(point: Option<Landmark>) -> Option<f64> {
            let point = point?;
            ((0.0..=1.0).contains(&point.y) && (MIN_CONFIDENCE..=1.0).contains(&point.confidence))
                .then_some(point.y)
        }

        let left = visible(pose.left_shoulder);
        let right = visible(pose.right_shoulder);
        match self.exercise {
            Exercise::Squat => match (left, right) {
                (Some(left), Some(right)) => Some(Measurement::Squat((left + right) / 2.0)),
                (Some(y), None) | (None, Some(y)) => Some(Measurement::Squat(y)),
                (None, None) => None,
            },
            Exercise::OverheadReach => {
                let (left, right) = (left?, right?);
                let (left_wrist, right_wrist) =
                    (visible(pose.left_wrist)?, visible(pose.right_wrist)?);
                Some(Measurement::Reach {
                    shoulder_y: (left + right) / 2.0,
                    wrist_y: (left_wrist + right_wrist) / 2.0,
                    left_raise: left - left_wrist,
                    right_raise: right - right_wrist,
                })
            }
        }
    }

    fn calibrate(&mut self, shoulder_y: f64) {
        if self.calibration_len < CALIBRATION_SAMPLES {
            self.calibration[self.calibration_len] = shoulder_y;
            self.calibration_len += 1;
        } else {
            self.calibration.rotate_left(1);
            self.calibration[CALIBRATION_SAMPLES - 1] = shoulder_y;
        }
        if self.calibration_len == CALIBRATION_SAMPLES {
            let min = self.calibration.iter().copied().fold(1.0, f64::min);
            let max = self.calibration.iter().copied().fold(0.0, f64::max);
            if max - min <= 0.035 {
                self.standing_y =
                    Some(self.calibration.iter().sum::<f64>() / CALIBRATION_SAMPLES as f64);
                self.phase = Phase::Ready;
            }
        }
    }

    fn reset_incomplete(&mut self) {
        // Require the starting pose after tracking resumes, even for a calibrated squat.
        self.phase = Phase::Waiting;
        self.calibration_len = 0;
        self.update.progress = 0.0;
    }

    fn guidance(&self) -> &'static str {
        if self.update.rep_count == TARGET_REPS {
            return self.exercise.completion_guidance();
        }
        match (self.exercise, self.phase) {
            (Exercise::Squat, Phase::Waiting) => "Stand tall · keep both shoulders visible",
            (Exercise::Squat, Phase::Ready | Phase::OutboundCandidate(_)) => {
                "Squat down · move white to green"
            }
            (Exercise::Squat, _) => "Target reached · stand back up",
            (Exercise::OverheadReach, Phase::Waiting) => {
                "Lower both hands below your shoulders to begin"
            }
            (Exercise::OverheadReach, Phase::Ready | Phase::OutboundCandidate(_)) => {
                "Reach both hands above the green line"
            }
            (Exercise::OverheadReach, _) => "Reach complete · lower both hands",
        }
    }
}
