use std::cell::Cell;

use objc2::rc::Retained;
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSBezierPath, NSColor, NSGradient, NSGradientDrawingOptions, NSGraphicsContext, NSResponder,
    NSView,
};
use objc2_foundation::{NSObject, NSPoint, NSRect};

use super::controls::rect;

const DETAIL_TINT: f64 = 0.11;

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
            let tint = if self.ivars().get() { DETAIL_TINT } else { 0.0 };
            // The shell supplies the opaque Setup parchment (0xf0d49a).
            let channel = |component: f64| component / 255.0 * (1.0 - tint) + tint;
            let sand = NSColor::colorWithSRGBRed_green_blue_alpha(channel(240.0), channel(212.0), channel(154.0), 1.0);
            if let Some(gradient) = NSGradient::initWithStartingColor_endingColor(
                NSGradient::alloc(), &sand.colorWithAlphaComponent(0.0), &sand,
            ) {
                NSGraphicsContext::saveGraphicsState_class();
                NSBezierPath::bezierPathWithRect(bounds).addClip();
                gradient.drawFromPoint_toPoint_options(
                    NSPoint::ZERO, NSPoint::new(0.0, bounds.size.height - 4.0),
                    NSGradientDrawingOptions::DrawsAfterEndingLocation,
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
    NSColor::colorWithSRGBRed_green_blue_alpha(0.067, 0.067, 0.067, alpha)
}

pub(super) fn paper(alpha: f64) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 1.0, 1.0, alpha)
}

pub(super) fn inset(bounds: NSRect, amount: f64) -> NSRect {
    rect(
        bounds.origin.x + amount,
        bounds.origin.y + amount,
        bounds.size.width - 2.0 * amount,
        bounds.size.height - 2.0 * amount,
    )
}

pub(super) fn rounded(bounds: NSRect, radius: f64) -> Retained<NSBezierPath> {
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, radius, radius)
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
            Self::Sidebar(bounds) | Self::Detail(bounds) | Self::Confirmation(bounds) => {
                if bounds.size.width < 2.0 || bounds.size.height < 2.0 {
                    return;
                }
                let (radius, fill, edge) = match self {
                    Self::Sidebar(_) => (16.0, ink(0.055), ink(0.16)),
                    Self::Detail(_) => (16.0, paper(DETAIL_TINT), ink(0.14)),
                    _ => (10.0, paper(0.34), ink(0.30)),
                };
                let path = rounded(inset(bounds, 0.5), radius);
                fill.setFill();
                path.fill();
                edge.setStroke();
                path.setLineWidth(1.0);
                path.stroke();
            }
            Self::Separator(bounds) => {
                ink(0.17).setFill();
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
                    &ink(0.64),
                    1.4,
                );
            }
        }
    }
}
