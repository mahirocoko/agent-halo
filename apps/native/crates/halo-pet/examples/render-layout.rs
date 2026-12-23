// Draws only offscreen AppKit views and uses synthetic companion state.
#[cfg(target_os = "macos")]
mod offscreen {
    use std::{path::Path, ptr, time::Instant};

    use halo_pet::{
        Activity, BreakPhase, Companion, Intent, IntentRequest, PetIdentity, PetSize, PetView,
        Presence, Purpose, SessionStatus, Settings, Summon, Surface,
    };
    use objc2::{AnyThread, MainThreadMarker, MainThreadOnly, rc::Retained};
    use objc2_app_kit::{
        NSAccessibility, NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua,
        NSAppearanceNameDarkAqua, NSApplication, NSBezierPath, NSBitmapImageFileType,
        NSBitmapImageRep, NSButton, NSColor, NSCompositingOperation, NSDeviceRGBColorSpace,
        NSGraphicsContext, NSImage, NSTextField, NSView,
    };
    use objc2_foundation::{NSDictionary, NSPoint, NSRect, NSSize, NSString};

    fn bitmap(width: isize, height: isize) -> Retained<NSBitmapImageRep> {
        // SAFETY: A null planes pointer asks AppKit to allocate and own the pixels.
        unsafe {
            NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
                NSBitmapImageRep::alloc(), ptr::null_mut(), width, height, 8, 4, true, false,
                NSDeviceRGBColorSpace, 0, 0,
            )
        }.unwrap()
    }

    fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
        NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
    }

    fn render(view: &PetView, light: bool) -> Retained<NSBitmapImageRep> {
        let size = view.bounds().size;
        let result = bitmap(size.width as isize, size.height as isize);
        let context = NSGraphicsContext::graphicsContextWithBitmapImageRep(&result).unwrap();
        NSGraphicsContext::saveGraphicsState_class();
        NSGraphicsContext::setCurrentContext(Some(&context));
        // SAFETY: These names are immutable appearance identifiers provided by AppKit.
        let name = unsafe {
            if light {
                NSAppearanceNameAqua
            } else {
                NSAppearanceNameDarkAqua
            }
        };
        view.setAppearance(NSAppearance::appearanceNamed(name).as_deref());
        NSColor::colorWithDeviceWhite_alpha(if light { 0.94 } else { 0.08 }, 1.0).setFill();
        NSBezierPath::fillRect(view.bounds());
        view.displayRectIgnoringOpacity_inContext(view.bounds(), &context);
        NSGraphicsContext::restoreGraphicsState_class();
        result
    }

    fn check_targets(view: &PetView, parent: &NSView, titles: &[&str]) -> usize {
        let children = view.subviews();
        let buttons: Vec<_> = (0..children.count())
            .filter_map(|index| children.objectAtIndex(index).downcast::<NSButton>().ok())
            .collect();
        assert_eq!(buttons.len(), titles.len());
        for (button, title) in buttons.iter().zip(titles) {
            assert_eq!(button.title().to_string(), *title);
            let accessible_name = match *title {
                "Choose\nmove" => Some("Choose movement exercise"),
                "10× Reach\nOverhead" => Some("10 Overhead Reaches"),
                _ => None,
            };
            if let Some(name) = accessible_name {
                assert_eq!(button.accessibilityLabel().unwrap().to_string(), name);
            }
            let frame = button.frame();
            assert!(frame.origin.x >= 0.0 && frame.origin.y >= 0.0);
            assert!(frame.size.width >= 48.0 && frame.size.height >= 48.0);
            let right = frame.origin.x + frame.size.width;
            let bottom = frame.origin.y + frame.size.height;
            assert!(right <= view.bounds().size.width && bottom <= view.bounds().size.height);
            for point in [
                NSPoint::new(
                    frame.origin.x + frame.size.width / 2.0,
                    frame.origin.y + frame.size.height / 2.0,
                ),
                NSPoint::new(right - 4.0, frame.origin.y + frame.size.height / 2.0),
            ] {
                let hit = view
                    .hitTest(view.convertPoint_toView(point, Some(parent)))
                    .expect("button hit target");
                let expected: &NSView = button;
                assert!(
                    std::ptr::eq(&*hit, expected),
                    "wrong AppKit hit target for {title:?}"
                );
            }
        }
        buttons.len()
    }

    fn tone(bitmap: &NSBitmapImageRep, x: isize, y: isize) -> f64 {
        let color = bitmap.colorAtX_y(x, y).unwrap();
        (color.redComponent() + color.greenComponent() + color.blueComponent()) / 3.0
    }

    fn check_expanded(view: &PetView, bitmap: &NSBitmapImageRep, light: bool) {
        let backdrop = tone(bitmap, 0, 0);
        let arc = (48..73).flat_map(|y| (58..91).map(move |x| (x, y)));
        let contrasted = arc
            .filter(|&(x, y)| {
                let dot = tone(bitmap, x, y);
                if light {
                    backdrop - dot > 0.25
                } else {
                    dot - backdrop > 0.25
                }
            })
            .count();
        assert!(
            contrasted >= 8,
            "orbit disappears against this background ({contrasted})"
        );

        let children = view.subviews();
        let context = (0..children.count())
            .find_map(|index| children.objectAtIndex(index).downcast::<NSTextField>().ok())
            .expect("visible context label");
        let frame = context.frame();
        let x = frame.origin.x as isize;
        let y = frame.origin.y as isize;
        assert!(
            (tone(bitmap, x, y) - backdrop).abs() < 0.05,
            "pill corner must reveal background"
        );
        assert!(tone(bitmap, x + 5, y + 8) < 0.20, "pill fill is missing");
        let center_x = x + frame.size.width as isize / 2;
        let outlined = (y - 2..=y + 1)
            .map(|row| tone(bitmap, center_x, row))
            .any(|ink| (0.19..0.72).contains(&ink));
        assert!(outlined, "pill border is missing");
    }

    fn movement_button(view: &PetView, surface: Surface) -> NSRect {
        let title = if surface == Surface::Controls {
            "Choose\nmove"
        } else {
            "10× Reach\nOverhead"
        };
        let title = NSString::from_str(title);
        let children = view.subviews();
        (0..children.count())
            .filter_map(|i| children.objectAtIndex(i).downcast::<NSButton>().ok())
            .find(|button| button.title().isEqualToString(&title))
            .expect("movement button present")
            .frame()
    }

    fn label_clearance(bitmap: &NSBitmapImageRep, frame: NSRect) -> f64 {
        let half_width = frame.size.width / 2.0;
        let half_height = frame.size.height / 2.0;
        let mut ink_count = 0;
        let mut clearance = f64::INFINITY;
        for y in (frame.origin.y + frame.size.height * 0.39) as isize
            ..(frame.origin.y + frame.size.height) as isize
        {
            for x in frame.origin.x as isize..(frame.origin.x + frame.size.width) as isize {
                let pixel = bitmap.colorAtX_y(x, y).unwrap();
                // Both title colors are blue-tinted. Exclude the neutral backdrop,
                // dark fill and muted outline, including their antialiased edges.
                if pixel.greenComponent() < 0.43
                    || pixel.blueComponent() - pixel.redComponent() < 0.04
                {
                    continue;
                }
                let dx = (x as f64 + 0.5 - frame.origin.x - half_width) / (half_width - 0.5);
                let dy = (y as f64 + 0.5 - frame.origin.y - half_height) / (half_height - 0.5);
                // The shortest semiaxis gives a conservative gap to the oval rim.
                clearance =
                    clearance.min((1.0 - dx.hypot(dy)) * (half_width.min(half_height) - 0.5));
                ink_count += 1;
            }
        }
        assert!(ink_count > 70, "both lines must paint within the control");
        clearance
    }

    fn sprite_clearance(bitmap: &NSBitmapImageRep, button_top: isize) -> isize {
        let backdrop = tone(bitmap, 0, 0);
        let lowest = (102..button_top)
            .rev()
            .find(|&y| (112..148).any(|x| (tone(bitmap, x, y) - backdrop).abs() > 0.2))
            .expect("visible sprite between its sides");
        button_top - lowest - 1
    }

    pub fn run(identity: PetIdentity, output: Option<&Path>) {
        let mtm = MainThreadMarker::new().unwrap();
        let _app = NSApplication::sharedApplication(mtm);
        let view = PetView::new(mtm, |_| {}).unwrap();
        let parent = NSView::initWithFrame(NSView::alloc(mtm), rect(0.0, 0.0, 260.0, 230.0));
        parent.addSubview(&view);
        let now = Instant::now();
        let grid = bitmap(780, 1096);
        let grid_context = NSGraphicsContext::graphicsContextWithBitmapImageRep(&grid).unwrap();
        let mut renders = 0;
        let mut targets = 0;
        let mut collapsed_ink = [[0; 3]; 2];
        let mut choose_margin = f64::INFINITY;
        let mut reach_margin = f64::INFINITY;
        let mut sprite_margin = isize::MAX;

        for (column, size) in [PetSize::Small, PetSize::Medium, PetSize::Large]
            .into_iter()
            .enumerate()
        {
            let mut companion = Companion::new(Settings {
                size,
                identity,
                offer_movement_after_focus: true,
                reduce_motion: true,
                ..Settings::default()
            });
            let summon = companion
                .show(
                    Summon::new(
                        "synthetic-layout",
                        Purpose::FocusCompletion {
                            next: BreakPhase::Long,
                        },
                    ),
                    Presence {
                        status: SessionStatus::Done,
                        activity: Activity::Done,
                        replay_id: 0,
                    },
                    now,
                )
                .unwrap()
                .token;
            for (surface, action, titles, top) in [
                (Surface::Collapsed, None, &[""][..], 0.0),
                (
                    Surface::Controls,
                    Some(Intent::ToggleControls),
                    &["Long\nbreak", "Choose\nmove", "Later", "Close", ""][..],
                    176.0,
                ),
                (
                    Surface::ExercisePicker,
                    Some(Intent::ChooseMovement),
                    &["10\nSquats", "10× Reach\nOverhead", "Back", ""][..],
                    636.0,
                ),
            ] {
                if let Some(intent) = action {
                    assert_eq!(
                        companion.dispatch(IntentRequest { summon, intent }),
                        Ok(None)
                    );
                }
                let snapshot = companion.snapshot(now).unwrap();
                assert_eq!(snapshot.surface, surface);
                view.present(Some(&snapshot));
                view.setFrameSize(view.intrinsicContentSize());
                targets += check_targets(&view, &parent, titles);
                let (width, height) = surface.size();
                for (row, light) in [false, true].into_iter().enumerate() {
                    let tile = render(&view, light);
                    if surface == Surface::Collapsed {
                        assert_eq!(snapshot.sprite.surface().points(), size.points());
                        let backdrop = tone(&tile, 0, 0);
                        collapsed_ink[row][column] = (5..83)
                            .flat_map(|y| (19..97).map(move |x| (x, y)))
                            .filter(|&(x, y)| (tone(&tile, x, y) - backdrop).abs() > 0.2)
                            .count();
                    } else {
                        check_expanded(&view, &tile, light);
                        let movement = movement_button(&view, surface);
                        let margin = label_clearance(&tile, movement);
                        if surface == Surface::Controls {
                            choose_margin = choose_margin.min(margin);
                            sprite_margin = sprite_margin
                                .min(sprite_clearance(&tile, movement.origin.y as isize));
                        } else {
                            reach_margin = reach_margin.min(margin);
                        }
                    }
                    let frame = view.frame();
                    let image = NSImage::initWithSize(NSImage::alloc(), frame.size);
                    image.addRepresentation(&tile);
                    NSGraphicsContext::saveGraphicsState_class();
                    NSGraphicsContext::setCurrentContext(Some(&grid_context));
                    let x = column as f64 * 260.0 + (260.0 - f64::from(width)) / 2.0;
                    let y = 1096.0 - top - f64::from(height) * (row + 1) as f64;
                    image.drawInRect_fromRect_operation_fraction(
                        rect(x, y, frame.size.width, frame.size.height),
                        NSRect::ZERO,
                        NSCompositingOperation::Copy,
                        1.0,
                    );
                    NSGraphicsContext::restoreGraphicsState_class();
                    renders += 1;
                }
            }
        }
        assert!(
            collapsed_ink
                .into_iter()
                .all(|[small, medium, large]| { small > 100 && small < medium && medium < large })
        );

        if let Some(path) = output {
            // SAFETY: An empty dictionary supplies no PNG encoder options.
            let png = unsafe {
                grid.representationUsingType_properties(
                    NSBitmapImageFileType::PNG,
                    &NSDictionary::new(),
                )
            }
            .unwrap();
            std::fs::write(path, png.to_vec()).unwrap();
        }
        println!(
            "{identity:?}: Choose move label {choose_margin:.1} px, Reach label {reach_margin:.1} px, sprite to Choose move {sprite_margin} px minimum"
        );
        assert!(choose_margin >= 5.0 && reach_margin >= 5.0 && sprite_margin >= 10);
        println!(
            "PASS {renders} offscreen AppKit renders (light/dark × 3 scales × collapsed/controls/picker), {targets} native hit targets"
        );
        println!("Scaled silhouette pixels for 1×/1.5×/2×: {collapsed_ink:?} (dark, light)");
    }
}

fn main() {
    #[cfg(target_os = "macos")]
    {
        use halo_pet::PetIdentity;
        let mut outputs = std::env::args_os().skip(1);
        for identity in [PetIdentity::Haloform, PetIdentity::HaloBot] {
            let output = outputs.next();
            offscreen::run(identity, output.as_deref().map(std::path::Path::new));
        }
    }
}
