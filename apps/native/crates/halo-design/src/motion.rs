//! Shared spring physics, easing curves, and zero-idle-CPU Core Animation helpers.
//!
//! All animations automatically become instant no-ops when macOS Reduce Motion or
//! Low Power Mode is active so Agent Halo stays crisp, calm, and battery-lean.

/// Spring expand duration for the Dynamic Island / notch shell.
pub const DURATION_EXPAND_MS: u64 = 300;
/// Crisp ease-out collapse duration for returning to the resting notch pill.
pub const DURATION_COLLAPSE_MS: u64 = 185;
/// Morph duration for tab switches, resize transitions, and ambient wing changes.
pub const DURATION_MORPH_MS: u64 = 220;
/// Subtle GPU-composited reveal duration for mounted views and state transitions.
pub const DURATION_FADE_SECS: f64 = 0.15;

/// Normalized lightly-underdamped analytical spring (`zeta = 0.80`, `omega = 13.5`)
/// with exact endpoints (`0.0` at `<= 0.0`, `1.0` at `>= 1.0`) and ~1.5% settle overshoot.
pub fn spring_expand(t: f64) -> f64 {
    if t <= 0.0 || !t.is_finite() {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let raw = |u: f64| {
        let zeta = 0.80_f64;
        let omega = 13.5_f64;
        let damp = (1.0 - zeta * zeta).sqrt();
        let omega_d = omega * damp;
        1.0 - (-zeta * omega * u).exp()
            * ((omega_d * u).cos() + (zeta / damp) * (omega_d * u).sin())
    };
    raw(t) / raw(1.0)
}

/// Crisp quartic ease-out curve for collapsing back into the notch.
pub fn ease_collapse(t: f64) -> f64 {
    if !t.is_finite() {
        return 0.0;
    }
    let clamped = t.clamp(0.0, 1.0);
    1.0 - (1.0 - clamped).powi(4)
}

/// Silky ease-out curve for surface morphs, ambient wings, and sliding dock pills.
pub fn ease_morph(t: f64) -> f64 {
    if !t.is_finite() {
        return 0.0;
    }
    let clamped = t.clamp(0.0, 1.0);
    1.0 - (1.0 - clamped).powf(3.5)
}

/// Linear interpolation helper.
pub fn lerp(from: f64, to: f64, t: f64) -> f64 {
    from + (to - from) * t
}

/// True when macOS Reduce Motion or Low Power Mode requests instant transitions.
#[cfg(target_os = "macos")]
pub fn should_reduce_motion() -> bool {
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2::{msg_send, sel};

    // SAFETY: Query `NSWorkspace` and `NSProcessInfo` via runtime dispatch so standalone
    // `halo-design` builds without adding Cargo features or modifying `Cargo.lock`.
    unsafe {
        if objc2::available!(macos = 10.12)
            && let Some(ws_cls) = AnyClass::get(c"NSWorkspace")
        {
            let ws: *mut AnyObject = msg_send![ws_cls, sharedWorkspace];
            if !ws.is_null() {
                let reduce: Bool = msg_send![ws, accessibilityDisplayShouldReduceMotion];
                if reduce.as_bool() {
                    return true;
                }
            }
        }
        if let Some(cls) = AnyClass::get(c"NSProcessInfo") {
            let info: *mut AnyObject = msg_send![cls, processInfo];
            if !info.is_null() {
                let responds: Bool =
                    msg_send![info, respondsToSelector: sel!(isLowPowerModeEnabled)];
                if responds.as_bool() {
                    let low_power: Bool = msg_send![info, isLowPowerModeEnabled];
                    return low_power.as_bool();
                }
            }
        }
    }
    false
}

/// Attach a `MouseEnteredAndExited | ActiveAlways | InVisibleRect` `NSTrackingArea`
/// via runtime dispatch so callers avoid extra `objc2-app-kit` feature flags.
#[cfg(target_os = "macos")]
pub fn attach_hover_tracking(view: &objc2_app_kit::NSView) {
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::NSRect;

    const OPTIONS: usize = 0x01 | 0x80 | 0x200; // MouseEnteredAndExited | ActiveAlways | InVisibleRect
    let Some(cls) = AnyClass::get(c"NSTrackingArea") else {
        return;
    };
    // SAFETY: Standard AppKit `NSTrackingArea` creation with weak/unretained `owner = view`
    // and immediate `Retained::from_raw` cleanup after `addTrackingArea:` retains it.
    unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        if alloc.is_null() {
            return;
        }
        let raw: *mut AnyObject = msg_send![
            alloc,
            initWithRect: NSRect::ZERO,
            options: OPTIONS,
            owner: view,
            userInfo: std::ptr::null::<AnyObject>()
        ];
        if let Some(area) = Retained::from_raw(raw) {
            let _: () = msg_send![view, addTrackingArea: &*area];
        }
    }
}

/// Attach a fire-and-forget GPU-composited fade + tiny vertical slide to `view.layer`.
///
/// Never mutates `view.alphaValue()`, `layer.opacity`, or `view.frame()`, so offscreen
/// captures, smoke assertions, and accessibility always observe settled final geometry.
#[cfg(target_os = "macos")]
pub fn animate_layer_reveal(view: &objc2_app_kit::NSView, dy: f64, duration_secs: f64) {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2_foundation::{NSArray, NSString};

    if should_reduce_motion() || !duration_secs.is_finite() || duration_secs <= 0.0 {
        return;
    }
    // SAFETY: Query `-[NSView window]` via runtime dispatch so standalone `halo-design`
    // does not require the `NSWindow` feature on `objc2-app-kit`.
    let window: *mut AnyObject = unsafe { msg_send![view, window] };
    if window.is_null() {
        return;
    }
    view.setWantsLayer(true);
    let (Some(basic_cls), Some(group_cls), Some(timing_cls), Some(num_cls)) = (
        AnyClass::get(c"CABasicAnimation"),
        AnyClass::get(c"CAAnimationGroup"),
        AnyClass::get(c"CAMediaTimingFunction"),
        AnyClass::get(c"NSNumber"),
    ) else {
        return;
    };
    // SAFETY: Standard Core Animation runtime calls on the AppKit main thread using
    // autoreleased convenience constructors; pointers are null-checked before use.
    unsafe {
        let layer: *mut AnyObject = msg_send![view, layer];
        if layer.is_null() {
            return;
        }
        let opacity_key = NSString::from_str("opacity");
        let fade: *mut AnyObject = msg_send![basic_cls, animationWithKeyPath: &*opacity_key];
        let zero: *mut AnyObject = msg_send![num_cls, numberWithDouble: 0.0_f64];
        let one: *mut AnyObject = msg_send![num_cls, numberWithDouble: 1.0_f64];
        if fade.is_null() || zero.is_null() || one.is_null() {
            return;
        }
        let _: () = msg_send![fade, setFromValue: zero];
        let _: () = msg_send![fade, setToValue: one];

        let group: *mut AnyObject = msg_send![group_cls, animation];
        if group.is_null() {
            return;
        }
        let timing_name = NSString::from_str("easeOut");
        let timing: *mut AnyObject = msg_send![timing_cls, functionWithName: &*timing_name];
        let _: () = msg_send![group, setDuration: duration_secs];
        let fill_mode = NSString::from_str("backwards");
        let _: () = msg_send![group, setFillMode: &*fill_mode];
        let _: () = msg_send![group, setRemovedOnCompletion: Bool::YES];
        if !timing.is_null() {
            let _: () = msg_send![group, setTimingFunction: timing];
        }

        let animations = if dy.is_finite() && dy.abs() > 0.01 {
            let move_key = NSString::from_str("transform.translation.y");
            let slide: *mut AnyObject = msg_send![basic_cls, animationWithKeyPath: &*move_key];
            let from_y: *mut AnyObject = msg_send![num_cls, numberWithDouble: dy];
            if !slide.is_null() && !from_y.is_null() {
                let _: () = msg_send![slide, setFromValue: from_y];
                let _: () = msg_send![slide, setToValue: zero];
                NSArray::from_slice(&[&*fade, &*slide])
            } else {
                NSArray::from_slice(&[&*fade])
            }
        } else {
            NSArray::from_slice(&[&*fade])
        };
        let _: () = msg_send![group, setAnimations: &*animations];
        let anim_key = NSString::from_str("agentHaloReveal");
        let _: () = msg_send![layer, addAnimation: group, forKey: &*anim_key];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_and_easings_have_exact_endpoints_and_bounds() {
        assert_eq!(spring_expand(-0.5), 0.0);
        assert_eq!(spring_expand(0.0), 0.0);
        assert_eq!(spring_expand(1.0), 1.0);
        assert_eq!(spring_expand(1.5), 1.0);
        assert_eq!(spring_expand(f64::NAN), 0.0);

        assert_eq!(ease_collapse(-1.0), 0.0);
        assert_eq!(ease_collapse(0.0), 0.0);
        assert_eq!(ease_collapse(1.0), 1.0);
        assert_eq!(ease_collapse(2.0), 1.0);
        assert_eq!(ease_collapse(f64::NAN), 0.0);

        assert_eq!(ease_morph(-1.0), 0.0);
        assert_eq!(ease_morph(0.0), 0.0);
        assert_eq!(ease_morph(1.0), 1.0);
        assert_eq!(ease_morph(2.0), 1.0);
        assert_eq!(ease_morph(f64::NAN), 0.0);

        let mut max_spring = 0.0_f64;
        let mut prev_collapse = 0.0_f64;
        let mut prev_morph = 0.0_f64;
        for step in 1..=100 {
            let t = step as f64 / 100.0;
            let s = spring_expand(t);
            let c = ease_collapse(t);
            let m = ease_morph(t);
            assert!(s.is_finite() && c.is_finite() && m.is_finite());
            max_spring = max_spring.max(s);
            assert!(c >= prev_collapse && c <= 1.0);
            assert!(m >= prev_morph && m <= 1.0);
            prev_collapse = c;
            prev_morph = m;
        }
        assert!(
            max_spring > 1.0 && max_spring <= 1.03,
            "expected subtle organic overshoot, got {max_spring}"
        );
        assert!(spring_expand(0.25) > spring_expand(0.10));
        assert!((lerp(10.0, 20.0, 0.25) - 12.5).abs() < 1e-9);
    }
}
