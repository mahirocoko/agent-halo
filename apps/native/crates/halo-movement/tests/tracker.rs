use std::time::Duration;

use halo_movement::{Exercise, Landmark, Pose, Tracker, TrackerEvent};

fn point(y: f64) -> Option<Landmark> {
    Some(Landmark {
        y,
        confidence: 0.95,
    })
}

fn shoulders(y: f64) -> Pose {
    Pose {
        left_shoulder: point(y),
        ..Pose::default()
    }
}

fn hands(left: f64, right: f64) -> Pose {
    Pose {
        left_shoulder: point(0.44),
        right_shoulder: point(0.44),
        left_wrist: point(left),
        right_wrist: point(right),
    }
}

#[test]
fn squat_calibrates_seven_samples_and_counts_only_after_two_dwells() {
    let mut tracker = Tracker::new(Exercise::Squat);
    let mut feed = |time, pose| tracker.update(Duration::from_millis(time), pose);
    for time in (0..=480).step_by(80) {
        let update = feed(time, shoulders(0.30));
        assert_eq!(update.target_line_y, Some(0.86));
        assert_eq!(update.rep_count, 0);
    }
    assert_eq!(feed(600, shoulders(0.86)).progress, 1.0);
    assert_eq!(feed(759, shoulders(0.86)).event, TrackerEvent::None);
    assert!(
        feed(760, shoulders(0.86))
            .guidance
            .contains("stand back up")
    );
    assert_eq!(feed(1000, shoulders(0.30)).rep_count, 0);
    assert_eq!(feed(1159, shoulders(0.30)).event, TrackerEvent::None);
    assert_eq!(feed(1160, shoulders(0.30)).event, TrackerEvent::Rep);
    assert_eq!(feed(1320, shoulders(0.30)).rep_count, 1);
}

#[test]
fn reach_rejects_a_single_hand_and_completes_once_at_ten() {
    let mut tracker = Tracker::new(Exercise::OverheadReach);
    let mut feed = |time, pose| tracker.update(Duration::from_millis(time), pose);
    let raised = hands(0.27, 0.27);
    let down = hands(0.61, 0.61);
    for (time, pose) in [
        (0, raised),
        (200, raised),
        (400, down),
        (600, hands(0.27, 0.61)),
        (800, hands(0.27, 0.61)),
    ] {
        assert_eq!(feed(time, pose).event, TrackerEvent::None);
    }
    for rep in 0..10 {
        let start = 1000 + rep * 800;
        let raised_update = feed(start, raised);
        assert_eq!(raised_update.tracking_line_y, Some(0.27));
        assert_eq!(raised_update.target_line_y, Some(0.36));
        feed(start + 200, raised);
        feed(start + 400, down);
        let result = feed(start + 600, down);
        assert_eq!(u64::from(result.rep_count), rep + 1);
        assert_eq!(
            result.event,
            if rep == 9 {
                TrackerEvent::Completed
            } else {
                TrackerEvent::Rep
            }
        );
        assert_eq!(result.progress, if rep == 9 { 1.0 } else { 0.0 });
    }
    let held = feed(9100, raised);
    assert_eq!(held.event, TrackerEvent::None);
    assert_eq!(held.rep_count, 10);
    assert_eq!(held.progress, 1.0);
}

#[test]
fn unreliable_tracking_clears_pending_rep_and_reach_must_rearm() {
    let mut tracker = Tracker::new(Exercise::OverheadReach);
    let mut feed = |time, pose| tracker.update(Duration::from_millis(time), pose);
    let raised = hands(0.27, 0.27);
    let down = hands(0.61, 0.61);
    feed(0, down);
    feed(200, raised);
    feed(400, raised);
    let mut occluded = raised;
    occluded.right_wrist.as_mut().unwrap().confidence = 0.54;
    assert_eq!(feed(500, occluded).event, TrackerEvent::TrackingLost);
    let lost = feed(1200, occluded);
    assert_eq!(lost.progress, 0.0);
    assert_eq!(lost.tracking_line_y, None);
    assert_eq!(lost.target_line_y, None);
    assert_eq!(feed(1400, raised).rep_count, 0);
    assert_eq!(feed(1600, down).rep_count, 0);
    assert_eq!(feed(1800, down).rep_count, 0);
    feed(2000, raised);
    feed(2200, raised);
    feed(2400, down);
    assert_eq!(feed(2600, down).event, TrackerEvent::Rep);
}

#[test]
fn brief_occlusion_cannot_finish_a_dwell() {
    let mut tracker = Tracker::new(Exercise::OverheadReach);
    let mut feed = |time, pose| tracker.update(Duration::from_millis(time), pose);
    let up = hands(0.27, 0.27);
    let down = hands(0.61, 0.61);
    feed(0, down);
    feed(200, up);
    feed(300, Pose::default());
    feed(400, up);
    feed(500, down);
    assert_eq!(feed(700, down).rep_count, 0);

    feed(800, up);
    feed(960, up);
    feed(1000, down);
    feed(1080, Pose::default());
    assert_eq!(feed(1200, down).rep_count, 0);
    assert_eq!(feed(1360, down).event, TrackerEvent::None);
}

#[test]
fn squat_rejects_unstable_calibration_and_long_frame_gaps() {
    let mut tracker = Tracker::new(Exercise::Squat);
    let mut feed = |time, pose| tracker.update(Duration::from_millis(time), pose);
    for time in (0..=480).step_by(80) {
        let y = if time % 160 == 0 { 0.3 } else { 0.7 };
        let update = feed(time, shoulders(y));
        assert_eq!(update.progress, 0.0);
        assert!(update.guidance.starts_with("Stand tall"));
    }

    for time in (560..=1040).step_by(80) {
        feed(time, shoulders(0.30));
    }
    feed(1200, shoulders(0.86));
    feed(1360, shoulders(0.86));
    feed(2100, shoulders(0.30));
    assert_eq!(feed(2260, shoulders(0.30)).rep_count, 0);
    feed(2400, shoulders(0.86));
    feed(2560, shoulders(0.86));
    feed(2700, shoulders(0.30));
    assert_eq!(feed(2860, shoulders(0.30)).event, TrackerEvent::Rep);
}

#[test]
fn squat_discards_a_held_bottom_after_one_missing_observation() {
    assert_interrupted_rep_requires_fresh_traversal(
        Exercise::Squat,
        shoulders(0.30),
        shoulders(0.86),
    );
}

#[test]
fn reach_discards_a_held_top_after_one_missing_observation() {
    assert_interrupted_rep_requires_fresh_traversal(
        Exercise::OverheadReach,
        hands(0.61, 0.61),
        hands(0.27, 0.27),
    );
}

fn assert_interrupted_rep_requires_fresh_traversal(exercise: Exercise, start: Pose, outward: Pose) {
    let mut tracker = Tracker::new(exercise);
    let mut feed = |time, pose| tracker.update(Duration::from_millis(time), pose);
    for time in (0..=480).step_by(80) {
        feed(time, start);
    }
    feed(600, outward);
    feed(760, outward);
    feed(840, start);
    let first = feed(1000, start);
    assert_eq!((first.event, first.rep_count), (TrackerEvent::Rep, 1));

    feed(1120, outward);
    feed(1280, outward);
    let lost = feed(1360, Pose::default());
    assert_eq!(
        (lost.event, lost.rep_count),
        (TrackerEvent::TrackingLost, 1)
    );
    feed(1440, start);
    let returned = feed(1600, start);
    assert_eq!(
        (returned.event, returned.rep_count),
        (TrackerEvent::None, 1)
    );
    assert_eq!(lost.progress, 0.0);

    feed(1720, outward);
    feed(1880, outward);
    feed(1960, Pose::default());
    feed(2040, outward);
    feed(2200, outward);
    feed(2280, start);
    let returned = feed(2440, start);
    assert_eq!(
        (returned.event, returned.rep_count),
        (TrackerEvent::None, 1)
    );

    feed(2560, outward);
    feed(2720, outward);
    feed(2800, start);
    let fresh = feed(2960, start);
    assert_eq!((fresh.event, fresh.rep_count), (TrackerEvent::Rep, 2));
}
