//! macOS UserNotifications adapter. Run blocking operations on a shell worker.

use std::sync::{
    Arc, Mutex, MutexGuard,
    atomic::{AtomicU64, Ordering},
};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{NotificationEffect, NotificationOperation, NotificationOutcome};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NotificationPermission {
    NotDetermined,
    Denied,
    Authorized,
    Provisional,
    Ephemeral,
    Unsupported,
}

impl NotificationPermission {
    fn allows_notifications(self) -> bool {
        matches!(self, Self::Authorized | Self::Provisional | Self::Ephemeral)
    }
}

#[derive(Default)]
struct OperationGate {
    latest: AtomicU64,
    exclusive: Mutex<()>,
}

impl OperationGate {
    fn admit(&self, token: u64) -> Result<(), NotificationOutcome> {
        match self.latest.fetch_max(token, Ordering::SeqCst).cmp(&token) {
            std::cmp::Ordering::Less => Ok(()),
            std::cmp::Ordering::Equal => Err(NotificationOutcome::AlreadySubmitted),
            std::cmp::Ordering::Greater => Err(NotificationOutcome::Skipped),
        }
    }

    fn lock(&self, token: u64) -> Result<Option<MutexGuard<'_, ()>>, String> {
        let guard = self
            .exclusive
            .lock()
            .map_err(|_| "Focus notification lock is poisoned")?;
        Ok((self.latest.load(Ordering::SeqCst) == token).then_some(guard))
    }
}

/// Share one instance (or clones of it) across all workers submitting Focus
/// notification effects. Newer tokens supersede obsolete, delayed operations.
#[derive(Clone, Default)]
pub struct NativeNotifications {
    gate: Arc<OperationGate>,
}

impl NativeNotifications {
    /// Call once from the native app's main thread before presenting alerts.
    pub fn initialize_foreground() -> Result<(), String> {
        platform::initialize_foreground()
    }

    pub fn permission_state() -> Result<NotificationPermission, String> {
        platform::permission_state()
    }

    /// Wall time for a shell that does not already provide its own clock.
    pub fn now_ms() -> Result<u64, String> {
        let duration = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| format!("System clock is before the Unix epoch: {error}"))?;
        u64::try_from(duration.as_millis())
            .map_err(|_| "System clock exceeds the supported timestamp range".to_string())
    }

    /// Execute each issued effect at most once. Pass the resulting outcome
    /// and the effect's token back to the controller with a fresh timestamp.
    pub fn execute(&self, effect: &NotificationEffect) -> NotificationOutcome {
        if let Err(outcome) = self.gate.admit(effect.token) {
            return outcome;
        }
        self.execute_current(effect)
            .unwrap_or_else(NotificationOutcome::Failed)
    }

    fn execute_current(&self, effect: &NotificationEffect) -> Result<NotificationOutcome, String> {
        match &effect.operation {
            NotificationOperation::Cancel {
                handoff_deadline_ms,
            } => {
                let Some(_guard) = self.gate.lock(effect.token)? else {
                    return Ok(NotificationOutcome::Skipped);
                };
                if platform::cancel(*handoff_deadline_ms)? {
                    Ok(NotificationOutcome::Cancelled)
                } else {
                    Ok(NotificationOutcome::Skipped)
                }
            }
            NotificationOperation::Schedule {
                request,
                request_permission,
                clear_previous,
            } => {
                if !effect.may_submit_at(Self::now_ms()?) {
                    return Ok(NotificationOutcome::Skipped);
                }
                if *clear_previous {
                    let Some(_guard) = self.gate.lock(effect.token)? else {
                        return Ok(NotificationOutcome::Skipped);
                    };
                    if !effect.may_submit_at(Self::now_ms()?) {
                        return Ok(NotificationOutcome::Skipped);
                    }
                    platform::cancel(None)?;
                }
                let mut permission = platform::permission_state()?;
                if *request_permission && permission == NotificationPermission::NotDetermined {
                    if self.gate.latest.load(Ordering::SeqCst) != effect.token
                        || !effect.may_submit_at(Self::now_ms()?)
                    {
                        return Ok(NotificationOutcome::Skipped);
                    }
                    // Permission can await the user. Keep cancellation unblocked.
                    permission = platform::request_permission()?;
                }
                let Some(_guard) = self.gate.lock(effect.token)? else {
                    return Ok(NotificationOutcome::Skipped);
                };
                if !permission.allows_notifications() {
                    return Err(match permission {
                        NotificationPermission::Denied => {
                            "Notifications are disabled in macOS Settings"
                        }
                        NotificationPermission::NotDetermined => {
                            "Notification permission has not been requested"
                        }
                        _ => "Native macOS notifications are unavailable",
                    }
                    .to_string());
                }
                if platform::schedule(request, effect)? {
                    Ok(NotificationOutcome::Scheduled)
                } else {
                    Ok(NotificationOutcome::Skipped)
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::{ptr::NonNull, sync::mpsc, time::Duration};

    use block2::{DynBlock, RcBlock};
    use objc2::{
        MainThreadMarker, define_class, extern_methods,
        rc::Retained,
        runtime::{NSObject, ProtocolObject},
    };
    use objc2_foundation::{NSArray, NSBundle, NSError, NSObjectProtocol, NSString};
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNAuthorizationStatus, UNMutableNotificationContent,
        UNNotification, UNNotificationPresentationOptions, UNNotificationRequest,
        UNNotificationSettings, UNTimeIntervalNotificationTrigger, UNUserNotificationCenter,
        UNUserNotificationCenterDelegate,
    };

    use super::{NativeNotifications, NotificationPermission};
    use crate::{
        NotificationEffect, NotificationRequest, PET_FALLBACK_DELAY_MS, PET_HANDOFF_WINDOW_MS,
        POMODORO_NOTIFICATION_ID,
    };

    const CALLBACK_TIMEOUT: Duration = Duration::from_secs(10);
    const PERMISSION_TIMEOUT: Duration = Duration::from_secs(5 * 60);

    define_class!(
        #[unsafe(super(NSObject))]
        struct HaloFocusNotificationDelegate;

        unsafe impl NSObjectProtocol for HaloFocusNotificationDelegate {}

        unsafe impl UNUserNotificationCenterDelegate for HaloFocusNotificationDelegate {
            #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
            fn will_present_notification(
                &self,
                _center: &UNUserNotificationCenter,
                _notification: &UNNotification,
                completion_handler: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
            ) {
                #[allow(deprecated)]
                completion_handler.call((UNNotificationPresentationOptions::Alert,));
            }
        }
    );

    impl HaloFocusNotificationDelegate {
        extern_methods!(
            #[unsafe(method(new))]
            fn new() -> Retained<Self>;
        );
    }

    thread_local! {
        static DELEGATE: Retained<HaloFocusNotificationDelegate> = HaloFocusNotificationDelegate::new();
    }

    pub fn initialize_foreground() -> Result<(), String> {
        if MainThreadMarker::new().is_none() {
            return Err("Initialize Focus notifications from the main thread".to_string());
        }
        let center = notification_center()?;
        DELEGATE.with(|delegate| {
            center.setDelegate(Some(ProtocolObject::from_ref(&**delegate)));
        });
        Ok(())
    }

    pub fn permission_state() -> Result<NotificationPermission, String> {
        let center = notification_center()?;
        let (sender, receiver) = mpsc::channel();
        let completion = RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
            // Apple supplies a live settings object during this callback.
            let status = unsafe { settings.as_ref() }.authorizationStatus();
            let permission = match status {
                UNAuthorizationStatus::NotDetermined => NotificationPermission::NotDetermined,
                UNAuthorizationStatus::Denied => NotificationPermission::Denied,
                UNAuthorizationStatus::Authorized => NotificationPermission::Authorized,
                UNAuthorizationStatus::Provisional => NotificationPermission::Provisional,
                UNAuthorizationStatus::Ephemeral => NotificationPermission::Ephemeral,
                _ => NotificationPermission::Unsupported,
            };
            let _ = sender.send(permission);
        });
        center.getNotificationSettingsWithCompletionHandler(&completion);
        receiver
            .recv_timeout(CALLBACK_TIMEOUT)
            .map_err(|_| "Timed out reading macOS notification settings".to_string())
    }

    pub fn request_permission() -> Result<NotificationPermission, String> {
        let center = notification_center()?;
        let (sender, receiver) = mpsc::channel();
        let completion = RcBlock::new(move |_granted, error: *mut NSError| {
            let _ = sender.send(callback_result(error));
        });
        center.requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert,
            &completion,
        );
        receiver
            .recv_timeout(PERMISSION_TIMEOUT)
            .map_err(|_| "Timed out requesting macOS notification permission".to_string())??;
        permission_state()
    }

    pub fn schedule(
        request: &NotificationRequest,
        effect: &NotificationEffect,
    ) -> Result<bool, String> {
        let center = notification_center()?;
        let now = NativeNotifications::now_ms()?;
        let delay_ms = request.deadline_ms.saturating_sub(now);
        if !effect.may_submit_at(now) || delay_ms == 0 {
            return Ok(false);
        }
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(request.title));
        content.setBody(&NSString::from_str(request.body));
        let trigger = UNTimeIntervalNotificationTrigger::triggerWithTimeInterval_repeats(
            delay_ms as f64 / 1_000.0,
            false,
        );
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(POMODORO_NOTIFICATION_ID),
            &content,
            Some(&trigger),
        );

        let (sender, receiver) = mpsc::channel();
        let completion = RcBlock::new(move |error: *mut NSError| {
            let _ = sender.send(callback_result(error));
        });
        if !effect.may_submit_at(NativeNotifications::now_ms()?) {
            return Ok(false);
        }
        center.addNotificationRequest_withCompletionHandler(&request, Some(&completion));
        receiver
            .recv_timeout(CALLBACK_TIMEOUT)
            .map_err(|_| "Timed out scheduling the macOS notification".to_string())??;
        Ok(true)
    }

    pub fn cancel(handoff_deadline: Option<u64>) -> Result<bool, String> {
        let identifier = NSString::from_str(POMODORO_NOTIFICATION_ID);
        let identifiers = NSArray::from_retained_slice(&[identifier]);
        let center = notification_center()?;
        if let Some(deadline) = handoff_deadline
            && NativeNotifications::now_ms()? >= deadline
        {
            return Ok(false);
        }
        center.removePendingNotificationRequestsWithIdentifiers(&identifiers);
        let Some(handoff_deadline) = handoff_deadline else {
            center.removeDeliveredNotificationsWithIdentifiers(&identifiers);
            return Ok(true);
        };

        // Wait for a pending-requests read to confirm the stable request is
        // gone before the controller grants the Pet ownership of delivery.
        let (sender, receiver) = mpsc::channel();
        let completion = RcBlock::new(move |requests: NonNull<NSArray<UNNotificationRequest>>| {
            // Apple supplies a live array during this callback, and the
            // stable identifier is owned by its request while examined.
            let pending = unsafe { requests.as_ref() }
                .to_vec()
                .iter()
                .any(|request| request.identifier().to_string() == POMODORO_NOTIFICATION_ID);
            let _ = sender.send(pending);
        });
        center.getPendingNotificationRequestsWithCompletionHandler(&completion);
        match receiver.recv_timeout(CALLBACK_TIMEOUT) {
            Ok(false) => {
                // Once the original alert could have fired, a missing
                // pending request no longer proves it was suppressed.
                let original_deadline =
                    handoff_deadline.saturating_add(PET_FALLBACK_DELAY_MS - PET_HANDOFF_WINDOW_MS);
                Ok(NativeNotifications::now_ms()? < original_deadline)
            }
            Ok(true) => {
                Err("Pomodoro notification is still pending after cancellation".to_string())
            }
            Err(_) => Err("Timed out confirming Pomodoro notification cancellation".to_string()),
        }
    }

    fn callback_result(error: *mut NSError) -> Result<(), String> {
        if error.is_null() {
            Ok(())
        } else {
            // Apple supplies a live NSError during this callback.
            Err(unsafe { &*error }.localizedDescription().to_string())
        }
    }

    fn notification_center() -> Result<Retained<UNUserNotificationCenter>, String> {
        if NSBundle::mainBundle().bundleIdentifier().is_none() {
            return Err("macOS notifications require an application bundle identifier".to_string());
        }
        Ok(UNUserNotificationCenter::currentNotificationCenter())
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use super::NotificationPermission;
    use crate::{NotificationEffect, NotificationRequest};

    pub fn initialize_foreground() -> Result<(), String> {
        Ok(())
    }

    pub fn permission_state() -> Result<NotificationPermission, String> {
        Ok(NotificationPermission::Unsupported)
    }

    pub fn request_permission() -> Result<NotificationPermission, String> {
        permission_state()
    }

    pub fn schedule(_: &NotificationRequest, _: &NotificationEffect) -> Result<bool, String> {
        Err("Native macOS notifications are unavailable".to_string())
    }

    pub fn cancel(_: Option<u64>) -> Result<bool, String> {
        Err("Native macOS notifications are unavailable".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NotificationRequest;

    #[test]
    fn gate_rejects_out_of_order_or_repeated_effects() {
        let gate = OperationGate::default();
        assert_eq!(gate.admit(2), Ok(()));
        assert_eq!(gate.admit(3), Ok(()));
        assert_eq!(gate.admit(1), Err(NotificationOutcome::Skipped));
        assert_eq!(gate.admit(3), Err(NotificationOutcome::AlreadySubmitted));
        assert!(gate.lock(2).unwrap().is_none());
        assert!(gate.lock(3).unwrap().is_some());
    }

    #[test]
    fn native_worker_drops_a_delayed_running_request_after_the_phase_deadline() {
        let effect = NotificationEffect {
            token: 1,
            operation: NotificationOperation::Schedule {
                request: NotificationRequest {
                    deadline_ms: u64::MAX,
                    title: "Focus complete",
                    body: "Short break ready",
                },
                request_permission: false,
                clear_previous: false,
            },
            schedule_before_ms: Some(1),
        };
        assert_eq!(
            NativeNotifications::default().execute(&effect),
            NotificationOutcome::Skipped
        );
    }
}
