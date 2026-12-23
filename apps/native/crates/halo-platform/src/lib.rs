use std::cell::{Cell, OnceCell};

use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSEvent, NSEventModifierFlags, NSEventType, NSPanel, NSResponder,
    NSScreen, NSStatusWindowLevel, NSWindow, NSWindowAnimationBehavior, NSWindowCollectionBehavior,
    NSWindowStyleMask,
};
use objc2_foundation::{NSNumber, NSObject, NSPoint, NSRect, NSSize, ns_string};

#[derive(Clone, Debug, PartialEq)]
pub struct Display {
    pub id: u32,
    pub name: String,
    pub frame: NSRect,
    pub visible_frame: NSRect,
    pub scale: f64,
    pub notch_width: f64,
    pub notch_height: f64,
    pub has_hardware_notch: bool,
}

impl Display {
    pub fn fingerprint(&self) -> String {
        format!(
            "{}|{:.0}x{:.0}|{:.3}",
            self.name,
            self.frame.size.width * self.scale,
            self.frame.size.height * self.scale,
            self.scale
        )
    }

    pub fn notch_frame(&self, width: f64, height: f64) -> NSRect {
        let width = width.min(self.frame.size.width);
        let height = height.min(self.frame.size.height);
        let x = self.frame.origin.x + (self.frame.size.width - width) / 2.0;
        NSRect::new(
            NSPoint::new(x, self.frame.origin.y + self.frame.size.height - height),
            NSSize::new(width, height),
        )
    }

    pub fn pet_frame(&self, width: f64, height: f64) -> NSRect {
        let visible = self.visible_frame;
        let width = width.min(visible.size.width);
        let height = height.min(visible.size.height);
        NSRect::new(
            NSPoint::new(
                visible.origin.x + (visible.size.width - width - 20.0).max(0.0),
                visible.origin.y + 20.0_f64.min(visible.size.height - height),
            ),
            NSSize::new(width, height),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayPreference {
    pub id: u32,
    pub fingerprint: Option<String>,
}

pub fn displays(mtm: MainThreadMarker) -> Vec<Display> {
    NSScreen::screens(mtm)
        .iter()
        .filter_map(|screen| {
            let description = screen.deviceDescription();
            let number = description.objectForKey(ns_string!("NSScreenNumber"))?;
            let number = number.downcast::<NSNumber>().ok()?;
            let frame = screen.frame();
            let visible_frame = screen.visibleFrame();
            let hardware = if objc2::available!(macos = 12.0) {
                let top = screen.safeAreaInsets().top;
                (top > 0.0).then(|| {
                    let left = screen.auxiliaryTopLeftArea().size.width;
                    let right = screen.auxiliaryTopRightArea().size.width;
                    (top, left + right)
                })
            } else {
                None
            };
            let (notch_width, notch_height) = notch_size(frame, visible_frame, hardware);
            Some(Display {
                id: number.unsignedIntValue(),
                name: if objc2::available!(macos = 10.15) {
                    screen.localizedName().to_string()
                } else {
                    format!("Display {}", number.unsignedIntValue())
                },
                frame,
                visible_frame,
                scale: screen.backingScaleFactor(),
                notch_width,
                notch_height,
                has_hardware_notch: hardware.is_some(),
            })
        })
        .collect()
}

fn notch_size(frame: NSRect, visible: NSRect, hardware: Option<(f64, f64)>) -> (f64, f64) {
    if let Some((safe_top, side_width)) = hardware {
        (
            (frame.size.width - side_width + 4.0).clamp(160.0, 260.0),
            safe_top,
        )
    } else {
        let menu_height =
            frame.origin.y + frame.size.height - visible.origin.y - visible.size.height;
        (184.0, menu_height.clamp(28.0, 40.0))
    }
}

pub fn resolve_display<'a>(
    screens: &'a [Display],
    preference: Option<&DisplayPreference>,
) -> Option<(&'a Display, bool)> {
    let primary = screens.first()?;
    let Some(preference) = preference else {
        return Some((primary, false));
    };
    let matching = screens
        .iter()
        .find(|screen| screen.id == preference.id)
        .or_else(|| {
            let fingerprint = preference.fingerprint.as_ref()?;
            screens
                .iter()
                .find(|screen| screen.fingerprint() == *fingerprint)
        });
    Some(matching.map_or((primary, true), |screen| (screen, false)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelKey {
    Escape,
    Tab { backward: bool },
    Activate,
    PreviousTab,
    NextTab,
    FirstTab,
    LastTab,
}

type KeyHandler = Box<dyn Fn(PanelKey) -> bool>;
type PointerClick = Box<dyn Fn(NSPoint)>;

#[derive(Default)]
#[doc(hidden)]
pub struct PanelState {
    allows_key: Cell<bool>,
    on_key: OnceCell<KeyHandler>,
    on_click: OnceCell<PointerClick>,
}

define_class!(
    // SAFETY: AppKit NSPanel subclass, with its key permission confined to the main thread.
    #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloOverlayPanel"]
    #[ivars = PanelState]
    pub struct OverlayPanel;

    impl OverlayPanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            self.ivars().allows_key.get()
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main(&self) -> bool {
            false
        }

        #[unsafe(method(sendEvent:))]
        fn send_event(&self, event: &NSEvent) {
            if self.isKeyWindow() && event.r#type() == NSEventType::KeyDown {
                let modifiers = event.modifierFlags();
                let shortcut = modifiers.intersects(
                    NSEventModifierFlags::Command | NSEventModifierFlags::Control | NSEventModifierFlags::Option,
                );
                let key = match event.keyCode() {
                    53 => Some(PanelKey::Escape),
                    48 if !shortcut => Some(PanelKey::Tab {
                        backward: modifiers.contains(NSEventModifierFlags::Shift),
                    }),
                    123 if !shortcut => Some(PanelKey::PreviousTab),
                    124 if !shortcut => Some(PanelKey::NextTab),
                    115 if !shortcut => Some(PanelKey::FirstTab),
                    119 if !shortcut => Some(PanelKey::LastTab),
                    36 | 49 | 76 if !shortcut && !event.isARepeat() => Some(PanelKey::Activate),
                    _ => None,
                };
                if let (Some(key), Some(handler)) = (key, self.ivars().on_key.get())
                    && handler(key)
                {
                    return;
                }
            }
            if event.r#type() == NSEventType::LeftMouseDown
                && let Some(handler) = self.ivars().on_click.get()
            {
                handler(event.locationInWindow());
            }
            // SAFETY: Forward this unchanged AppKit event to NSPanel.
            unsafe { msg_send![super(self), sendEvent: event] }
        }
    }
);

impl OverlayPanel {
    pub fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(PanelState::default());
        // SAFETY: Preserve the nonactivating mask from initialization; all calls are main-thread.
        let panel: Retained<Self> = unsafe {
            msg_send![super(this), initWithContentRect: frame,
                styleMask: NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
                backing: NSBackingStoreType::Buffered, defer: false]
        };
        // SAFETY: Rust owns the panel and keeps its retained reference through close.
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        panel.setHasShadow(false);
        panel.setHidesOnDeactivate(false);
        panel.setAnimationBehavior(NSWindowAnimationBehavior::None);
        panel.setBecomesKeyOnlyIfNeeded(true);
        panel.setMovable(false);
        panel.setLevel(NSStatusWindowLevel);
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        panel
    }

    pub fn on_key(&self, handler: impl Fn(PanelKey) -> bool + 'static) {
        assert!(
            self.ivars().on_key.set(Box::new(handler)).is_ok(),
            "Key handler already registered"
        );
    }

    pub fn on_pointer_click(&self, handler: impl Fn(NSPoint) + 'static) {
        assert!(
            self.ivars().on_click.set(Box::new(handler)).is_ok(),
            "Pointer click handler already registered"
        );
    }

    /// Grant keyboard navigation only in response to a deliberate keyboard entry action.
    pub fn begin_keyboard_navigation(&self) {
        self.ivars().allows_key.set(true);
        self.makeKeyWindow();
    }

    pub fn end_keyboard_navigation(&self) {
        self.ivars().allows_key.set(false);
        if self.isKeyWindow() {
            self.resignKeyWindow();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
        NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
    }

    fn display(id: u32, x: f64) -> Display {
        Display {
            id,
            name: format!("Screen {id}"),
            frame: rect(x, -55.0, 800.0, 600.0),
            visible_frame: rect(x, -52.0, 800.0, 567.0),
            scale: 2.0,
            notch_width: 190.0,
            notch_height: 32.0,
            has_hardware_notch: true,
        }
    }

    #[test]
    fn legacy_and_unnotched_displays_use_visible_menu_height() {
        let display = display(7, -800.0);
        assert_eq!(
            notch_size(display.frame, display.visible_frame, None),
            (184.0, 30.0)
        );
        assert_eq!(
            notch_size(display.frame, display.frame, None),
            (184.0, 28.0)
        );
        assert_eq!(
            notch_size(display.frame, display.visible_frame, Some((32.0, 614.0))),
            (190.0, 32.0)
        );
    }

    #[test]
    fn notch_stays_centered_and_pet_stays_visible_on_offset_display() {
        let display = display(7, -800.0);
        assert_eq!(
            display.notch_frame(540.0, 440.0),
            rect(-670.0, 105.0, 540.0, 440.0)
        );
        assert_eq!(
            display.pet_frame(116.0, 88.0),
            rect(-136.0, -32.0, 116.0, 88.0)
        );
        assert_eq!(display.pet_frame(1000.0, 900.0), display.visible_frame);
    }

    #[test]
    fn display_selection_tries_id_then_fingerprint_then_primary() {
        let primary = display(7, 0.0);
        let external = display(9, -800.0);
        let screens = [primary.clone(), external.clone()];
        let mut preference = DisplayPreference {
            id: 9,
            fingerprint: Some(primary.fingerprint()),
        };
        assert_eq!(
            resolve_display(&screens, Some(&preference)),
            Some((&external, false))
        );
        preference.id = 21;
        preference.fingerprint = Some(external.fingerprint());
        assert_eq!(
            resolve_display(&screens, Some(&preference)),
            Some((&external, false))
        );
        preference.fingerprint = None;
        assert_eq!(
            resolve_display(&screens, Some(&preference)),
            Some((&primary, true))
        );
        assert!(resolve_display(&[], None).is_none());
    }
}
