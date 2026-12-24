use std::cell::{Cell, OnceCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use halo_ui::{Action, Surface};
use objc2::rc::Retained;
use objc2::{MainThreadMarker, Message, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSControlStateValueOff, NSControlStateValueOn, NSTextField, NSView,
};

use super::{button_id, click, mounted};
use crate::product::Product;
use crate::shell::{Shell, timer};

const COMPLETION_PET: &str = "setup-completion-pet";
const FINISH_DYNAMIC: &str = "setup-finish-dynamic-glass";
const FINISH_OLED: &str = "setup-finish-oled-black";
const FIRST_DIVIDER: &str = "Resize Codex and Antigravity cards";
const SECOND_DIVIDER: &str = "Resize Antigravity and Claude Code cards";

pub(super) fn edit_usage(root: &NSView) -> Result<(), String> {
    click(&*button_id(root, "Settings")?);
    let cursor = button_id(root, "Cursor")?;
    if cursor.state() != NSControlStateValueOn {
        return Err("Fresh Usage did not show Cursor by default".into());
    }
    click(&cursor);
    click(&*button_id(root, "Back to Usage")?);
    let divider = named_view(root, FIRST_DIVIDER)?;
    // SAFETY: This is the mounted Usage divider, whose native accessibility increment
    // action adjusts the same weights as arrow-key and mouse input.
    if !unsafe { msg_send![&divider, accessibilityPerformIncrement] } {
        return Err("Usage divider did not accept the native increment".into());
    }
    Ok(())
}

pub(super) fn edit_setup_finish(root: &NSView) -> Result<(), String> {
    if button_id(root, FINISH_OLED)?.state() != NSControlStateValueOn {
        return Err("Fresh Setup did not default Shell finish to OLED Black".into());
    }
    click(&*button_id(root, FINISH_DYNAMIC)?);
    check_setup_finish(root)
}

pub(super) fn check_setup_finish(root: &NSView) -> Result<(), String> {
    if button_id(root, FINISH_DYNAMIC)?.state() != NSControlStateValueOn
        || button_id(root, FINISH_OLED)?.state() != NSControlStateValueOff
    {
        return Err("Remounted Setup did not restore Dynamic Glass Shell finish preference".into());
    }
    Ok(())
}

pub(super) fn edit_setup(root: &NSView) -> Result<(), String> {
    let button = button_id(root, COMPLETION_PET)?;
    if button.state() != NSControlStateValueOn {
        return Err("Fresh Setup did not enable the completion Pet by default".into());
    }
    click(&button);
    check_setup(root)
}

pub(super) fn check_usage(root: &NSView, product: &Product) -> Result<(), String> {
    let first = named_view(root, FIRST_DIVIDER)?.frame();
    let second = named_view(root, SECOND_DIVIDER)?.frame();
    let second_width = second.origin.x - first.origin.x - first.size.width;
    if first.origin.x <= second_width + 4.0 {
        return Err("Restored native Usage cards lost the divider edit".into());
    }
    let live = product.usage_preferences();
    let saved = product.persisted_usage_preferences()?;
    if live.usage_visible != [true, true, true, false]
        || live.usage_visible != saved.usage_visible
        || live
            .usage_widths
            .iter()
            .zip(saved.usage_widths)
            .any(|(live, saved)| (*live - saved).abs() > 1e-9)
    {
        return Err("Usage visibility or rendered widths differ from saved values".into());
    }
    if product.persisted_usage_count() != 4 || fixture_labels(root) != 3 {
        return Err("Usage did not render the three visible saved snapshots".into());
    }
    click(&*button_id(root, "Settings")?);
    let hidden = button_id(root, "Cursor")?.state() == NSControlStateValueOff;
    click(&*button_id(root, "Back to Usage")?);
    if !hidden {
        return Err("Remounted Usage settings did not show Cursor as hidden".into());
    }
    Ok(())
}

pub(super) fn check_setup(root: &NSView) -> Result<(), String> {
    if button_id(root, COMPLETION_PET)?.state() != NSControlStateValueOff {
        return Err("Remounted Setup did not restore its completion Pet preference".into());
    }
    Ok(())
}

pub(super) fn verify_reopened(
    mtm: MainThreadMarker,
    shell: &Rc<Shell>,
    product: Rc<Product>,
    outcome: Rc<OnceCell<Result<(), String>>>,
) {
    let phase = Cell::new(0);
    let last = Cell::new(Instant::now());
    let shell = shell.clone();
    shell.handle(Action::Select(Surface::Usage));
    timer(0.1, true, move |timer| {
        if last.get().elapsed() < Duration::from_millis(420) {
            return;
        }
        if phase.get() == 0 {
            let result = mounted(&shell, Surface::Usage).and_then(|root| {
                check_usage(&root, &product)?;
                click(&*button_id(&root, "Settings")?);
                click(&*button_id(&root, "Cursor")?);
                click(&*button_id(&root, "Back to Usage")?);
                if fixture_labels(&root) != 4 {
                    return Err(
                        "Relaunch did not restore the hidden provider's cached snapshot".into(),
                    );
                }
                Ok(())
            });
            if result.is_ok() {
                shell.handle(Action::Select(Surface::Setup));
                phase.set(1);
                last.set(Instant::now());
                return;
            }
            outcome.set(result).ok();
        } else {
            let result = mounted(&shell, Surface::Setup).and_then(|root| {
                click(&*button_id(&root, "setup-display")?);
                check_setup_finish(&root)?;
                click(&*button_id(&root, "setup-pet")?);
                check_setup(&root)
            });
            if result.is_ok() {
                println!(
                    "PASS fresh AppKit process {} restored Usage visibility, widths, all four cached snapshots, Shell finish, and Setup preference",
                    std::process::id()
                );
            }
            outcome.set(result).ok();
        }
        timer.invalidate();
        crate::stop_product(mtm, &product);
    });
}

fn named_view(root: &NSView, id: &str) -> Result<Retained<NSView>, String> {
    fn find(view: &NSView, id: &str) -> Option<Retained<NSView>> {
        if view.isHiddenOrHasHiddenAncestor() {
            return None;
        }
        if view
            .accessibilityIdentifier()
            .is_some_and(|name| name.to_string() == id)
        {
            return Some(view.retain());
        }
        view.subviews().iter().find_map(|child| find(&child, id))
    }
    find(root, id).ok_or_else(|| format!("Missing native Usage divider {id}"))
}

fn fixture_labels(view: &NSView) -> usize {
    if view.isHiddenOrHasHiddenAncestor() {
        return 0;
    }
    if let Some(text) = view.downcast_ref::<NSTextField>() {
        return usize::from(text.stringValue().to_string() == "Smoke fixture");
    }
    view.subviews()
        .iter()
        .map(|child| fixture_labels(&child))
        .sum()
}
