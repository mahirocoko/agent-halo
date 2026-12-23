//! Unified SF Symbol and template PNG icon helpers for Agent Halo native surfaces.

use objc2::rc::Retained;
use objc2::{AnyThread, MainThreadOnly};
use objc2_app_kit::{
    NSAccessibility, NSFontWeight, NSImage, NSImageScaling, NSImageSymbolConfiguration,
    NSImageView, NSView,
};
use objc2_foundation::{NSData, NSRect, NSString};

use crate::paint::color;

/// Load a template SF Symbol image configured at a consistent point size and weight.
pub fn sf_symbol_image(
    symbol: &str,
    point_size: f64,
    weight: NSFontWeight,
) -> Option<Retained<NSImage>> {
    if !objc2::available!(macos = 11.0) {
        return None;
    }
    let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(symbol),
        None,
    )?;
    image.setTemplate(true);
    let config = NSImageSymbolConfiguration::configurationWithPointSize_weight(point_size, weight);
    Some(image.imageWithSymbolConfiguration(&config).unwrap_or(image))
}

/// Attach a tinted SF Symbol `NSImageView` to `parent`.
pub fn sf_symbol_view(
    parent: &NSView,
    frame: NSRect,
    symbol: &str,
    point_size: f64,
    weight: NSFontWeight,
    rgb: u32,
    alpha: f64,
) -> Option<Retained<NSImageView>> {
    if !objc2::available!(macos = 11.0) {
        return None;
    }
    let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(symbol),
        None,
    )?;
    image.setTemplate(true);
    let view = NSImageView::initWithFrame(NSImageView::alloc(parent.mtm()), frame);
    view.setImage(Some(&image));
    view.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
    view.setSymbolConfiguration(Some(
        &NSImageSymbolConfiguration::configurationWithPointSize_weight(point_size, weight),
    ));
    if objc2::available!(macos = 10.14) {
        view.setContentTintColor(Some(&color(rgb, alpha)));
    }
    view.setAccessibilityElement(false);
    parent.addSubview(&view);
    Some(view)
}

/// Attach a monochrome template PNG icon (e.g. official provider logo) tinted with `rgb`.
pub fn template_png_view(
    parent: &NSView,
    frame: NSRect,
    bytes: &[u8],
    rgb: u32,
    alpha: f64,
) -> Option<Retained<NSImageView>> {
    let data = NSData::with_bytes(bytes);
    let image = NSImage::initWithData(NSImage::alloc(), &data)?;
    image.setTemplate(true);
    image.setSize(frame.size);
    let view = NSImageView::initWithFrame(NSImageView::alloc(parent.mtm()), frame);
    view.setImage(Some(&image));
    view.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
    if objc2::available!(macos = 10.14) {
        view.setContentTintColor(Some(&color(rgb, alpha)));
    }
    view.setAccessibilityElement(false);
    parent.addSubview(&view);
    Some(view)
}
