//! Opt-in Notch File Tray (CHG-015): drag-and-drop staging, drag-out, Copy Path, and Zip.
//!
//! Uses runtime Objective-C dispatch for AppKit pasteboard/dragging classes so
//! `apps/native/Cargo.lock` stays completely unchanged. When disabled
//! (`file_tray_enabled == false`), dragged types are unregistered, staged paths are
//! cleared from memory, and the Tray button is hidden (zero runtime overhead).

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use halo_design::{paint as dp, tokens};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSEvent, NSFontWeightMedium, NSFontWeightSemibold, NSImage, NSImageScaling,
    NSImageView, NSLineBreakMode, NSResponder, NSTextAlignment, NSTrackingArea,
    NSTrackingAreaOptions, NSView, NSWorkspace,
};
use objc2_foundation::{NSArray, NSObject, NSPoint, NSRect, NSSize, NSString, NSURL};

use crate::views::{ActionButton, Canvas, color, label, rect};

pub const MAX_TRAY_ITEMS: usize = 16;
const NS_DRAG_OPERATION_COPY: usize = 1;
const NS_DRAG_OPERATION_NONE: usize = 0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DragEvent {
    Entered,
    Exited,
    Dropped(Vec<PathBuf>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedItem {
    pub path: PathBuf,
    pub name: String,
    pub size_label: String,
    pub is_dir: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrayState {
    items: Vec<StagedItem>,
    pub status: Option<String>,
}

impl TrayState {
    pub fn items(&self) -> &[StagedItem] {
        &self.items
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.status = None;
    }

    pub fn remove(&mut self, index: usize) {
        if index < self.items.len() {
            self.items.remove(index);
            self.status = None;
        }
    }

    /// Stage unique existing local non-symlink file/directory paths without reading contents.
    pub fn add_paths<I: IntoIterator<Item = PathBuf>>(&mut self, paths: I) -> usize {
        let mut added = 0usize;
        for raw in paths {
            if self.items.len() >= MAX_TRAY_ITEMS {
                self.status = Some(format!("Tray full ({MAX_TRAY_ITEMS} items max)"));
                break;
            }
            if !raw.is_absolute() {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&raw) else {
                continue;
            };
            if meta.file_type().is_symlink() || !(meta.is_file() || meta.is_dir()) {
                continue;
            }
            if self.items.iter().any(|existing| existing.path == raw) {
                continue;
            }
            let name = raw
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| raw.to_string_lossy().into_owned());
            let is_dir = meta.is_dir();
            let size_label = if is_dir {
                "Folder".to_owned()
            } else {
                format_byte_size(meta.len())
            };
            self.items.push(StagedItem {
                path: raw,
                name,
                size_label,
                is_dir,
            });
            added += 1;
        }
        if added > 0 {
            self.status = Some(format!(
                "Staged {added} item{}",
                if added == 1 { "" } else { "s" }
            ));
        }
        added
    }

    pub fn formatted_paths(&self) -> String {
        format_paths(self.items.iter().map(|item| item.path.as_path()))
    }
}

pub fn format_paths<'a>(paths: impl IntoIterator<Item = &'a Path>) -> String {
    paths
        .into_iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn format_byte_size(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.1} GB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MB", b / MIB)
    } else if b >= KIB {
        format!("{:.0} KB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Choose a collision-safe zip archive path under `desktop_dir`.
pub fn safe_zip_destination(desktop_dir: &Path, stem: &str) -> PathBuf {
    let clean_stem: String = stem
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(48)
        .collect();
    let base = if clean_stem.is_empty() {
        "agent-halo-tray"
    } else {
        clean_stem.as_str()
    };
    let first = desktop_dir.join(format!("{base}.zip"));
    if !first.exists() {
        return first;
    }
    for n in 2..=999 {
        let candidate = desktop_dir.join(format!("{base}-{n}.zip"));
        if !candidate.exists() {
            return candidate;
        }
    }
    desktop_dir.join(format!("{base}-archive.zip"))
}

/// Archive staged entries via `/usr/bin/zip` using explicit argv (zero shell interpolation).
/// Uses `-y` so symlinks inside staged directories are never dereferenced, and preserves
/// relative directory structure via `current_dir(parent)` instead of `-j` flattening.
pub fn zip_items_to_desktop(items: &[StagedItem]) -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .ok_or("HOME directory unavailable")?;
    let desktop = home.join("Desktop");
    if !desktop.is_dir() {
        return Err("Desktop folder unavailable".into());
    }
    zip_items_to_dir(items, &desktop)
}

pub fn zip_items_to_dir(items: &[StagedItem], dest_dir: &Path) -> Result<PathBuf, String> {
    if items.is_empty() {
        return Err("Tray is empty".into());
    }
    let dest = safe_zip_destination(dest_dir, "agent-halo-tray");
    for item in items {
        let Some(parent) = item.path.parent() else {
            let _ = fs::remove_file(&dest);
            return Err("Invalid staged item path".into());
        };
        let Some(name) = item.path.file_name() else {
            let _ = fs::remove_file(&dest);
            return Err("Invalid staged item name".into());
        };
        let status = Command::new("/usr/bin/zip")
            .args(["-r", "-y", "-q"])
            .arg(&dest)
            .arg("--")
            .arg(name)
            .current_dir(parent)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|error| {
                let _ = fs::remove_file(&dest);
                format!("Could not run zip: {error}")
            })?;
        if !status.success() {
            let _ = fs::remove_file(&dest);
            return Err(format!("zip exited with status {status}"));
        }
    }
    Ok(dest)
}

pub fn copy_to_pasteboard(text: &str) {
    let Some(pb_cls) = AnyClass::get(c"NSPasteboard") else {
        return;
    };
    let ns_text = NSString::from_str(text);
    let pb_type = NSString::from_str("public.utf8-plain-text");
    // SAFETY: Standard AppKit `NSPasteboard.generalPasteboard` text write.
    unsafe {
        let pb: *mut AnyObject = msg_send![pb_cls, generalPasteboard];
        if pb.is_null() {
            return;
        }
        let _: isize = msg_send![pb, clearContents];
        let _: Bool = msg_send![pb, setString: &*ns_text, forType: &*pb_type];
    }
}

pub(crate) fn register_file_drag_types(view: &NSView, enabled: bool) {
    // SAFETY: Standard `NSView` drag-registration selectors with UTI string array.
    unsafe {
        if enabled {
            let file_uti = NSString::from_str("public.file-url");
            let types = NSArray::from_slice(&[&*file_uti]);
            let _: () = msg_send![view, registerForDraggedTypes: &*types];
        } else {
            let _: () = msg_send![view, unregisterDraggedTypes];
        }
    }
}

/// Extract local file URLs from an Objective-C `id<NSDraggingInfo>` pointer.
pub(crate) unsafe fn extract_file_urls_raw(dragging_info: *const AnyObject) -> Vec<PathBuf> {
    if dragging_info.is_null() {
        return Vec::new();
    }
    let Some(url_cls) = AnyClass::get(c"NSURL") else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    unsafe {
        let pb: *mut AnyObject = msg_send![dragging_info, draggingPasteboard];
        if pb.is_null() {
            return paths;
        }
        let Some(arr_cls) = AnyClass::get(c"NSArray") else {
            return paths;
        };
        let classes: *mut AnyObject =
            msg_send![arr_cls, arrayWithObject: url_cls as *const AnyClass as *const AnyObject];
        if classes.is_null() {
            return paths;
        }
        let objects: Option<Retained<NSArray<AnyObject>>> = msg_send![
            pb,
            readObjectsForClasses: classes,
            options: std::ptr::null::<AnyObject>()
        ];
        if let Some(objects) = objects {
            for obj in objects.iter() {
                let is_file: Bool = msg_send![&*obj, isFileURL];
                if !is_file.as_bool() {
                    continue;
                }
                let path_ptr: *mut NSString = msg_send![&*obj, path];
                if let Some(path_ns) = path_ptr.as_ref() {
                    paths.push(PathBuf::from(path_ns.to_string()));
                }
            }
        }
        if paths.is_empty() {
            let uti = NSString::from_str("public.file-url");
            let raw: Option<Retained<NSString>> = msg_send![pb, stringForType: &*uti];
            if let Some(raw) = raw
                && let Some(url) = NSURL::URLWithString(&raw)
                && url.isFileURL()
                && let Some(path) = url.path()
            {
                paths.push(PathBuf::from(path.to_string()));
            }
        }
    }
    paths
}

struct DragSourceState;

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloTrayDragSource"]
    #[ivars = DragSourceState]
    struct DragSource;

    impl DragSource {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn operation_mask(
            &self,
            _session: *const AnyObject,
            _context: isize,
        ) -> usize {
            NS_DRAG_OPERATION_COPY
        }
    }
);

struct TileState {
    path: PathBuf,
    drag_start: RefCell<Option<NSPoint>>,
    drag_source: Retained<DragSource>,
    hovered: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloTrayTile"]
    #[ivars = TileState]
    struct TrayTile;

    impl TrayTile {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let bounds = self.bounds();
            dp::draw_well(bounds, tokens::RADIUS_WELL);
            if self.ivars().hovered.get() {
                dp::fill_rounded(bounds, tokens::RADIUS_WELL, tokens::BORDER_RGB, 0.035);
                dp::stroke_rounded(bounds, tokens::RADIUS_WELL, tokens::BORDER_RGB, 0.18, 1.0);
            }
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            self.ivars().hovered.set(true);
            NSView::setNeedsDisplay(self, true);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.ivars().hovered.set(false);
            NSView::setNeedsDisplay(self, true);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.ivars().drag_start.replace(Some(event.locationInWindow()));
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            let Some(start) = *self.ivars().drag_start.borrow() else {
                return;
            };
            let now = event.locationInWindow();
            if (now.x - start.x).hypot(now.y - start.y) < 4.0 {
                return;
            }
            self.ivars().drag_start.replace(None);
            let Some(drag_item_cls) = AnyClass::get(c"NSDraggingItem") else {
                return;
            };
            let path_str = NSString::from_str(&self.ivars().path.to_string_lossy());
            let url = NSURL::fileURLWithPath(&path_str);
            // SAFETY: Standard AppKit NSDraggingItem creation + session initiation on main thread.
            unsafe {
                let alloc: *mut AnyObject = msg_send![drag_item_cls, alloc];
                let raw_item: *mut AnyObject =
                    msg_send![alloc, initWithPasteboardWriter: &*url];
                let Some(item) = Retained::from_raw(raw_item) else {
                    return;
                };
                let icon: Retained<NSImage> =
                    NSWorkspace::sharedWorkspace().iconForFile(&path_str);
                icon.setSize(NSSize::new(36.0, 36.0));
                let local = self.convertPoint_fromView(now, None);
                let frame = rect(local.x - 18.0, local.y - 18.0, 36.0, 36.0);
                let _: () = msg_send![&*item, setDraggingFrame: frame, contents: &*icon];
                let Some(arr_cls) = AnyClass::get(c"NSArray") else {
                    return;
                };
                let items: *mut AnyObject = msg_send![
                    arr_cls,
                    arrayWithObject: &*item as *const AnyObject
                ];
                if items.is_null() {
                    return;
                }
                let source: &AnyObject = &self.ivars().drag_source;
                let _: *mut AnyObject = msg_send![
                    self,
                    beginDraggingSessionWithItems: items,
                    event: event,
                    source: source
                ];
            }
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _event: &NSEvent) {
            self.ivars().drag_start.replace(None);
        }
    }
);

pub(crate) fn drag_operation_for_drop(has_files: bool) -> usize {
    if has_files {
        NS_DRAG_OPERATION_COPY
    } else {
        NS_DRAG_OPERATION_NONE
    }
}

thread_local! {
    static ACTIVE_SHELF: RefCell<Option<Weak<ShelfInner>>> = const { RefCell::new(None) };
}

static SHELF_WAKE_PENDING: AtomicBool = AtomicBool::new(false);

fn wake_shelf_main_thread() {
    if SHELF_WAKE_PENDING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    unsafe extern "C" {
        static _dispatch_main_q: c_void;
        fn dispatch_async_f(
            queue: *const c_void,
            context: *mut c_void,
            work: extern "C" fn(*mut c_void),
        );
    }
    extern "C" fn drain_shelf_wake(_context: *mut c_void) {
        SHELF_WAKE_PENDING.store(false, Ordering::Release);
        let inner = ACTIVE_SHELF.with(|slot| slot.borrow().as_ref().and_then(Weak::upgrade));
        if let Some(inner) = inner {
            inner.finish_pending_zip();
        }
    }
    // SAFETY: `_dispatch_main_q` is libSystem's static main queue; `drain_shelf_wake` takes no owned pointer.
    unsafe {
        dispatch_async_f(
            &raw const _dispatch_main_q,
            std::ptr::null_mut(),
            drain_shelf_wake,
        );
    }
}

struct ShelfInner {
    root: Retained<Canvas>,
    content: Retained<Canvas>,
    state: RefCell<TrayState>,
    drag_active: Cell<bool>,
    zipping: Cell<bool>,
    pending_status: Arc<Mutex<Option<String>>>,
    bounds: Cell<NSRect>,
}

impl ShelfInner {
    fn finish_pending_zip(self: &Rc<Self>) {
        let msg = self
            .pending_status
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());
        if let Some(msg) = msg {
            self.zipping.set(false);
            self.state.borrow_mut().status = Some(msg);
            self.render();
        }
    }

    fn render(self: &Rc<Self>) {
        let bounds = self.bounds.get();
        // SAFETY: AppKit font weights are immutable process-lifetime constants.
        let (semibold, medium) = unsafe { (NSFontWeightSemibold, NSFontWeightMedium) };
        for sub in self.content.subviews().iter().collect::<Vec<_>>() {
            sub.removeFromSuperview();
        }
        self.content.setFrame(bounds);

        let w = bounds.size.width.max(120.0);
        let h = bounds.size.height.max(120.0);
        let pad_x = 14.0;
        let pad_bottom = 14.0;
        let header_btn_y = 11.0;
        let header_btn_size = 24.0;
        let header_btn_gap = 6.0;
        let drag_hover = self.drag_active.get();
        let snapshot = self.state.borrow().clone();
        let count = snapshot.items().len();
        let clear_x = w - pad_x - header_btn_size;
        let zip_x = clear_x - header_btn_gap - header_btn_size;
        let copy_all_x = zip_x - header_btn_gap - header_btn_size;
        let show_header_actions = count > 0;
        let zipping = self.zipping.get();

        self.root.paint(Box::new(move |b| {
            dp::draw_glass_card(
                b,
                tokens::RADIUS_CARD,
                tokens::CARD_BG,
                tokens::CARD_GLASS_ALPHA,
            );
            if show_header_actions {
                for (bx, border_rgb, border_alpha) in [
                    (
                        copy_all_x,
                        tokens::BORDER_RGB,
                        tokens::BORDER_HAIRLINE_ALPHA,
                    ),
                    (
                        zip_x,
                        if zipping {
                            tokens::BORDER_RGB
                        } else {
                            tokens::ACCENT_CODEX
                        },
                        if zipping {
                            tokens::BORDER_HAIRLINE_ALPHA
                        } else {
                            0.38
                        },
                    ),
                    (clear_x, tokens::BORDER_RGB, tokens::BORDER_HAIRLINE_ALPHA),
                ] {
                    let circle = rect(bx, header_btn_y, header_btn_size, header_btn_size);
                    dp::draw_dark_pill(circle, tokens::PILL_DARK_BG, 0.90);
                    dp::stroke_rounded(
                        circle,
                        header_btn_size / 2.0,
                        border_rgb,
                        border_alpha,
                        1.0,
                    );
                }
            }
            if drag_hover {
                dp::stroke_rounded(b, tokens::RADIUS_CARD, tokens::ACCENT_CODEX, 0.85, 2.0);
            }
        }));

        let title_w = 136.0;
        label(
            &self.content,
            &format!("File Tray · {count}/{MAX_TRAY_ITEMS}"),
            rect(pad_x, 12.0, title_w, 22.0),
            13.5,
            semibold,
            tokens::INK_PRIMARY,
            NSTextAlignment::Left,
        );

        let mtm = self.content.mtm();
        let weak: Weak<Self> = Rc::downgrade(self);

        let top_y = 46.0;
        let grid_w = (w - pad_x * 2.0).max(120.0);
        let cols = if grid_w >= 540.0 {
            4
        } else if grid_w >= 390.0 {
            3
        } else {
            2
        };
        let gap = 10.0;
        let avail_h = (h - top_y - pad_bottom).max(76.0);
        let max_rows = if avail_h >= 196.0 { 2 } else { 1 };
        let capacity = cols * max_rows;
        let overflow = count.saturating_sub(capacity);

        let status_text = snapshot
            .status
            .clone()
            .or_else(|| (overflow > 0).then(|| format!("+{overflow} more")));
        let status_right = if show_header_actions {
            copy_all_x - 10.0
        } else {
            w - pad_x
        };
        let status_left = pad_x + title_w + 6.0;
        let status_w = status_right - status_left;
        if let Some(status) = status_text
            && status_w >= 72.0
        {
            let field = label(
                &self.content,
                &status,
                rect(status_left, 14.0, status_w, 18.0),
                10.5,
                medium,
                tokens::INK_SECONDARY,
                NSTextAlignment::Right,
            );
            field.setMaximumNumberOfLines(1);
            field.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        }

        if count == 0 {
            let prompt = if drag_hover {
                "Release to stage files on the notch tray"
            } else if w < 460.0 {
                "Drag files or folders onto the notch.\nDrag tiles out to Finder or agents."
            } else {
                "Drag files or folders onto the notch to stage them here.\nDrag staged tiles out into Codex, Claude Code, Cursor, or Finder."
            };
            let box_h = 48.0;
            let field = label(
                &self.content,
                prompt,
                rect(
                    pad_x + 6.0,
                    ((h - top_y - box_h) / 2.0 + top_y - 6.0).max(top_y),
                    (grid_w - 12.0).max(60.0),
                    box_h,
                ),
                11.0,
                medium,
                if drag_hover {
                    tokens::ACCENT_CODEX
                } else {
                    tokens::INK_SECONDARY
                },
                NSTextAlignment::Center,
            );
            field.setMaximumNumberOfLines(3);
            field.setLineBreakMode(NSLineBreakMode::ByWordWrapping);
            return;
        }

        // Compact 24×24 circular header actions (hidden when tray is empty).
        let weak_all = weak.clone();
        let copy_all = ActionButton::new(mtm, "Copy all paths", Some("doc.on.doc"), move || {
            if let Some(inner) = weak_all.upgrade() {
                let paths = inner.state.borrow().formatted_paths();
                if !paths.is_empty() {
                    copy_to_pasteboard(&paths);
                    inner.state.borrow_mut().status = Some("Copied all paths".into());
                    inner.render();
                }
            }
        });
        copy_all.set_tab_presentation(false, false, tokens::INK_PRIMARY);
        copy_all.set_hover_pill(true);
        copy_all.setAccessibilityIdentifier(Some(&NSString::from_str("tray-copy-all")));
        copy_all.setFrame(rect(
            copy_all_x,
            header_btn_y,
            header_btn_size,
            header_btn_size,
        ));
        self.content.addSubview(&copy_all);

        let weak_zip = weak.clone();
        let zip_btn = ActionButton::new(
            mtm,
            if zipping {
                "Zipping..."
            } else {
                "Zip to Desktop"
            },
            Some("archivebox"),
            move || {
                if let Some(inner) = weak_zip.upgrade() {
                    if inner.zipping.get() {
                        return;
                    }
                    let items = inner.state.borrow().items().to_vec();
                    if items.is_empty() {
                        return;
                    }
                    inner.zipping.set(true);
                    inner.state.borrow_mut().status = Some("Zipping...".into());
                    inner.render();
                    let slot = Arc::clone(&inner.pending_status);
                    let spawn = std::thread::Builder::new()
                        .name("halo-tray-zip".into())
                        .spawn(move || {
                            let msg = match zip_items_to_desktop(&items) {
                                Ok(dest) => {
                                    let name = dest
                                        .file_name()
                                        .map(|n| n.to_string_lossy().into_owned())
                                        .unwrap_or_else(|| "archive.zip".into());
                                    format!("Saved {name} to Desktop")
                                }
                                Err(error) => error,
                            };
                            if let Ok(mut pending) = slot.lock() {
                                *pending = Some(msg);
                            }
                            wake_shelf_main_thread();
                        });
                    if let Err(error) = spawn {
                        inner.zipping.set(false);
                        inner.state.borrow_mut().status =
                            Some(format!("Could not start zip worker: {error}"));
                        inner.render();
                    }
                }
            },
        );
        zip_btn.setEnabled(!zipping);
        zip_btn.set_tab_presentation(
            false,
            !zipping,
            if zipping {
                tokens::INK_MUTED
            } else {
                tokens::ACCENT_CODEX
            },
        );
        zip_btn.setAccessibilityIdentifier(Some(&NSString::from_str("tray-zip")));
        zip_btn.set_hover_pill(true);
        zip_btn.setFrame(rect(zip_x, header_btn_y, header_btn_size, header_btn_size));
        self.content.addSubview(&zip_btn);

        let weak_clear = weak.clone();
        let clear_btn = ActionButton::new(mtm, "Clear tray", Some("trash"), move || {
            if let Some(inner) = weak_clear.upgrade() {
                inner.state.borrow_mut().clear();
                inner.render();
            }
        });
        clear_btn.set_tab_presentation(false, false, tokens::STATUS_DANGER);
        clear_btn.set_hover_pill(true);
        clear_btn.setAccessibilityIdentifier(Some(&NSString::from_str("tray-clear")));
        clear_btn.setFrame(rect(
            clear_x,
            header_btn_y,
            header_btn_size,
            header_btn_size,
        ));
        self.content.addSubview(&clear_btn);

        // Droppy-inspired horizontal thumbnail card grid.
        let tile_w = (grid_w - gap * (cols.saturating_sub(1)) as f64) / cols as f64;
        let tile_h = if max_rows > 1 {
            ((avail_h - gap) / max_rows as f64).min(116.0)
        } else {
            avail_h.min(116.0)
        };
        let icon_sz = if tile_h >= 94.0 { 36.0 } else { 28.0 };

        for (idx, item) in snapshot.items().iter().take(capacity).enumerate() {
            let col = idx % cols;
            let row = idx / cols;
            let x = pad_x + col as f64 * (tile_w + gap);
            let y = top_y + row as f64 * (tile_h + gap);

            let drag_source = DragSource::alloc(mtm).set_ivars(DragSourceState);
            // SAFETY: NSObject designated initializer for our DragSource subclass.
            let drag_source: Retained<DragSource> = unsafe { msg_send![super(drag_source), init] };
            let tile = TrayTile::alloc(mtm).set_ivars(TileState {
                path: item.path.clone(),
                drag_start: RefCell::new(None),
                drag_source,
                hovered: Cell::new(false),
            });
            // SAFETY: NSView designated initializer for our TrayTile subclass.
            let tile: Retained<TrayTile> =
                unsafe { msg_send![super(tile), initWithFrame: rect(x, y, tile_w, tile_h)] };
            // SAFETY: NSView owns the tracking area and is its owner until detachment.
            let area = unsafe {
                NSTrackingArea::initWithRect_options_owner_userInfo(
                    NSTrackingArea::alloc(),
                    NSRect::ZERO,
                    NSTrackingAreaOptions::MouseEnteredAndExited
                        | NSTrackingAreaOptions::ActiveAlways
                        | NSTrackingAreaOptions::InVisibleRect,
                    Some(&tile),
                    None,
                )
            };
            tile.addTrackingArea(&area);
            tile.setAccessibilityIdentifier(Some(&NSString::from_str(&format!("tray-item-{idx}"))));
            let full_path = item.path.to_string_lossy().into_owned();
            tile.setToolTip(Some(&NSString::from_str(&full_path)));

            let icon_x = (tile_w - icon_sz) / 2.0;
            let icon_y = ((tile_h - (icon_sz + 36.0)) / 2.0).max(16.0);
            let icon = NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str(&full_path));
            let iv = NSImageView::initWithFrame(
                NSImageView::alloc(mtm),
                rect(icon_x, icon_y, icon_sz, icon_sz),
            );
            iv.setImage(Some(&icon));
            iv.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
            iv.setAccessibilityElement(false);
            tile.addSubview(&iv);

            let name_field = label(
                &tile,
                &item.name,
                rect(8.0, icon_y + icon_sz + 6.0, (tile_w - 16.0).max(24.0), 16.0),
                11.0,
                semibold,
                tokens::INK_PRIMARY,
                NSTextAlignment::Center,
            );
            name_field.setMaximumNumberOfLines(1);
            name_field.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);

            let size_field = label(
                &tile,
                &item.size_label,
                rect(
                    8.0,
                    icon_y + icon_sz + 22.0,
                    (tile_w - 16.0).max(24.0),
                    14.0,
                ),
                9.5,
                medium,
                tokens::INK_SECONDARY,
                NSTextAlignment::Center,
            );
            size_field.setMaximumNumberOfLines(1);
            size_field.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);

            let path_copy = full_path;
            let weak_copy = weak.clone();
            let copy_btn = ActionButton::new(mtm, "Copy path", Some("doc.on.doc"), move || {
                copy_to_pasteboard(&path_copy);
                if let Some(inner) = weak_copy.upgrade() {
                    inner.state.borrow_mut().status = Some("Copied path".into());
                    inner.render();
                }
            });
            copy_btn.setAccessibilityIdentifier(Some(&NSString::from_str(&format!(
                "tray-item-{idx}-copy"
            ))));
            copy_btn.set_hover_pill(true);
            copy_btn.setFrame(rect(tile_w - 42.0, 6.0, 18.0, 18.0));
            copy_btn.tint(Some(&color(tokens::INK_SECONDARY, 0.78)));
            tile.addSubview(&copy_btn);

            let weak_rm = weak.clone();
            let rm_btn = ActionButton::new(mtm, "Remove item", Some("xmark"), move || {
                if let Some(inner) = weak_rm.upgrade() {
                    inner.state.borrow_mut().remove(idx);
                    inner.render();
                }
            });
            rm_btn.setAccessibilityIdentifier(Some(&NSString::from_str(&format!(
                "tray-item-{idx}-remove"
            ))));
            rm_btn.set_hover_pill(true);
            rm_btn.setFrame(rect(tile_w - 22.0, 6.0, 18.0, 18.0));
            rm_btn.tint(Some(&color(tokens::INK_SECONDARY, 0.78)));
            tile.addSubview(&rm_btn);

            self.content.addSubview(&tile);
        }
    }
}

pub struct ShelfView(Rc<ShelfInner>);

impl ShelfView {
    pub fn new(mtm: MainThreadMarker) -> Self {
        let root = Canvas::new(mtm, NSRect::ZERO, None);
        let content = Canvas::new(mtm, NSRect::ZERO, None);
        root.addSubview(&content);
        let inner = Rc::new(ShelfInner {
            root,
            content,
            state: RefCell::new(TrayState::default()),
            drag_active: Cell::new(false),
            zipping: Cell::new(false),
            pending_status: Arc::new(Mutex::new(None)),
            bounds: Cell::new(rect(0.0, 0.0, 740.0, 180.0)),
        });
        ACTIVE_SHELF.with(|slot| slot.replace(Some(Rc::downgrade(&inner))));
        inner.render();
        Self(inner)
    }

    pub fn view(&self) -> &NSView {
        &self.0.root
    }

    pub fn clear(&self) {
        self.0.state.borrow_mut().clear();
        self.0.drag_active.set(false);
        self.0.render();
    }

    pub fn set_drag_hover(&self, hover: bool) {
        if self.0.drag_active.replace(hover) != hover {
            self.0.render();
        }
    }

    pub fn stage_paths(&self, paths: Vec<PathBuf>) -> usize {
        let added = self.0.state.borrow_mut().add_paths(paths);
        self.0.drag_active.set(false);
        self.0.render();
        added
    }

    pub fn layout(&self, frame: NSRect) {
        self.0.root.setFrame(frame);
        self.0
            .bounds
            .set(rect(0.0, 0.0, frame.size.width, frame.size.height));
        self.0.render();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_dedups_caps_at_16_and_formats_paths() {
        let dir = std::env::temp_dir().join(format!("agent-halo-tray-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut files = Vec::new();
        for i in 0..20 {
            let p = dir.join(format!("file-{i}.txt"));
            fs::write(&p, b"hi").unwrap();
            files.push(p);
        }
        let mut tray = TrayState::default();
        assert_eq!(tray.add_paths(files[..2].iter().cloned()), 2);
        assert_eq!(tray.add_paths(files[..2].iter().cloned()), 0);
        assert_eq!(tray.add_paths(files.iter().cloned()), MAX_TRAY_ITEMS - 2);
        assert_eq!(tray.items().len(), MAX_TRAY_ITEMS);
        assert_eq!(tray.formatted_paths().lines().count(), MAX_TRAY_ITEMS);
        tray.remove(0);
        assert_eq!(tray.items().len(), MAX_TRAY_ITEMS - 1);
        tray.clear();
        assert!(tray.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn safe_zip_destination_avoids_collisions_and_strips_unsafe_chars() {
        let dir = std::env::temp_dir().join(format!("agent-halo-zip-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let first = safe_zip_destination(&dir, "my/bad:name");
        assert_eq!(first.file_name().unwrap(), "mybadname.zip");
        fs::write(&first, b"x").unwrap();
        let second = safe_zip_destination(&dir, "my/bad:name");
        assert_eq!(second.file_name().unwrap(), "mybadname-2.zip");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn zip_preserves_nested_duplicate_names_and_does_not_dereference_symlinks() {
        let dir =
            std::env::temp_dir().join(format!("agent-halo-zip-nested-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let stage = dir.join("stage");
        let out = dir.join("out");
        let secret = dir.join("outside.txt");
        fs::create_dir_all(stage.join("src")).unwrap();
        fs::create_dir_all(stage.join("tests")).unwrap();
        fs::create_dir_all(&out).unwrap();
        fs::write(stage.join("src").join("lib.rs"), b"pub fn a() {}").unwrap();
        fs::write(stage.join("tests").join("lib.rs"), b"#[test] fn t() {}").unwrap();
        fs::write(&secret, b"DO_NOT_COPY_CONTENTS").unwrap();
        std::os::unix::fs::symlink(&secret, stage.join("link.txt")).unwrap();

        let mut tray = TrayState::default();
        assert_eq!(tray.add_paths([stage]), 1);
        let dest = zip_items_to_dir(tray.items(), &out).expect("nested zip succeeds");
        assert!(dest.is_file());
        let listing = Command::new("/usr/bin/unzip")
            .args(["-Z1"])
            .arg(&dest)
            .output()
            .expect("unzip lists archive");
        assert!(listing.status.success());
        let text = String::from_utf8_lossy(&listing.stdout);
        assert!(text.contains("stage/src/lib.rs"));
        assert!(text.contains("stage/tests/lib.rs"));
        // Verify symlink entry itself is stored as a symlink (`l` mode), not dereferenced regular file.
        let details = Command::new("/usr/bin/unzip")
            .args(["-Z"])
            .arg(&dest)
            .output()
            .expect("unzip details");
        let detail_text = String::from_utf8_lossy(&details.stdout);
        assert!(
            detail_text
                .lines()
                .any(|line| line.starts_with('l') && line.ends_with("stage/link.txt")),
            "expected symlink mode for stage/link.txt, got:\n{detail_text}"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
