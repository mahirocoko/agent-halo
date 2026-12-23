use std::fmt;

use objc2::rc::Retained;
use objc2::{AnyThread, MainThreadMarker};
use objc2_app_kit::{NSCompositingOperation, NSGraphicsContext, NSImage, NSImageInterpolation};
use objc2_foundation::{NSData, NSPoint, NSRect, NSSize};

use crate::sprite::{Pose, eye_sheet_frames};
use crate::{Motion, PartCategory, PetSize, Signal, SpriteFrame, SpriteSurface};

#[path = "assets.rs"]
mod assets;

#[derive(Debug)]
pub struct AssetError(String);

impl fmt::Display for AssetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Invalid embedded Pet sprite sheet: {}", self.0)
    }
}

impl std::error::Error for AssetError {}

struct Sheet {
    image: Retained<NSImage>,
    cell: usize,
}

impl Sheet {
    fn load(
        bytes: &[u8],
        cell: usize,
        frames: usize,
        name: impl FnOnce() -> String,
    ) -> Result<Self, AssetError> {
        let Some(image) = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(bytes))
        else {
            return Err(AssetError(name()));
        };
        // Some original Pixabots PNGs have 25 DPI metadata. Use pixel
        // dimensions for validation and define the source rect in pixel units.
        let width = cell * frames;
        let valid = image.representations().firstObject().is_some_and(|rep| {
            rep.pixelsWide() == width as isize && rep.pixelsHigh() == cell as isize
        });
        if !valid || !image.isValid() {
            return Err(AssetError(name()));
        }
        image.setSize(NSSize::new(width as f64, cell as f64));
        Ok(Self { image, cell })
    }

    fn draw(&self, frame: usize, rect: NSRect, alpha: f64) {
        let cell = self.cell as f64;
        let source = NSRect::new(
            NSPoint::new(frame as f64 * cell, 0.0),
            NSSize::new(cell, cell),
        );
        // SAFETY: Passing nil for rendering hints. Source rects use this sheet's validated cells.
        unsafe {
            self.image
                .drawInRect_fromRect_operation_fraction_respectFlipped_hints(
                    rect,
                    source,
                    NSCompositingOperation::SourceOver,
                    alpha,
                    true,
                    None,
                )
        };
    }
}

/// AppKit artwork backed by embedded project assets. Owns no views, windows, or clock.
pub struct SpriteRenderer {
    parts: [Vec<Sheet>; 4],
    haloform: Vec<Sheet>,
    signals: Vec<Sheet>,
}

impl SpriteRenderer {
    pub fn new(_mtm: MainThreadMarker) -> Result<Self, AssetError> {
        let load_parts = |category: PartCategory, parts: &[assets::PartSheet]| {
            parts
                .iter()
                .enumerate()
                .map(|(index, &(name, bytes))| {
                    if category.names().get(index) != Some(&name) {
                        return Err(AssetError(format!("catalog order for {category:?}/{name}")));
                    }
                    let frames = if category == PartCategory::Eyes {
                        eye_sheet_frames(index)
                    } else {
                        1
                    };
                    Sheet::load(bytes, 32, frames, || {
                        format!("Halo Bot {category:?}/{name}")
                    })
                })
                .collect::<Result<Vec<_>, _>>()
        };
        let parts = [
            load_parts(PartCategory::Eyes, &assets::EYES)?,
            load_parts(PartCategory::Head, &assets::HEADS)?,
            load_parts(PartCategory::Body, &assets::BODY)?,
            load_parts(PartCategory::Top, &assets::TOP)?,
        ];
        let mut haloform = Vec::new();
        for (surface, sheets) in [
            SpriteSurface::Ambient,
            SpriteSurface::Session,
            SpriteSurface::Completion(PetSize::Large),
        ]
        .into_iter()
        .zip(assets::HALOFORM)
        {
            for (motion, bytes) in Motion::ALL.into_iter().zip(sheets) {
                haloform.push(Sheet::load(
                    bytes,
                    surface.native_haloform_cell(),
                    motion.frames(),
                    || format!("Haloform {surface:?}/{motion:?}"),
                )?);
            }
        }
        let mut signals = Vec::new();
        for (signal, bytes) in [
            Signal::ThinkingModel,
            Signal::ShellToolSkill,
            Signal::Editing,
            Signal::PlanningGoal,
            Signal::Delegating,
            Signal::Visual,
            Signal::Memory,
            Signal::AttentionAsking,
            Signal::Done,
            Signal::Error,
        ]
        .into_iter()
        .zip(assets::SIGNALS)
        {
            signals.push(Sheet::load(bytes, 20, signal.frames(), || {
                format!("Signal {signal:?}")
            })?);
        }
        Ok(Self {
            parts,
            haloform,
            signals,
        })
    }

    /// Draws into the current AppKit context using its coordinate system.
    /// The caller supplies the body's square and an optional, separate Signal V4 square.
    pub fn draw(&self, frame: &SpriteFrame, body_rect: NSRect, signal_rect: Option<NSRect>) {
        let Some(context) = NSGraphicsContext::currentContext() else {
            return;
        };
        NSGraphicsContext::saveGraphicsState_class();
        context.setImageInterpolation(NSImageInterpolation::None);
        let alpha = if frame.inactive { 0.7 } else { 1.0 };
        match frame.pose {
            Pose::Haloform(index) => {
                let surface = match frame.surface {
                    SpriteSurface::Ambient => 0,
                    SpriteSurface::Session => 1,
                    SpriteSurface::Completion(_) => 2,
                };
                self.haloform[surface * Motion::ALL.len() + frame.motion as usize]
                    .draw(index, body_rect, alpha);
            }
            Pose::HaloBot(offsets) => {
                let order = [
                    PartCategory::Top,
                    PartCategory::Body,
                    PartCategory::Head,
                    PartCategory::Eyes,
                ];
                let y_direction = if context.isFlipped() { 1.0 } else { -1.0 };
                for (category, (x, y)) in order.into_iter().zip(offsets) {
                    let sheet = &self.parts[category as usize][frame.loadout.part(category)];
                    let index = if category == PartCategory::Eyes {
                        frame.eyes
                    } else {
                        0
                    };
                    let translated = NSRect::new(
                        NSPoint::new(
                            body_rect.origin.x + f64::from(x) * body_rect.size.width / 32.0,
                            body_rect.origin.y
                                + f64::from(y) * body_rect.size.height / 32.0 * y_direction,
                        ),
                        body_rect.size,
                    );
                    sheet.draw(index, translated, alpha);
                }
            }
        }
        if let Some(rect) = signal_rect.filter(|_| frame.signal != Signal::None) {
            self.signals[frame.signal as usize - 1].draw(frame.signal_frame, rect, 1.0);
        }
        NSGraphicsContext::restoreGraphicsState_class();
    }
}
