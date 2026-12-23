use std::cell::Cell;

use halo_design::{paint as dp, tokens};
use objc2::rc::Retained;
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSBezierPath, NSColor, NSGradient, NSGradientDrawingOptions, NSGraphicsContext, NSResponder,
    NSView,
};
use objc2_foundation::{NSObject, NSPoint, NSRect};

use super::controls::rect;

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloSetupScrollFade"]
    #[ivars = Cell<bool>]
    pub(super) struct ScrollFade;

    impl ScrollFade {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool { true }

        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _: NSPoint) -> *mut NSView { std::ptr::null_mut() }

        #[unsafe(method(drawRect:))]
        fn draw(&self, _: NSRect) {
            let bounds = self.bounds();
            if bounds.size.height <= 4.0 { return; }
            let wide = self.ivars().get();
            let bg = if wide {
                tokens::CARD_BG
            } else {
                tokens::SHELL_BG
            };
            let alpha = if wide {
                tokens::CARD_GLASS_ALPHA * 0.58
            } else {
                tokens::CARD_GLASS_ALPHA * 0.72
            };
            let surface = dp::color(bg, alpha);
            if let Some(gradient) = NSGradient::initWithStartingColor_endingColor(
                NSGradient::alloc(), &surface.colorWithAlphaComponent(0.0), &surface,
            ) {
                NSGraphicsContext::saveGraphicsState_class();
                NSBezierPath::bezierPathWithRect(bounds).addClip();
                gradient.drawFromPoint_toPoint_options(
                    NSPoint::ZERO, NSPoint::new(0.0, bounds.size.height),
                    NSGradientDrawingOptions::empty(),
                );
                NSGraphicsContext::restoreGraphicsState_class();
            }
        }
    }
);

impl ScrollFade {
    pub(super) fn new(mtm: MainThreadMarker) -> Retained<Self> {
        // SAFETY: NSView's designated frame initializer.
        let view: Retained<Self> = unsafe {
            msg_send![super(Self::alloc(mtm).set_ivars(Cell::default())), initWithFrame: NSRect::ZERO]
        };
        view.setHidden(true);
        view
    }

    pub(super) fn place(&self, scroll: NSRect, wide: bool) {
        let height = scroll.size.height.min(22.0);
        self.setFrame(rect(
            scroll.origin.x,
            scroll.origin.y + scroll.size.height - height,
            scroll.size.width,
            height,
        ));
        if self.ivars().replace(wide) != wide {
            self.setNeedsDisplay(true);
        }
    }
}

pub(super) fn ink(alpha: f64) -> Retained<NSColor> {
    dp::color(tokens::INK_PRIMARY, alpha)
}

pub(super) fn muted_ink(alpha: f64) -> Retained<NSColor> {
    dp::color(tokens::INK_SECONDARY, alpha)
}

pub(super) fn inverse_ink(alpha: f64) -> Retained<NSColor> {
    dp::color(tokens::INK_INVERSE, alpha)
}

pub(super) fn inset(bounds: NSRect, amount: f64) -> NSRect {
    dp::inset(bounds, amount)
}

pub(super) fn rounded(bounds: NSRect, radius: f64) -> Retained<NSBezierPath> {
    dp::rounded_path(bounds, radius)
}

pub(super) fn line(points: &[NSPoint; 3], color: &NSColor, width: f64) {
    let path = NSBezierPath::bezierPath();
    path.moveToPoint(points[0]);
    path.lineToPoint(points[1]);
    path.lineToPoint(points[2]);
    path.setLineWidth(width);
    color.setStroke();
    path.stroke();
}

#[derive(PartialEq)]
pub(super) enum Mark {
    Sidebar(NSRect),
    Detail(NSRect),
    Separator(NSRect),
    Confirmation(NSRect),
    ScrollCue(NSRect),
}

impl Mark {
    pub(super) fn draw(&self) {
        match *self {
            Self::Sidebar(bounds) => {
                dp::draw_glass_card(
                    bounds,
                    tokens::RADIUS_CARD,
                    tokens::CARD_SIDEBAR_BG,
                    tokens::CARD_GLASS_ALPHA,
                );
            }
            Self::Detail(bounds) => {
                dp::draw_glass_card(
                    bounds,
                    tokens::RADIUS_CARD,
                    tokens::CARD_BG,
                    tokens::CARD_GLASS_ALPHA,
                );
            }
            Self::Confirmation(bounds) => {
                if bounds.size.width < 2.0 || bounds.size.height < 2.0 {
                    return;
                }
                dp::fill_rounded(bounds, tokens::RADIUS_WELL, tokens::CARD_ELEVATED_BG, 0.88);
                dp::stroke_rounded(
                    bounds,
                    tokens::RADIUS_WELL,
                    tokens::STATUS_DANGER,
                    0.46,
                    1.0,
                );
            }
            Self::Separator(bounds) => {
                dp::color(tokens::BORDER_RGB, 0.07).setFill();
                NSBezierPath::bezierPathWithRect(bounds).fill();
            }
            Self::ScrollCue(bounds) => {
                let x = bounds.origin.x + bounds.size.width / 2.0;
                let y = bounds.origin.y + bounds.size.height / 2.0 - 2.0;
                line(
                    &[
                        NSPoint::new(x - 4.0, y),
                        NSPoint::new(x, y + 4.0),
                        NSPoint::new(x + 4.0, y),
                    ],
                    &ink(0.76),
                    1.5,
                );
            }
        }
    }
}
