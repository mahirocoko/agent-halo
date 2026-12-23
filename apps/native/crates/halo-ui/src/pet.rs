use std::rc::Rc;

use objc2::rc::Retained;
use objc2::{AnyThread, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAccessibility, NSFontWeightMedium, NSImage, NSImageView, NSTextAlignment, NSView,
};
use objc2_foundation::{NSData, NSRect, NSSize, ns_string};

use crate::{
    Action, PetPurpose,
    views::{ActionButton, Canvas, attach, clear, color, label, rect, round_rect},
};

pub struct PetView {
    root: Retained<Canvas>,
    image: Retained<NSImageView>,
    focus: Retained<ActionButton>,
    close: Retained<ActionButton>,
}

impl PetView {
    pub const SIZE: NSSize = NSSize::new(116.0, 88.0);

    pub fn new(mtm: MainThreadMarker, action: Rc<dyn Fn(Action)>) -> Self {
        let root = Canvas::new(mtm, NSRect::ZERO, None);
        let focus_action = action.clone();
        let focus = ActionButton::new(mtm, "Open Focus", Some("timer"), move || {
            focus_action(Action::Select(crate::Surface::Focus));
        });
        let close = ActionButton::new(mtm, "Hide Pet", Some("xmark"), move || {
            action(Action::HidePet);
        });
        for button in [&focus, &close] {
            button.tint(Some(&color(0xf2f3f5, 1.0)));
            attach(&root, button);
        }
        let image = NSImageView::initWithFrame(NSImageView::alloc(mtm), NSRect::ZERO);
        let asset = NSData::with_bytes(include_bytes!("../../../resources/haloform-idle.png"));
        let sprite = NSImage::initWithData(NSImage::alloc(), &asset);
        image.setImage(sprite.as_deref());
        image.setAccessibilityElement(true);
        image.setAccessibilityLabel(Some(ns_string!("Haloform")));
        attach(&root, &image);

        if sprite.is_none() {
            // SAFETY: AppKit provides this font weight as a process-lifetime constant.
            let medium = unsafe { NSFontWeightMedium };
            label(
                &root,
                "Haloform",
                rect(18.0, 36.0, 80.0, 18.0),
                12.0,
                medium,
                0xffffff,
                NSTextAlignment::Center,
            );
        }
        Self {
            root,
            image,
            focus,
            close,
        }
    }

    pub fn view(&self) -> &NSView {
        &self.root
    }

    pub fn close_button(&self) -> &ActionButton {
        &self.close
    }

    pub fn apply(&self, size: NSSize, purpose: PetPurpose) {
        self.root.setFrameSize(size);
        let companion = purpose == PetPurpose::Companion;
        self.focus.setHidden(!companion);
        let close_x = size.width - 28.0;
        self.focus.setFrame(rect(4.0, 2.0, 24.0, 24.0));
        self.close.setFrame(rect(close_x, 2.0, 24.0, 24.0));
        let title = if companion {
            ns_string!("Hide Pet")
        } else {
            ns_string!("Close Pet preview")
        };
        self.close.setAccessibilityLabel(Some(title));
        self.close.setToolTip(Some(title));
        let asset_size = size.width.min(size.height).min(78.0);
        self.image.setFrame(rect(
            (size.width - asset_size) / 2.0,
            size.height - asset_size,
            asset_size,
            asset_size,
        ));
        self.root.paint(Box::new(move |bounds| {
            clear(bounds);
            if companion {
                round_rect(rect(4.0, 2.0, 24.0, 24.0), 12.0, 0x171a20, 0.93);
            }
            round_rect(rect(close_x, 2.0, 24.0, 24.0), 12.0, 0x171a20, 0.93);
        }));
    }
}
