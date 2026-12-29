use halo_power::{BatterySleepStatus, ClosedLidTestPhase, PowerController};
use halo_setup::{BatteryPreference, BatteryStatus, ClosedLidStatus};

#[derive(Clone, Copy)]
pub(crate) enum BatteryAction {
    Threshold(u8),
    Armed(bool),
}

pub(crate) trait BatteryOwner {
    fn current(&self) -> BatterySleepStatus;
    fn threshold(&self, percent: u8) -> Result<BatterySleepStatus, String>;
    fn arm(&self, armed: bool) -> Result<BatterySleepStatus, String>;
}

impl BatteryOwner for PowerController {
    fn current(&self) -> BatterySleepStatus {
        self.battery_sleep_status()
    }
    fn threshold(&self, percent: u8) -> Result<BatterySleepStatus, String> {
        self.set_battery_sleep_threshold(percent)
    }
    fn arm(&self, armed: bool) -> Result<BatterySleepStatus, String> {
        self.set_battery_sleep_armed(armed)
    }
}

#[derive(Default)]
pub(crate) struct BatteryUi {
    threshold_uncertain: bool,
    error: Option<String>,
}

impl BatteryUi {
    pub(crate) fn apply(
        &mut self,
        owner: &impl BatteryOwner,
        action: BatteryAction,
    ) -> BatteryStatus {
        let current = owner.current();
        let result = match action {
            BatteryAction::Threshold(percent) if current.supported && !current.armed => {
                let result = owner.threshold(percent);
                self.threshold_uncertain = result.is_err();
                result
            }
            BatteryAction::Armed(false) => owner.arm(false),
            BatteryAction::Armed(true)
                if current.supported && !current.armed && !self.threshold_uncertain =>
            {
                owner.arm(true)
            }
            _ => Err("This battery change is unavailable in the current state.".into()),
        };
        let status = match result {
            Ok(status) => {
                self.error = None;
                status
            }
            Err(error) => {
                self.error = Some(error);
                owner.current()
            }
        };
        self.project(status)
    }

    pub(crate) fn project(&self, status: BatterySleepStatus) -> BatteryStatus {
        BatteryStatus {
            preference: (status.supported || status.armed).then_some(BatteryPreference {
                armed: status.armed,
                threshold_percent: status.threshold_percent,
            }),
            supported: status.supported,
            pending: false,
            error: status.error.or_else(|| self.error.clone()),
            waiting_for_recharge: status.waiting_for_recharge,
            can_edit_threshold: status.supported && !status.armed,
            can_arm: status.supported && !status.armed && !self.threshold_uncertain,
        }
    }
}

pub(crate) fn lid_phase(phase: ClosedLidTestPhase, previous: &ClosedLidStatus) -> ClosedLidStatus {
    match phase {
        ClosedLidTestPhase::Ready
            if matches!(
                previous,
                ClosedLidStatus::StartFailed(_) | ClosedLidStatus::RestoreFailed(_)
            ) =>
        {
            previous.clone()
        }
        ClosedLidTestPhase::Ready => ClosedLidStatus::Off,
        ClosedLidTestPhase::Starting => ClosedLidStatus::Authorizing,
        ClosedLidTestPhase::Active if matches!(previous, ClosedLidStatus::RestoreFailed(_)) => {
            previous.clone()
        }
        ClosedLidTestPhase::Active => ClosedLidStatus::Active,
        ClosedLidTestPhase::Restoring => ClosedLidStatus::Restoring,
        ClosedLidTestPhase::Unavailable => ClosedLidStatus::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    struct Fixture {
        state: RefCell<BatterySleepStatus>,
        fail_threshold: Cell<bool>,
        arm_calls: Cell<usize>,
    }

    impl BatteryOwner for Fixture {
        fn current(&self) -> BatterySleepStatus {
            self.state.borrow().clone()
        }
        fn threshold(&self, percent: u8) -> Result<BatterySleepStatus, String> {
            if self.fail_threshold.get() {
                return Err("fixture rejected threshold".into());
            }
            self.state.borrow_mut().threshold_percent = percent;
            Ok(self.current())
        }
        fn arm(&self, armed: bool) -> Result<BatterySleepStatus, String> {
            self.arm_calls.set(self.arm_calls.get() + 1);
            self.state.borrow_mut().armed = armed;
            Ok(self.current())
        }
    }

    #[test]
    fn failure_blocks_arming_until_threshold_is_confirmed_and_disarm_is_always_routed() {
        let owner = Fixture {
            state: RefCell::new(BatterySleepStatus {
                supported: true,
                armed: false,
                threshold_percent: 10,
                error: None,
                battery_level: Some(80),
                is_battery_powered: Some(true),
                waiting_for_recharge: false,
            }),
            fail_threshold: Cell::new(true),
            arm_calls: Cell::new(0),
        };
        let mut host = BatteryUi::default();
        let failed = host.apply(&owner, BatteryAction::Threshold(25));
        assert_eq!(failed.preference.unwrap().threshold_percent, 10);
        assert!(failed.error.is_some() && failed.can_edit_threshold && !failed.can_arm);
        host.apply(&owner, BatteryAction::Armed(true));
        assert_eq!(owner.arm_calls.get(), 0);
        owner.fail_threshold.set(false);
        let edited = host.apply(&owner, BatteryAction::Threshold(25));
        assert_eq!(edited.preference.unwrap().threshold_percent, 25);
        assert!(edited.error.is_none() && edited.can_arm);
        let armed = host.apply(&owner, BatteryAction::Armed(true));
        assert!(armed.preference.unwrap().armed && !armed.can_edit_threshold);
        owner.state.borrow_mut().supported = false;
        host.apply(&owner, BatteryAction::Armed(false));
        assert_eq!(owner.arm_calls.get(), 2);
        assert!(!owner.current().armed);
    }

    #[test]
    fn closed_lid_uses_confirmed_backend_state_and_preserves_action_failures() {
        assert_eq!(
            lid_phase(ClosedLidTestPhase::Starting, &ClosedLidStatus::Off),
            ClosedLidStatus::Authorizing
        );
        assert_eq!(
            lid_phase(ClosedLidTestPhase::Active, &ClosedLidStatus::Authorizing),
            ClosedLidStatus::Active
        );
        let failed = ClosedLidStatus::RestoreFailed("fixture failure".into());
        assert_eq!(lid_phase(ClosedLidTestPhase::Active, &failed), failed);
        assert_eq!(
            lid_phase(ClosedLidTestPhase::Restoring, &failed),
            ClosedLidStatus::Restoring
        );
    }
}
