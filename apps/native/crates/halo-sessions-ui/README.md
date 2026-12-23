# Native Sessions view

The crate exposes a main-thread AppKit board for Agent Halo. Mount
`SessionsView::view()` below the shell header. The view follows parent frame
resizes. It uses separate card scrollers at wider sizes and a single vertical
scroller on narrow boards. The shell can include `keyboard_controls()` in
its Tab loop and call `handle_escape()` before closing. Call
`disarm_history_confirmation()` when hiding the mounted view on a tab switch.

Feed `apply` the current visible `PresenceProjection`, newest-first visible
recent events, the projection time and the selected `SessionDetail`. When
`SelectionChanged(Some(id))` fires, the host can fetch the scoped detail from
`PresenceStore` and call `set_detail`. Use `selected_session_id()` during
subsequent refreshes. A row disappearing from the visible projection returns
the view to the overview and sends `SelectionChanged(None)`.

- `Focus` identifies the conversation for the host to resolve through guarded
  terminal focus. Report the actual result or errors through `set_notice`.
- `DismissCompleted` carries the completed row, group, or section members.
  `DeleteHistory` carries the selected row or the entire inactive workspace group.
  Each target includes its observed timestamp and status. Revalidate the
  targets against the current store before persisting and refresh the projection
  after applying the effect. Bulk clear and local-history deletion use a
  four-second confirmation that resets when its scope changes.
- `set_pet_renderer` accepts a host factory for optional row and detail artwork.
  The factory receives the source summary and frame and may return a fresh
  view. The status marker is always derived from the summary.

The smoke runs the board in an offscreen AppKit window with synthetic protocol
events. From this crate run `cargo test --locked` for the assertions, or
`cargo run --locked --example render-smoke -- target/render-smoke` to also
write overview, detail, empty/error and compact screenshots.
