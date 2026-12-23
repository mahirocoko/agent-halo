use std::rc::Rc;

use halo_design::tokens;
use halo_system::local_services::{LocalService, LocalServiceKind};
use objc2::MainThreadOnly;
use objc2_app_kit::{NSAccessibility, NSCell, NSFont, NSTextAlignment, NSTextField, NSView};
use objc2_foundation::NSString;

use crate::controller::{Control, Inner, ListenerKey, State};
use crate::model::{AgentHost, Panel, Pressure, bytes, cpu, pressure, widths};
use crate::native::{
    Canvas, Column, DividerRange, GAP, HEADER_CARD_TOP, button, card_with_id, color, divider,
    dot_matrix, mono_text, paint, rect, scroller, segmented_led, stack_card_with_id, symbol_button,
    symbol_icon, symbol_icon_regular, text, text_centered_semibold,
};

const COMPACT_CONTENT_WIDTH: f64 = 616.0;

fn layout(inner: &Rc<Inner>, root: &NSView, state: &State, panel: Panel) -> (f64, f64, f64) {
    let bounds = root.bounds().size;
    if bounds.width <= COMPACT_CONTENT_WIDTH {
        return (bounds.width, bounds.width, bounds.height);
    }
    let available = (bounds.width - GAP).max(1.0);
    let minimum = 138.0_f64.min(available / 2.0);
    let ratios = if panel == Panel::Runtime {
        state.preferences.runtime_widths
    } else {
        state.preferences.services_widths
    };
    let sizes = widths(&ratios, available, minimum);
    let overview = sizes[0];
    let label = if panel == Panel::Runtime {
        "Resize Runtime overview and process pressure"
    } else {
        "Resize Services overview and listening services"
    };
    let weak = Rc::downgrade(inner);
    divider(
        root,
        rect(overview, 0.0, GAP, bounds.height),
        label,
        DividerRange {
            value: overview,
            minimum,
            maximum: available - minimum,
        },
        move |movement| {
            if movement == 0.0 || available <= 2.0 * minimum {
                return;
            }
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let left = (overview + movement).clamp(minimum, available - minimum) / available;
            inner.preferences_changed(panel, |prefs| {
                let target = if panel == Panel::Runtime {
                    &mut prefs.runtime_widths
                } else {
                    &mut prefs.services_widths
                };
                *target = [left, 1.0 - left];
            });
        },
    );
    (overview, sizes[1], bounds.height)
}

fn refresh(inner: &Rc<Inner>, parent: &NSView, width: f64, panel: Panel, busy: bool) {
    let name = if panel == Panel::Runtime {
        "Runtime"
    } else {
        "Services"
    };
    let label = format!("{} {name}", if busy { "Refreshing" } else { "Refresh" });
    if busy {
        let compact = width < 164.0;
        let status_w = if compact { 48.0 } else { 80.0 };
        let status = text(
            parent,
            rect((width - status_w).max(0.0), 3.0, status_w, 20.0),
            if compact { "Sync…" } else { "Refreshing…" },
            10.0,
            true,
            tokens::INK_SECONDARY,
        );
        status.setAlignment(NSTextAlignment::Right);
        status.setAccessibilityLabel(Some(&NSString::from_str(&label)));
        return;
    }
    let _button = symbol_button(
        parent,
        rect((width - 28.0).max(0.0), 0.0, 28.0, 28.0),
        "arrow.clockwise",
        &label,
        true,
        inner.action(
            |inner, panel| {
                inner.start(panel, true);
                inner.render(panel);
            },
            panel,
        ),
    );
}

fn summary(column: &mut Column, title: &str, count: usize, tone: u32) {
    let right = (column.width - 28.0).max(0.0);
    let frame = rect(right, column.y + 2.0, 26.0, 16.0);
    paint(
        &column.view,
        frame,
        tone,
        8.0,
        if count > 0 { 0.22 } else { 0.08 },
    );
    let amount = text(
        &column.view,
        frame,
        &count.to_string(),
        10.0,
        true,
        if count > 0 { tone } else { column.muted },
    );
    amount.setAlignment(NSTextAlignment::Center);
    text(
        &column.view,
        rect(0.0, column.y + 1.0, right - 4.0, 18.0),
        title,
        10.0,
        true,
        column.ink,
    );
    column.gap(23.0);
}

fn empty_state(column: &mut Column, symbol: &str, title: &str, helper: &str) {
    column.gap(28.0);
    let icon_w = 30.0;
    let icon_h = 26.0;
    let icon_x = ((column.width - icon_w) / 2.0).max(0.0);
    symbol_icon_regular(
        &column.view,
        rect(icon_x, column.y, icon_w, icon_h),
        symbol,
        22.0,
        tokens::INK_SECONDARY,
        0.45,
    );
    column.gap(icon_h + 10.0);
    text_centered_semibold(
        &column.view,
        rect(0.0, column.y, column.width, 20.0),
        title,
        13.5,
        column.ink,
    );
    column.gap(25.0);
    let field =
        NSTextField::wrappingLabelWithString(&NSString::from_str(helper), column.view.mtm());
    field.setFont(Some(&NSFont::systemFontOfSize(11.0)));
    field.setTextColor(Some(&color(column.muted, 1.0)));
    field.setAlignment(NSTextAlignment::Center);
    let text_w = (column.width - 24.0).clamp(120.0, 280.0).min(column.width);
    let text_x = ((column.width - text_w) / 2.0).max(0.0);
    let height = field
        .cell()
        .and_then(|cell| cell.downcast::<NSCell>().ok())
        .map_or(18.0, |cell| {
            cell.cellSizeForBounds(rect(0.0, 0.0, text_w, 90.0)).height
        })
        .clamp(16.0, 90.0)
        .ceil();
    field.setFrame(rect(text_x, column.y, text_w, height));
    column.view.addSubview(&field);
    column.gap(height + 16.0);
}

fn cpu_dot_matrix(cpu_values: &[f64], columns: usize) -> Vec<f64> {
    let mut out = vec![0.0; columns];
    if cpu_values.is_empty() || columns == 0 {
        return out;
    }
    let peak = cpu_values
        .iter()
        .copied()
        .fold(0.0_f64, f64::max)
        .max(100.0);
    // Distribute actual live host samples across the columns without inventing synthetic load.
    for (i, slot) in out.iter_mut().enumerate() {
        let sample_idx = i * cpu_values.len() / columns;
        let sample = cpu_values[sample_idx];
        *slot = if sample > 0.0 {
            (sample / peak).clamp(0.0, 1.0)
        } else {
            0.0
        };
    }
    if let Some(last) = out.last_mut() {
        let max_cpu = cpu_values.iter().copied().fold(0.0_f64, f64::max);
        *last = if max_cpu > 0.0 {
            (max_cpu / peak).clamp(0.0, 1.0)
        } else {
            0.0
        };
    }
    out
}

pub(crate) fn render_runtime(inner: &Rc<Inner>, root: &NSView, state: &State) {
    let (overview_width, detail_width, height) = layout(inner, root, state, Panel::Runtime);
    let mut overview = Column::new(root.mtm(), overview_width - 20.0, false);
    let mut detail = Column::new(root.mtm(), detail_width - 20.0, false);

    let pending = state.runtime_loading();
    let ended = state.ended.len();
    let live = state
        .groups
        .iter()
        .filter(|group| group.runtime.is_some() && !state.ended.contains(&group.key));
    let omitted = live.clone().count().saturating_sub(64);
    let mut rows: Vec<_> = live
        .take(64)
        .filter(|group| !state.hidden.contains(&group.key))
        .map(|group| {
            let sample = state.runtime.get(&group.key);
            let (level, reason) = pressure(sample, group.primary.quiet);
            (group, sample, level, reason)
        })
        .collect();
    rows.sort_by_key(|(_, snapshot, pressure, _)| {
        std::cmp::Reverse((
            *pressure,
            snapshot
                .and_then(|s| s.host.as_ref())
                .map_or(0, |host| host.physical_footprint_bytes),
        ))
    });
    let critical = rows
        .iter()
        .filter(|(_, _, level, _)| *level == Pressure::Critical)
        .count();
    let warning = rows
        .iter()
        .filter(|(_, _, level, _)| matches!(level, Pressure::Elevated | Pressure::High))
        .count();
    let unavailable = rows
        .iter()
        .filter(|(_, _, level, _)| *level == Pressure::Unavailable)
        .count();

    let cpu_samples: Vec<f64> = rows
        .iter()
        .filter_map(|(_, snapshot, _, _)| {
            let sample =
                (*snapshot).filter(|s| s.status == crate::runtime_usage::RuntimeUsageStatus::Ok)?;
            let host = sample
                .host
                .as_ref()
                .and_then(|m| m.cpu_percent)
                .unwrap_or(0.0);
            let kids = sample
                .children
                .as_ref()
                .and_then(|m| m.cpu_percent)
                .unwrap_or(0.0);
            Some(host + kids)
        })
        .collect();

    refresh(
        inner,
        &overview.view,
        overview.width,
        Panel::Runtime,
        pending,
    );
    symbol_icon(
        &overview.view,
        rect(0.0, 5.0, 16.0, 16.0),
        "cpu",
        13.5,
        tokens::ACCENT_RUNTIME,
        0.96,
    );
    let trailing_reserve = if pending {
        if overview.width < 164.0 { 74.0 } else { 106.0 }
    } else {
        54.0
    };
    text(
        &overview.view,
        rect(
            21.0,
            4.0,
            (overview.width - trailing_reserve).max(16.0),
            20.0,
        ),
        "Runtime",
        14.0,
        true,
        tokens::ACCENT_RUNTIME,
    );
    overview.gap(34.0);
    let count_str = rows.len().to_string();
    let count_w = (count_str.len() as f64 * 19.5).clamp(24.0, 78.0);
    mono_text(
        &overview.view,
        rect(0.0, overview.y, count_w, 36.0),
        &count_str,
        32.0,
        overview.ink,
    );
    text(
        &overview.view,
        rect(
            count_w + 6.0,
            overview.y + 15.0,
            (overview.width - count_w - 6.0).max(20.0),
            16.0,
        ),
        "official hosts",
        10.5,
        false,
        overview.muted,
    );
    overview.gap(50.0);
    let dot_cols = if overview.width > 260.0 {
        ((overview.width / 11.0).floor() as usize).clamp(18, 42)
    } else {
        18
    };
    dot_matrix(
        &overview.view,
        rect(0.0, overview.y, overview.width, 48.0),
        cpu_dot_matrix(&cpu_samples, dot_cols),
        5,
        tokens::ACCENT_RUNTIME,
    );
    overview.gap(64.0);
    summary(&mut overview, "Critical", critical, tokens::STATUS_DANGER);
    summary(
        &mut overview,
        "Elevated or high",
        warning,
        tokens::STATUS_WARNING,
    );
    summary(
        &mut overview,
        "Unavailable",
        unavailable,
        tokens::STATUS_NEUTRAL,
    );
    overview.gap(10.0);
    if ended > 0 {
        overview.note(&format!("{ended} ended hidden"));
    }
    if omitted > 0 {
        overview.note(&format!("{omitted} older not sampled"));
    }
    overview.note("Read-only · 100% CPU equals one logical core");

    if let Some(error) = &state.runtime_error {
        detail.note(error);
    }
    if rows.is_empty() {
        if ended > 0 {
            empty_state(
                &mut detail,
                "cpu",
                "No live agent processes",
                &format!("{ended} ended runtime records hidden"),
            );
        } else {
            empty_state(
                &mut detail,
                "cpu",
                "No running official agent processes",
                "Codex, Claude Code, Cursor, and Antigravity processes appear here automatically.",
            );
        }
    }

    for (group, snapshot, level, reason) in rows {
        let mut row = Column::new(root.mtm(), (detail.width - 20.0).max(1.0), false);
        let trailing = if level == Pressure::Unavailable {
            28.0
        } else {
            0.0
        };
        let left = (row.width - trailing - 79.0).max(36.0);
        text(
            &row.view,
            rect(0.0, 0.0, left, 19.0),
            &group.primary.project,
            12.0,
            true,
            row.ink,
        );
        text(
            &row.view,
            rect(left, 1.0, 77.0, 17.0),
            level.title(),
            10.0,
            true,
            level.color(),
        );
        if level == Pressure::Unavailable {
            let key = group.key.clone();
            let hide = button(
                &row.view,
                rect(row.width - 26.0, 0.0, 26.0, 20.0),
                "×",
                true,
                inner.action(
                    |inner, key| {
                        inner.data.borrow_mut().hidden.insert(key);
                        inner.render(Panel::Runtime);
                    },
                    key,
                ),
            );
            let label = NSString::from_str(&format!(
                "Hide unavailable runtime row for {}",
                group.primary.project
            ));
            hide.setAccessibilityLabel(Some(&label));
            hide.setAccessibilityIdentifier(Some(&label));
        }
        row.gap(19.0);
        if group.count == 1 {
            row.line(&group.primary.conversation_id, 10.0, false, row.muted);
        } else {
            row.line(
                &format!("Shared by {} conversations", group.count),
                10.0,
                false,
                row.muted,
            );
        }
        let snapshot =
            snapshot.filter(|sample| sample.status == crate::runtime_usage::RuntimeUsageStatus::Ok);
        let host = snapshot.and_then(|s| s.host.as_ref());
        let children = snapshot.and_then(|s| s.children.as_ref());
        let combined_cpu = host.and_then(|m| m.cpu_percent).unwrap_or(0.0)
            + children.and_then(|m| m.cpu_percent).unwrap_or(0.0);
        if host.is_some() || children.is_some() {
            row.gap(2.0);
            let segs = ((row.width / 10.0).floor() as usize).clamp(10, 22);
            let bar_color = match level {
                Pressure::Critical => tokens::STATUS_DANGER,
                Pressure::Elevated | Pressure::High => tokens::STATUS_WARNING,
                _ => tokens::ACCENT_RUNTIME,
            };
            segmented_led(
                &row.view,
                rect(0.0, row.y, row.width, 6.0),
                (combined_cpu / 200.0).clamp(0.0, 1.0),
                segs,
                bar_color,
            );
            row.gap(11.0);
        }
        let host_title = group.common_host.map_or("Agent host", AgentHost::label);
        row.row(
            host_title,
            &format!(
                "{} · {}",
                bytes(host.map(|m| m.physical_footprint_bytes)),
                cpu(host.and_then(|m| m.cpu_percent))
            ),
        );
        let count = children.map_or_else(|| "—".into(), |m| m.process_count.to_string());
        row.row(
            "Subprocesses",
            &format!(
                "{} · {} · {count}",
                bytes(children.map(|m| m.physical_footprint_bytes)),
                cpu(children.and_then(|m| m.cpu_percent))
            ),
        );
        row.note(&format!("{reason} · PID {}", group.key.0));
        detail.inset_glass(row, 0xffffff, 0.05, 0.08, 10.0, 10.0);
    }

    mount_cards(inner, root, Panel::Runtime, height, overview, detail);
}

fn endpoint(service: &LocalService) -> String {
    let address = &service.bind_address;
    if address.contains(':') && !address.starts_with('[') {
        format!("[{address}]:{}", service.port)
    } else {
        format!("{address}:{}", service.port)
    }
}

fn uptime(start: Option<u64>) -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let Some(start) = start else {
        return "Unavailable".into();
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let Some(age) = now.checked_sub(start).map(|ms| ms / 1000) else {
        return "Unavailable".into();
    };
    if age >= 86400 {
        format!("{}d {}h ago", age / 86400, age % 86400 / 3600)
    } else if age >= 3600 {
        format!("{}h {}m ago", age / 3600, age % 3600 / 60)
    } else if age >= 60 {
        format!("{}m ago", age / 60)
    } else {
        format!("{age}s ago")
    }
}

fn service_row(
    inner: &Rc<Inner>,
    state: &State,
    detail: &Column,
    service: &LocalService,
) -> Column {
    let mut row = Column::new(detail.view.mtm(), (detail.width - 20.0).max(1.0), false);
    let key = ListenerKey::new(service);
    let expanded = state.expanded.as_ref() == Some(&key);
    let name = service
        .http_title
        .as_deref()
        .filter(|title| !title.is_empty())
        .unwrap_or(&service.process_name);
    let open = state.service_url(service).is_some();
    let trailing = if open { 51.0 } else { 0.0 };
    let disclosure = format!(
        "{} {name} service details on port {}",
        if expanded { "Collapse" } else { "Expand" },
        service.port
    );
    let disclose = button(
        &row.view,
        rect(11.0, 0.0, row.width - trailing - 11.0, 22.0),
        name,
        !state.service_busy(),
        inner.action(Inner::toggle_listener, key.clone()),
    );
    let label = NSString::from_str(&disclosure);
    disclose.disclosure(expanded);
    disclose.setAccessibilityLabel(Some(&label));
    disclose.setAccessibilityExpanded(expanded);
    disclose.setAccessibilityIdentifier(Some(&NSString::from_str(&format!(
        "Listener {} · PID {} · {:?}",
        endpoint(service),
        service.process_id,
        service.process_start_time_ms
    ))));
    paint(
        &row.view,
        rect(1.0, 8.0, 6.0, 6.0),
        if service.web_frontend {
            tokens::STATUS_HEALTHY
        } else {
            tokens::STATUS_NEUTRAL
        },
        3.0,
        if service.web_frontend { 1.0 } else { 0.45 },
    );
    if open {
        let launch = button(
            &row.view,
            rect(row.width - 48.0, 0.0, 48.0, 22.0),
            "Open",
            true,
            inner.action(Inner::open_listener, key.clone()),
        );
        let label = NSString::from_str(&format!("Open {name} on port {}", service.port));
        launch.setAccessibilityLabel(Some(&label));
        launch.setAccessibilityIdentifier(Some(&label));
    }
    row.gap(23.0);
    row.note(&format!(
        "{} · {} · {}",
        endpoint(service),
        service.process_name,
        if service.kind == LocalServiceKind::Http {
            "HTTP"
        } else {
            "TCP"
        }
    ));
    if let Some(owner) = &service.owner {
        let host = AgentHost::label_for(owner.source_kind.as_deref());
        let label = if owner.related_conversation_count > 1 {
            format!("Started by {host} · shared host")
        } else {
            format!("Started by {host} · {}", owner.project)
        };
        row.note(&label);
    }
    if !expanded {
        return row;
    }

    row.gap(4.0);
    row.row(
        "Process",
        &format!("{} · PID {}", service.process_name, service.process_id),
    );
    let started = uptime(service.process_start_time_ms);
    row.row(
        "Started",
        &service
            .user_id
            .map_or_else(|| started.clone(), |uid| format!("{started} · UID {uid}")),
    );
    row.row(
        "Memory",
        &format!(
            "{} footprint · {} resident",
            bytes(service.physical_footprint_bytes),
            bytes(service.resident_size_bytes)
        ),
    );
    let parent = service.parent_process_name.as_deref().unwrap_or("Unknown");
    row.row(
        "Parent",
        &service
            .parent_process_id
            .map_or_else(|| parent.to_owned(), |pid| format!("{parent} · PID {pid}")),
    );
    let all = matches!(service.bind_address.as_str(), "0.0.0.0" | "::" | "*");
    row.row(
        "Bind",
        &format!(
            "{} · {}",
            service.bind_address,
            if all {
                "all interfaces"
            } else {
                "specific interface"
            }
        ),
    );
    if let Some(path) = &service.executable_path {
        row.row("Executable", path);
    }
    if let Some(path) = &service.cwd {
        row.row("Working directory", path);
    }
    row.gap(6.0);

    if let Some((_, mode)) = state
        .confirmation
        .as_ref()
        .filter(|(target, _)| *target == key)
    {
        let (warning, confirm) = if *mode == Control::Force {
            (
                format!(
                    "Force kill {} (PID {})? Unsaved work may be lost.",
                    service.process_name, service.process_id
                ),
                "Force kill",
            )
        } else {
            (
                format!(
                    "Stop {} (PID {})? This ends every listener owned by this process.",
                    service.process_name, service.process_id
                ),
                "Stop process",
            )
        };
        let mut callout = Column::new(row.view.mtm(), (row.width - 16.0).max(1.0), false);
        callout.note(&warning);
        let btn_gap = 6.0;
        let half_w = ((callout.width - btn_gap) / 2.0).max(1.0);
        button(
            &callout.view,
            rect(0.0, callout.y, half_w, 24.0),
            "Cancel",
            true,
            inner.action(Inner::cancel_confirmation, ()),
        );
        button(
            &callout.view,
            rect(half_w + btn_gap, callout.y, half_w, 24.0),
            confirm,
            state.controls_ready(),
            inner.action(Inner::confirm, (key, *mode)),
        )
        .destructive();
        callout.gap(25.0);
        row.inset_tinted(callout, 0x261215, 0.24, 8.0);
    } else if !state.session_targets_known() {
        row.note("Waiting for trusted session identities");
    } else if service.control_available && service.process_start_time_ms.is_some() {
        let (label, mode) = if state
            .force
            .as_ref()
            .is_some_and(|(target, _)| *target == key)
        {
            ("Force kill…", Control::Force)
        } else {
            ("Stop process…", Control::Stop)
        };
        row.buttons(
            2,
            0,
            label,
            state.controls_ready(),
            inner.action(Inner::request_confirmation, (key, mode)),
        );
        row.gap(25.0);
    } else {
        row.note(
            service
                .control_unavailable_reason
                .as_deref()
                .unwrap_or("Process identity unavailable"),
        );
    }
    row
}

pub(crate) fn render_services(inner: &Rc<Inner>, root: &NSView, state: &State) {
    let (overview_width, detail_width, height) = layout(inner, root, state, Panel::Services);
    let mut overview = Column::new(root.mtm(), overview_width - 20.0, false);
    let mut detail = Column::new(root.mtm(), detail_width - 20.0, false);
    let mut groups: [Vec<&LocalService>; 3] = Default::default();
    for service in &state.services {
        let group = if service.web_frontend {
            0
        } else if service.owner.is_some() {
            1
        } else {
            2
        };
        groups[group].push(service);
    }
    for services in &mut groups {
        services.sort_by_key(|service| {
            (
                service.port,
                service.process_id,
                service.bind_address.as_str(),
            )
        });
    }
    let loading = state.services_loading();
    let services_busy = loading || state.service_busy();
    refresh(
        inner,
        &overview.view,
        overview.width,
        Panel::Services,
        services_busy,
    );
    symbol_icon(
        &overview.view,
        rect(0.0, 5.0, 16.0, 16.0),
        "server.rack",
        13.5,
        tokens::ACCENT_SERVICES,
        0.96,
    );
    let services_reserve = if services_busy {
        if overview.width < 164.0 { 74.0 } else { 106.0 }
    } else {
        54.0
    };
    text(
        &overview.view,
        rect(
            21.0,
            4.0,
            (overview.width - services_reserve).max(16.0),
            20.0,
        ),
        "Services",
        14.0,
        true,
        tokens::ACCENT_SERVICES,
    );
    overview.gap(34.0);
    let total_listeners = state.services.len();
    let count_str = total_listeners.to_string();
    let count_w = (count_str.len() as f64 * 19.5).clamp(24.0, 78.0);
    mono_text(
        &overview.view,
        rect(0.0, overview.y, count_w, 36.0),
        &count_str,
        32.0,
        overview.ink,
    );
    text(
        &overview.view,
        rect(
            count_w + 6.0,
            overview.y + 15.0,
            (overview.width - count_w - 6.0).max(20.0),
            16.0,
        ),
        "local listeners",
        10.5,
        false,
        overview.muted,
    );
    overview.gap(50.0);
    let segs = ((overview.width / 10.0).floor() as usize).clamp(10, 18);
    let health_fraction = if total_listeners == 0 {
        0.0
    } else {
        (groups[0].len() + groups[1].len()) as f64 / total_listeners as f64
    };
    segmented_led(
        &overview.view,
        rect(0.0, overview.y, overview.width, 8.0),
        health_fraction.max(if total_listeners > 0 { 0.12 } else { 0.0 }),
        segs,
        tokens::ACCENT_SERVICES,
    );
    overview.gap(24.0);
    for ((label, tone), group) in [
        ("Web frontends", tokens::STATUS_HEALTHY),
        ("Agent services", tokens::ACCENT_SERVICES),
        ("Other listeners", tokens::STATUS_NEUTRAL),
    ]
    .into_iter()
    .zip(&groups)
    {
        summary(&mut overview, label, group.len(), tone);
    }
    overview.gap(10.0);
    if loading {
        overview.note(if state.services.is_empty() {
            "Checking local listeners…"
        } else {
            "Checking web apps…"
        });
    }
    overview.note("Web evidence first · trusted agent ancestry · Stop requires confirmation");

    for message in [
        &state.service_error,
        &state.http_error,
        &state.notice,
        &state.service_link_error,
    ]
    .into_iter()
    .flatten()
    {
        detail.note(message);
    }
    if state.services.is_empty() && !loading && state.service_error.is_none() {
        empty_state(
            &mut detail,
            "server.rack",
            "No local listeners detected",
            "Start a local service to see it here.",
        );
    }
    for (label, group) in [
        "Detected web frontends",
        "Agent services",
        "Other listeners",
    ]
    .into_iter()
    .zip(&groups)
    {
        if group.is_empty() {
            continue;
        }
        detail.title(&format!("{label}  ·  {}", group.len()), 11.0);
        detail.gap(3.0);
        for service in group {
            detail.inset_glass(
                service_row(inner, state, &detail, service),
                0xffffff,
                0.05,
                0.08,
                10.0,
                10.0,
            );
        }
    }

    mount_cards(inner, root, Panel::Services, height, overview, detail);
}

fn mount_cards(
    inner: &Rc<Inner>,
    root: &NSView,
    panel: Panel,
    height: f64,
    overview: Column,
    detail: Column,
) {
    let (title, detail_title, accent) = if panel == Panel::Runtime {
        ("Runtime", "Process pressure", tokens::ACCENT_RUNTIME)
    } else {
        ("Services", "Listening services", tokens::ACCENT_SERVICES)
    };
    let width = root.bounds().size.width;
    if width <= COMPACT_CONTENT_WIDTH {
        let overview_height = (overview.y + 24.0).max(210.0);
        let detail_height = (detail.y + HEADER_CARD_TOP + 8.0).max(420.0);
        let tray = scroller(root, rect(0.0, 0.0, width, height), false);
        tray.setAccessibilityIdentifier(Some(&NSString::from_str(&format!("{title} tray"))));
        let doc = Canvas::plain(
            root.mtm(),
            rect(0.0, 0.0, width, overview_height + GAP + detail_height),
        );
        stack_card_with_id(
            &doc,
            rect(0.0, 0.0, width, overview_height),
            Some(accent),
            None,
            Some(title),
            overview,
        );
        stack_card_with_id(
            &doc,
            rect(0.0, overview_height + GAP, width, detail_height),
            Some(accent),
            Some(("", detail_title)),
            Some(detail_title),
            detail,
        );
        tray.setDocumentView(Some(&doc));
        inner.remember_scroll(panel, "tray", tray);
        return;
    }
    let overview_width = overview.width + 20.0;
    let detail_width = detail.width + 20.0;
    let overview = card_with_id(
        root,
        rect(0.0, 0.0, overview_width, height),
        Some(accent),
        None,
        Some(title),
        overview,
    );
    let detail = card_with_id(
        root,
        rect(overview_width + GAP, 0.0, detail_width, height),
        Some(accent),
        Some(("", detail_title)),
        Some(detail_title),
        detail,
    );
    inner.remember_scroll(panel, "overview", overview);
    inner.remember_scroll(panel, "detail", detail);
}
