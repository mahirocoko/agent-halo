use std::{sync::Mutex, time::Duration};

use serde::{Deserialize, Serialize};

/// Retry each assertion independently after a failed native transition.
pub const KEEP_AWAKE_RETRY_DELAYS: [Duration; 2] =
    [Duration::from_millis(750), Duration::from_millis(2500)];

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum KeepAwakeMode {
    On,
    Agent,
    Off,
}

impl KeepAwakeMode {
    /// `has_working_activity` comes from the app's live session model.
    /// Attention-only, idle, completed, errored and inactive sessions do not count.
    pub fn should_assert(self, has_working_activity: bool) -> bool {
        self == Self::On || (self == Self::Agent && has_working_activity)
    }

    /// Decode a snapshot of the display and legacy toggle values.
    /// If storage could not be read, the caller should select Off.
    pub fn from_display_preferences(current: Option<&str>, legacy: Option<&str>) -> Self {
        match current {
            Some(value) => Self::from_saved_mode(value),
            None if legacy == Some("true") => Self::Agent,
            None => Self::Off,
        }
    }

    /// Decode the separate system preference, which defaults to Agent when absent.
    /// If storage could not be read, the caller should select Off.
    pub fn from_system_preference(current: Option<&str>) -> Self {
        current.map_or(Self::Agent, Self::from_saved_mode)
    }

    fn from_saved_mode(value: &str) -> Self {
        match value {
            "on" => Self::On,
            "agent" => Self::Agent,
            _ => Self::Off,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AssertionKind {
    Display,
    System,
}

#[cfg(any(target_os = "macos", test))]
impl AssertionKind {
    fn assertion_type(self) -> &'static str {
        match self {
            Self::Display => "PreventUserIdleDisplaySleep",
            Self::System => "PreventUserIdleSystemSleep",
        }
    }

    #[cfg(target_os = "macos")]
    fn name(self) -> &'static str {
        match self {
            Self::Display => "Agent Halo — Keep display awake",
            Self::System => "Agent Halo — Keep system awake",
        }
    }
}

trait AssertionBackend {
    fn acquire(&self, kind: AssertionKind) -> Result<u32, String>;
    fn release(&self, assertion_id: u32) -> Result<(), String>;
}

struct NativeAssertions;

impl AssertionBackend for NativeAssertions {
    fn acquire(&self, kind: AssertionKind) -> Result<u32, String> {
        platform::acquire(kind)
    }

    fn release(&self, assertion_id: u32) -> Result<(), String> {
        platform::release(assertion_id)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct IdleAwakeStatus {
    pub display: bool,
    pub system: bool,
}

pub(crate) struct KeepAwakeState {
    display: Mutex<Option<u32>>,
    system: Mutex<Option<u32>>,
    backend: Box<dyn AssertionBackend>,
}

impl Default for KeepAwakeState {
    fn default() -> Self {
        Self::new(Box::new(NativeAssertions))
    }
}

impl KeepAwakeState {
    fn new(backend: Box<dyn AssertionBackend>) -> Self {
        Self {
            display: Mutex::new(None),
            system: Mutex::new(None),
            backend,
        }
    }

    pub(crate) fn set_display_active(&self, active: bool) -> Result<bool, String> {
        self.set_active(&self.display, AssertionKind::Display, active)
    }

    pub(crate) fn set_system_active(&self, active: bool) -> Result<bool, String> {
        self.set_active(&self.system, AssertionKind::System, active)
    }

    pub(crate) fn status(&self) -> IdleAwakeStatus {
        IdleAwakeStatus {
            display: self
                .display
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some(),
            system: self
                .system
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some(),
        }
    }

    pub(crate) fn release_all(&self) -> Result<(), String> {
        let display = self.set_display_active(false);
        let system = self.set_system_active(false);
        match (display, system) {
            (Ok(_), Ok(_)) => Ok(()),
            (Err(display), Ok(_)) => Err(display),
            (Ok(_), Err(system)) => Err(system),
            (Err(display), Err(system)) => Err(format!("Display: {display}. System: {system}")),
        }
    }

    fn set_active(
        &self,
        assertion: &Mutex<Option<u32>>,
        kind: AssertionKind,
        active: bool,
    ) -> Result<bool, String> {
        let mut assertion_id = assertion.lock().unwrap_or_else(|e| e.into_inner());
        match (*assertion_id, active) {
            (None, true) => *assertion_id = Some(self.backend.acquire(kind)?),
            (Some(id), false) => {
                self.backend.release(id)?;
                *assertion_id = None;
            }
            _ => {}
        }
        Ok(assertion_id.is_some())
    }
}

impl Drop for KeepAwakeState {
    fn drop(&mut self) {
        let _ = self.release_all();
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use core_foundation::{base::TCFType, string::CFString};

    type IOPMAssertionID = u32;
    type IOPMAssertionLevel = u32;
    type IOReturn = i32;

    const ASSERTION_LEVEL_ON: IOPMAssertionLevel = 255;
    const IO_RETURN_SUCCESS: IOReturn = 0;

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPMAssertionCreateWithName(
            assertion_type: core_foundation::string::CFStringRef,
            assertion_level: IOPMAssertionLevel,
            assertion_name: core_foundation::string::CFStringRef,
            assertion_id: *mut IOPMAssertionID,
        ) -> IOReturn;
        fn IOPMAssertionRelease(assertion_id: IOPMAssertionID) -> IOReturn;
    }

    pub(super) fn acquire(kind: super::AssertionKind) -> Result<IOPMAssertionID, String> {
        let assertion_type = CFString::new(kind.assertion_type());
        let assertion_name = CFString::new(kind.name());
        let mut assertion_id = 0;
        let result = unsafe {
            IOPMAssertionCreateWithName(
                assertion_type.as_concrete_TypeRef(),
                ASSERTION_LEVEL_ON,
                assertion_name.as_concrete_TypeRef(),
                &mut assertion_id,
            )
        };

        if result == IO_RETURN_SUCCESS {
            Ok(assertion_id)
        } else {
            Err(format!(
                "Failed to acquire {} keep-awake assertion ({result})",
                kind.assertion_type()
            ))
        }
    }

    pub(super) fn release(assertion_id: IOPMAssertionID) -> Result<(), String> {
        let result = unsafe { IOPMAssertionRelease(assertion_id) };
        if result == IO_RETURN_SUCCESS {
            Ok(())
        } else {
            Err(format!("Failed to release keep-awake assertion ({result})"))
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    pub(super) fn acquire(_kind: super::AssertionKind) -> Result<u32, String> {
        Err("Keep awake is available only on macOS".to_string())
    }

    pub(super) fn release(_assertion_id: u32) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{cell::RefCell, rc::Rc};

    #[derive(Default)]
    struct MockAssertions {
        acquired: Vec<AssertionKind>,
        released: Vec<u32>,
        failing_release: Option<u32>,
    }

    impl AssertionBackend for Rc<RefCell<MockAssertions>> {
        fn acquire(&self, kind: AssertionKind) -> Result<u32, String> {
            let mut state = self.borrow_mut();
            state.acquired.push(kind);
            Ok(state.acquired.len() as u32)
        }

        fn release(&self, assertion_id: u32) -> Result<(), String> {
            let mut state = self.borrow_mut();
            state.released.push(assertion_id);
            if state.failing_release == Some(assertion_id) {
                return Err("Mock release failed".to_owned());
            }
            Ok(())
        }
    }

    pub(crate) fn mock_idle_assertions() -> KeepAwakeState {
        KeepAwakeState::new(Box::new(Rc::new(RefCell::new(MockAssertions::default()))))
    }

    #[test]
    fn idle_assertions_are_independent_idempotent_and_clean_up_on_drop() {
        let mock = Rc::new(RefCell::new(MockAssertions::default()));
        let state = KeepAwakeState::new(Box::new(mock.clone()));
        assert_eq!(state.set_display_active(true), Ok(true));
        assert_eq!(state.set_display_active(true), Ok(true));
        assert_eq!(state.set_system_active(true), Ok(true));
        assert_eq!(state.set_display_active(false), Ok(false));
        assert_eq!(state.set_display_active(false), Ok(false));
        assert_eq!(
            state.status(),
            IdleAwakeStatus {
                display: false,
                system: true
            }
        );
        assert_eq!(
            mock.borrow().acquired,
            [AssertionKind::Display, AssertionKind::System]
        );
        assert_eq!(mock.borrow().released, [1]);
        drop(state);
        assert_eq!(mock.borrow().released, [1, 2]);
    }

    #[test]
    fn failure_releasing_one_assertion_preserves_its_id_and_still_releases_the_other() {
        let mock = Rc::new(RefCell::new(MockAssertions::default()));
        let state = KeepAwakeState::new(Box::new(mock.clone()));
        state.set_display_active(true).unwrap();
        state.set_system_active(true).unwrap();
        mock.borrow_mut().failing_release = Some(1);
        assert!(state.release_all().is_err());
        assert_eq!(
            state.status(),
            IdleAwakeStatus {
                display: true,
                system: false
            }
        );
        mock.borrow_mut().failing_release = None;
        assert_eq!(state.release_all(), Ok(()));
        assert_eq!(state.status(), IdleAwakeStatus::default());
        assert_eq!(mock.borrow().released, [1, 2, 1]);
    }

    #[test]
    fn defaults_migration_and_agent_policy_follow_each_controls_own_mode() {
        use KeepAwakeMode::*;
        assert_eq!(KeepAwakeMode::from_display_preferences(None, None), Off);
        assert_eq!(
            KeepAwakeMode::from_display_preferences(None, Some("true")),
            Agent
        );
        assert_eq!(
            KeepAwakeMode::from_display_preferences(Some("invalid"), Some("true")),
            Off
        );
        assert_eq!(KeepAwakeMode::from_system_preference(None), Agent);
        assert_eq!(KeepAwakeMode::from_system_preference(Some("invalid")), Off);
        assert_eq!(KeepAwakeMode::from_system_preference(Some("on")), On);
        assert!(On.should_assert(false));
        assert!(!Off.should_assert(true));
        assert!(Agent.should_assert(true));
        assert!(!Agent.should_assert(false));
        assert_eq!(
            AssertionKind::Display.assertion_type(),
            "PreventUserIdleDisplaySleep"
        );
        assert_eq!(
            AssertionKind::System.assertion_type(),
            "PreventUserIdleSystemSleep"
        );
    }
}
