use std::cell::OnceCell;
use std::rc::Rc;
use std::time::Duration;

use halo_core::presence::SessionStatus;
use halo_core::sessions::SessionSummary;
use halo_pet::{
    Loadout, MotionMap, PetIdentity, Presence, SpriteFrame, SpriteRenderer, SpriteSurface,
};
use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::NSView;
use objc2_foundation::{NSObject, NSPoint, NSRect, NSSize};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Appearance {
    pub(crate) identity: PetIdentity,
    pub(crate) loadout: Loadout,
    pub(crate) motion: MotionMap,
}

#[derive(Default)]
pub(crate) struct Artwork(OnceCell<Option<Rc<SpriteRenderer>>>);

struct ArtworkFrame {
    renderer: Rc<SpriteRenderer>,
    frame: SpriteFrame,
}

define_class!(
    // SAFETY: Drawing is confined to the AppKit main thread.
    #[unsafe(super(NSView, objc2_app_kit::NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloSessionPetThumbnail"]
    #[ivars = ArtworkFrame]
    struct Thumbnail;

    impl Thumbnail {
        #[unsafe(method(drawRect:))]
        fn draw(&self, _dirty: NSRect) {
            let bounds = self.bounds();
            let size = bounds.size.width.min(bounds.size.height);
            let body = NSRect::new(
                NSPoint::new(
                    (bounds.size.width - size) / 2.0,
                    (bounds.size.height - size) / 2.0,
                ),
                NSSize::new(size, size),
            );
            self.ivars().renderer.draw(&self.ivars().frame, body, None);
        }
    }
);

impl Artwork {
    pub(crate) fn view(
        &self,
        appearance: Appearance,
        row: &SessionSummary,
        bounds: NSRect,
        mtm: MainThreadMarker,
    ) -> Option<Retained<NSView>> {
        use halo_pet::SessionStatus as PetStatus;
        let renderer = self
            .0
            .get_or_init(|| SpriteRenderer::new(mtm).ok().map(Rc::new))
            .as_ref()?
            .clone();
        let status = match row.status {
            SessionStatus::Idle => PetStatus::Idle,
            SessionStatus::Working => PetStatus::Working,
            SessionStatus::Attention => PetStatus::Attention,
            SessionStatus::Inactive => PetStatus::Inactive,
            SessionStatus::Done => PetStatus::Done,
            SessionStatus::Error => PetStatus::Error,
        };
        let frame = SpriteFrame::sample(
            appearance.identity,
            appearance.loadout,
            SpriteSurface::Session,
            Presence {
                status,
                ..Presence::default()
            },
            appearance.motion,
            Duration::ZERO,
            true,
        );
        let view = Thumbnail::alloc(mtm).set_ivars(ArtworkFrame { renderer, frame });
        // SAFETY: NSView's designated frame initializer.
        let view: Retained<Thumbnail> = unsafe { msg_send![super(view), initWithFrame: bounds] };
        Some(Retained::into_super(view))
    }
}
