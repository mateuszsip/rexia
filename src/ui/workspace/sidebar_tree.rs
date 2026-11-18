//! The sidebar's contents, the same along any edge: the hosts with their sessions and each
//! expanded session's tabs, or the filter's matches, or Activity, with the filter and host
//! menu before them and New Session and Add Host after. Down a side they're a column under
//! the filter; along the top or bottom they run across one row that scrolls sideways.
use super::{
    SIDEBAR_HOVER, SIDEBAR_SELECTED, Workspace, activity_mark, close_guard, disclosure_color,
    dragging, hover_card, muted_mark, sidebar::sidebar_list, tab_icons,
};
use crate::{
    rex::{activity::ProgramState, host::HostModel, view::View},
    ui::{
        components::{heading, small_icon_button},
        icons::icon,
        theme::Theme,
        titles,
    },
};
use gpui::{
    AnyElement, Context, Div, MouseButton, SharedString, Window, div, prelude::*, px, relative,
};

/// The width of every tab in a row: along the top or bottom, and above the panes.
const TAB_WIDTH: f32 = 180.;

impl Workspace {
    /// The sidebar's contents for this frame, laid out for its edge.
    pub(super) fn render_sidebar_content(
        &self,
        model: &HostModel,
        window: &Window,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let interface = &self.settings.interface;
        let filtering = !self.filter.query.trim().is_empty();
        if self.sidebar_horizontal() {
            let body = if interface.activity_view {
                self.render_sidebar_activity(false, theme, cx)
            } else if filtering {
                self.render_filter_results(theme, cx)
            } else {
                self.sidebar_tree(model, window, theme, cx)
                    .into_any_element()
            };
            return div()
                .flex()
                .items_center()
                .gap(px(8.))
                .size_full()
                .pl(px(10.))
                .child(
                    div()
                        .flex_none()
                        .w(px(220.))
                        .child(self.render_sessions_header(theme, cx)),
                )
                .child(self.sidebar_scroll("sidebar-sessions", div().child(body), theme, cx))
                .child(self.render_sidebar_footer(theme, cx))
                .into_any_element();
        }
        let list = if interface.activity_view {
            self.render_sidebar_activity(false, theme, cx)
        } else {
            let combined = interface.activity_below_sessions;
            let sessions = div()
                .flex()
                .flex_col()
                .flex_none()
                .gap(px(6.))
                .when(combined, |d| d.min_h(relative(0.5)).pb(px(14.)))
                .child(self.render_sessions_header(theme, cx))
                .map(|d| {
                    if filtering {
                        d.child(self.render_filter_results(theme, cx))
                    } else {
                        d.child(self.sidebar_tree(model, window, theme, cx))
                    }
                });
            let content = div().child(sessions).when(combined, |d| {
                d.child(self.track_bounds("sessions-sidebar".into(), cx))
                    .child(self.render_sidebar_activity(true, theme, cx))
            });
            self.sidebar_scroll("sidebar-sessions", content, theme, cx)
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(list)
            .child(self.render_sidebar_footer(theme, cx))
            .into_any_element()
    }

    /// The hosts with their sessions, and each expanded session's tabs: down the sidebar,
    /// or across it along the top or bottom.
    fn sidebar_tree(
        &self,
        visible: &HostModel,
        window: &Window,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let horizontal = self.sidebar_horizontal();
        let tabs_above = self.tabs_above();
        let motion = self.status_motion(cx);
        let hover = self.dragging().is_none();
        let (session_text, tab_text, tab_height) =
            self.settings.interface.sidebar_text_size.metrics();
        let indent = self.settings.interface.sidebar_indent;
        let mut list = sidebar_list(horizontal, if horizontal { 12. } else { 14. });
        let mut any_host = false;
        for (index, host) in self.hosts.iter().enumerate() {
            let host_id = &host.config.id;
            let snapshot;
            let model = if index == self.active {
                visible
            } else {
                snapshot = host.handle.snapshot();
                &snapshot
            };
            if !self.show_sidebar_host(host_id, &model.connection) {
                continue;
            }
            any_host = true;
            let collapsed = self.state.sidebar.collapsed_hosts.contains(host_id);
            let active_host = index == self.active;
            let host_surface = theme.sidebar;
            let status = match &model.connection {
                crate::rex::host::Connection::Connected => None,
                crate::rex::host::Connection::Connecting => Some("Connecting…".to_owned()),
                crate::rex::host::Connection::Disconnected(reason) => Some(reason.clone()),
            };
            let mut group = sidebar_list(horizontal, if horizontal { 6. } else { 2. })
                .flex_none()
                .child(
                    div()
                        .id(SharedString::from(format!("host-row-{host_id}")))
                        .group("host-row")
                        .relative()
                        .flex()
                        .items_center()
                        .h(px(tab_height))
                        .pl(px(6.))
                        .pr(px(4.))
                        .when(horizontal, |d| d.flex_none().max_w(px(200.)))
                        .rounded(theme.radius())
                        .cursor_pointer()
                        .when(hover, |d| d.hover(|d| d.bg(theme.overlay(SIDEBAR_HOVER))))
                        .child(self.track_bounds(format!("host-disclosure:{host_id}"), cx))
                        .on_click(cx.listener({
                            let host_id = host_id.clone();
                            move |ws, _, _, cx| ws.toggle_host_collapsed(&host_id, cx)
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap(px(8.))
                                .text_size(px(tab_text))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(if collapsed {
                                    theme.text_muted
                                } else {
                                    theme.text
                                })
                                .child(self.host_icon(host_id, active_host).unwrap_or_else(|| {
                                    icon("device-desktop")
                                        .flex_none()
                                        .size(px(16.))
                                        .text_color(theme.text_muted)
                                        .into_any_element()
                                }))
                                .child(
                                    div()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .child(host.config.label.clone()),
                                ),
                        )
                        .child(
                            small_icon_button(
                                SharedString::from(format!("host-new-{index}")),
                                "plus",
                                theme.text_muted,
                                theme,
                                cx.listener(move |ws, _, _, cx| ws.new_session(index, cx)),
                            )
                            .invisible()
                            .when(hover, |d| d.group_hover("host-row", |d| d.visible()))
                            .tooltip(self.tip("session.new", None)),
                        ),
                );
            if collapsed {
                list = list.child(group);
                continue;
            }
            if let Some(status) = status {
                group = group.child(
                    div()
                        .px(px(if horizontal { 4. } else { 10. }))
                        .when(!horizontal, |d| d.pb(px(4.)))
                        .when(horizontal, |d| {
                            d.flex_none()
                                .max_w(px(240.))
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                        })
                        .text_size(px(12.))
                        .text_color(theme.error)
                        .child(status),
                );
            }
            let preview = self.sidebar_preview_rows(
                dragging::SidebarList::Sessions(index),
                model
                    .sessions
                    .iter()
                    .map(|session| session.session_id.as_str()),
            );
            let mut sessions: Vec<_> = model.sessions.iter().collect();
            if let Some(preview) = &preview {
                sessions.sort_by_key(|s| preview.order.iter().position(|id| id == &s.session_id));
                if preview.animating && !cx.reduce_motion() {
                    window.request_animation_frame();
                }
            }
            let drop_target = match self.drag_landing() {
                Some(dragging::Landing::TransferTab {
                    host,
                    session,
                    before,
                }) if host == index => Some((session, before)),
                _ => None,
            };
            for session in sessions {
                let selected = active_host && model.selected.as_ref() == Some(&session.session_id);
                let id = session.session_id.clone();
                let expanded = !self.state.sidebar.session_collapsed(host_id, &id);
                // An expanded session's tabs carry its marks, as in Rex; with the tabs above
                // the panes, the session carries them.
                let activity = (!expanded || tabs_above)
                    .then(|| self.session_mark(index, &session.session_id, model))
                    .flatten();
                let (offset, grabbed) = preview.as_ref().map_or((px(0.), false), |preview| {
                    preview.placement(&id, cx.reduce_motion())
                });
                let mut session_group = sidebar_list(horizontal, 2.)
                    .id(SharedString::from(format!("session-group-{index}-{id}")))
                    .relative()
                    .flex_none()
                    .when(horizontal, |d| d.left(offset))
                    .when(!horizontal, |d| d.top(offset))
                    // Across the bar, an open session's tabs share its ground, as indenting
                    // shows they're its own down a side.
                    .when(horizontal && expanded, |d| {
                        d.p(px(2.)).rounded(theme.radius()).bg(theme.overlay(0.04))
                    })
                    .when(grabbed, |d| {
                        d.bg(host_surface)
                            .when(self.sidebar_drag_has_ghost(), |d| d.opacity(0.))
                    })
                    .child(self.track_bounds(format!("session-group:{index}:{id}"), cx))
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "session-{index}-{}",
                                session.session_id
                            )))
                            .relative()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .px(px(4.))
                            .when(!tabs_above, |d| d.h(px(tab_height - 4.)))
                            .when(tabs_above, |d| d.min_h(px(tab_height)).py(px(3.)))
                            .when(!horizontal, |d| d.mt(px(4.)).ml(px(indent)))
                            .when(horizontal, |d| d.flex_none().max_w(px(200.)))
                            .rounded(theme.radius())
                            .cursor_pointer()
                            .text_color(theme.text_muted)
                            .when(hover, |d| d.hover(|d| d.bg(theme.overlay(SIDEBAR_HOVER))))
                            .when(grabbed, |d| d.bg(theme.overlay(0.16)))
                            // A session picked like a tab shows it's the one on screen as the
                            // active tab does.
                            .when(tabs_above && selected, |d| {
                                d.bg(theme.overlay(SIDEBAR_SELECTED)).text_color(theme.text)
                            })
                            .when(
                                drop_target.as_ref().is_some_and(|(target, before)| {
                                    target == &id && before.is_none()
                                }),
                                |d| d.bg(theme.primary.opacity(0.18)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .pl(px(4.))
                                    .child(
                                        div()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .text_size(px(session_text - 0.5))
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(disclosure_color(
                                                theme,
                                                host_surface,
                                                selected,
                                                expanded || tabs_above,
                                            ))
                                            .child(session.label.clone()),
                                    )
                                    .children(
                                        tabs_above
                                            .then(|| {
                                                self.session_subtitle(
                                                    index,
                                                    &session.session_id,
                                                    model,
                                                )
                                            })
                                            .flatten()
                                            .map(|subtitle| {
                                                div()
                                                    .overflow_hidden()
                                                    .text_ellipsis()
                                                    .whitespace_nowrap()
                                                    .text_size(px(session_text - 1.5))
                                                    .text_color(if selected {
                                                        theme.primary
                                                    } else {
                                                        theme.text_muted
                                                    })
                                                    .child(subtitle)
                                            }),
                                    ),
                            )
                            .children(
                                activity.map(|(state, badge)| {
                                    activity_mark(state, badge, &motion, theme)
                                }),
                            )
                            // Row actions, shown while the pointer is on the row.
                            // They overlay the row's right edge instead of taking
                            // space: a display toggle (hidden/flex) between GPUI's
                            // prepaint and paint passes panics ("must call prepaint
                            // before paint") the moment group-hover flips it, so the
                            // strip is always laid out and hides by visibility only —
                            // the activity mark still hugs the row's right edge.
                            .child(
                                div()
                                    .absolute()
                                    .top(px(4.))
                                    .right(px(2.))
                                    .flex()
                                    .gap(px(4.))
                                    .bg(host_surface.blend(theme.overlay(0.06)))
                                    .invisible()
                                    .when(hover, |d| d.group_hover("session-row", |d| d.visible()))
                                    .child(
                                        small_icon_button(
                                            SharedString::from(format!(
                                                "session-new-tab-{index}-{id}"
                                            )),
                                            "plus",
                                            theme.text_muted,
                                            theme,
                                            cx.listener({
                                                let id = id.clone();
                                                move |ws, _, _, cx| {
                                                    ws.set_session_expanded(
                                                        index,
                                                        id.clone(),
                                                        true,
                                                        cx,
                                                    );
                                                    ws.new_tab_in(index, id.clone(), cx);
                                                    cx.notify();
                                                }
                                            }),
                                        )
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation()
                                        })
                                        .relative()
                                        .child(self.track_bounds(
                                            format!("session-new-tab:{index}:{id}"),
                                            cx,
                                        ))
                                        .tooltip(self.tip("client.tab.new", None)),
                                    )
                                    .child(
                                        small_icon_button(
                                            SharedString::from(format!(
                                                "session-close-{index}-{id}"
                                            )),
                                            "x",
                                            theme.text_muted,
                                            theme,
                                            {
                                                let id = id.clone();
                                                cx.listener(move |ws, _, window, cx| {
                                                    cx.stop_propagation();
                                                    ws.close_session(index, id.clone(), window, cx)
                                                })
                                            },
                                        )
                                        .tooltip(self.tip("session.close", None)),
                                    ),
                            )
                            .relative()
                            .group("session-row")
                            .child(self.track_bounds(format!("session:{index}:{id}"), cx))
                            .on_mouse_down(MouseButton::Left, {
                                let id = id.clone();
                                cx.listener(move |ws, event: &gpui::MouseDownEvent, _, _| {
                                    ws.press_session_for_drag(index, id.clone(), event.position);
                                })
                            })
                            .on_mouse_down(MouseButton::Right, {
                                let id = id.clone();
                                cx.listener(move |ws, event: &gpui::MouseDownEvent, _, cx| {
                                    ws.open_session_menu(index, id.clone(), event.position, cx);
                                    cx.stop_propagation();
                                })
                            })
                            .on_click(cx.listener(move |ws, _, _, cx| {
                                if ws.sidebar_drag_consumed {
                                    return;
                                }
                                // With its tabs above the panes, a session is picked like a
                                // tab rather than folded.
                                if tabs_above {
                                    ws.select_session(index, id.clone(), cx);
                                } else {
                                    ws.set_session_expanded(index, id.clone(), !expanded, cx);
                                }
                            })),
                    );
                if expanded
                    && !tabs_above
                    && let Some(view) = model.views.get(&session.session_id)
                {
                    session_group = session_group.children(self.tab_rows(
                        index,
                        &session.session_id,
                        view,
                        model,
                        selected,
                        horizontal,
                        window,
                        theme,
                        cx,
                    ));
                }
                group = group.child(session_group);
            }
            list = list.child(group);
        }
        if !any_host {
            list = list.child(heading("No hosts match", theme));
        }
        list
    }

    /// What a session in a sessions-only sidebar shows under its name: its first tab's git
    /// branch on this computer, else that tab's directory.
    fn session_subtitle(&self, index: usize, session: &str, model: &HostModel) -> Option<String> {
        let first = model.views.get(session)?.windows.first()?;
        let directory = titles::tab_directory(first, model)?;
        let local = self.hosts.get(index)?.handle.endpoint.is_local();
        if local && let Some(branch) = self.cached_branch(&directory) {
            return Some(branch);
        }
        let home = std::env::var("HOME").unwrap_or_default();
        Some(match directory.strip_prefix(&home) {
            Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => {
                format!("~{rest}")
            }
            _ => directory,
        })
    }

    /// The branch checked out at `directory`, read again every few seconds at most.
    fn cached_branch(&self, directory: &str) -> Option<String> {
        const FRESH: std::time::Duration = std::time::Duration::from_secs(5);
        let mut cache = self.branches.borrow_mut();
        if let Some((read, branch)) = cache.get(directory)
            && read.elapsed() < FRESH
        {
            return branch.clone();
        }
        let branch = crate::git_branch::branch_at(std::path::Path::new(directory));
        cache.insert(
            directory.to_owned(),
            (std::time::Instant::now(), branch.clone()),
        );
        branch
    }

    /// A session's tabs, down the sidebar or across it, or across the strip above the
    /// panes: each with its icons, title, marks and close, selected, dragged and
    /// right-clicked as tabs are.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tab_rows(
        &self,
        index: usize,
        session_id: &str,
        view: &View,
        model: &HostModel,
        selected: bool,
        horizontal: bool,
        frame: &Window,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let motion = self.status_motion(cx);
        let hover = self.dragging().is_none();
        let (_, tab_text, tab_height) = self.settings.interface.sidebar_text_size.metrics();
        let indent = self.settings.interface.sidebar_indent;
        let host_surface = theme.sidebar;
        let insertion = match self.drag_landing() {
            Some(dragging::Landing::TransferTab {
                host,
                session,
                before,
            }) if host == index && session == session_id => Some(before),
            _ => None,
        };
        let gap = || {
            div()
                .flex_none()
                .h(px(tab_height))
                .when(horizontal, |d| d.w(px(120.)))
                .rounded(theme.radius())
                .border_1()
                .border_color(theme.primary.opacity(0.5))
                .bg(theme.primary.opacity(0.10))
                .into_any_element()
        };
        let mut rows = Vec::new();
        let preview = self.sidebar_preview_rows(
            dragging::SidebarList::Tabs(index, session_id.to_owned()),
            view.windows.iter().map(|window| window.id()),
        );
        let mut tabs: Vec<_> = view.windows.iter().enumerate().collect();
        if let Some(preview) = &preview {
            tabs.sort_by_key(|(_, window)| preview.order.iter().position(|id| id == window.id()));
            if preview.animating && !cx.reduce_motion() {
                frame.request_animation_frame();
            }
        }
        let tab_text = if horizontal { tab_text - 0.5 } else { tab_text };
        for (number, window) in tabs {
            let active = selected && view.active_window_id.as_deref() == Some(window.id());
            let window_id = window.id().to_owned();
            if insertion.as_ref().and_then(|before| before.as_deref()) == Some(window.id()) {
                rows.push(gap());
            }
            let (label, path) = titles::sidebar_tab_title(window, model);
            // Across the bar a tab shows its title alone, as tab strips do.
            let path = path.filter(|_| !horizontal);
            let mark = self.tab_mark(index, window, model);
            let active_fill = theme.overlay(SIDEBAR_SELECTED);
            let (offset, grabbed) = preview.as_ref().map_or((px(0.), false), |preview| {
                preview.placement(&window_id, cx.reduce_motion())
            });
            rows.push(
                div()
                    .id(SharedString::from(format!("side-tab-{window_id}")))
                    .group("side-tab")
                    .relative()
                    // Tabs in a row are all one width, as tab strips' are.
                    .when(horizontal, |d| d.left(offset).flex_none().w(px(TAB_WIDTH)))
                    .when(!horizontal, |d| d.top(offset).ml(px(2. * indent)))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .pl(px(6.))
                    .pr(px(4.))
                    .h(px(tab_height))
                    .rounded(theme.radius())
                    .border_1()
                    .border_color(theme.text.opacity(0.))
                    .cursor_pointer()
                    .text_size(px(tab_text))
                    .when(active, |d| {
                        d.bg(active_fill)
                            .border_color(theme.overlay(0.08))
                            .text_color(theme.text)
                    })
                    .when(!active, |d| {
                        d.text_color(theme.text.opacity(0.85))
                            .when(hover, |d| d.hover(|d| d.bg(theme.overlay(SIDEBAR_HOVER))))
                    })
                    .when(grabbed, |d| {
                        d.bg(host_surface.blend(active_fill))
                            .when(self.sidebar_drag_has_ghost(), |d| d.opacity(0.))
                    })
                    .child({
                        let row_surface = if active {
                            host_surface.blend(active_fill)
                        } else {
                            host_surface
                        };
                        tab_icons::with_status(
                            tab_icons::render_icons(
                                &self.icons_for_tab(window, model, active, true),
                                self.settings.interface.shell_icon_theme,
                                if active { theme.text } else { theme.text_muted },
                                row_surface,
                                13.,
                                theme,
                            ),
                            tab_icons::stack_width(
                                13.,
                                tab_icons::icon_limit(&self.settings.interface, true),
                            ),
                            13.,
                            mark.map(|(state, _)| state),
                            row_surface,
                            &motion,
                            theme,
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(4.))
                            .child(
                                div()
                                    .min_w_0()
                                    .when(path.is_some(), |d| d.max_w(relative(0.65)))
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(label),
                            )
                            .children(path.map(|path| {
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_color(theme.text_muted)
                                    .child(path)
                            })),
                    )
                    .when(selected, |d| {
                        d.children(self.tab_hint_chip(number + 1, false, theme))
                    })
                    .when(self.tab_muted(index, window.id()), |d| {
                        d.child(muted_mark(theme.text_muted, theme))
                    })
                    .children(
                        mark.filter(|(state, _)| *state == ProgramState::Working)
                            .map(|(state, badge)| activity_mark(state, badge, &motion, theme)),
                    )
                    // Close, shown while the pointer is on the row.
                    .when(selected, |d| {
                        d.child(
                            div()
                                // Overlay, not display toggle: hidden/flex
                                // flips panic GPUI between its passes when
                                // group-hover fires, so like the session
                                // rows this is always laid out, absolute,
                                // and revealed by visibility only. The
                                // selected tab's activity mark keeps its
                                // right edge; the button covers it while
                                // hovered.
                                .absolute()
                                .top(px(4.))
                                .right(px(2.))
                                .bg(host_surface.blend(active_fill))
                                .invisible()
                                .when(hover, |d| d.group_hover("side-tab", |d| d.visible()))
                                .child(
                                    small_icon_button(
                                        SharedString::from(format!("side-tab-close-{window_id}")),
                                        "x",
                                        if active { theme.text } else { theme.text_muted },
                                        theme,
                                        {
                                            let id = window_id.clone();
                                            cx.listener(move |ws, _, _, cx| {
                                                cx.stop_propagation();
                                                ws.request_close(
                                                    close_guard::CloseTarget::Tab(id.clone()),
                                                    cx,
                                                )
                                            })
                                        },
                                    )
                                    .tooltip(self.tip("client.tab.close", None)),
                                ),
                        )
                    })
                    .on_mouse_down(MouseButton::Left, {
                        let id = window_id.clone();
                        let session = session_id.to_owned();
                        cx.listener(move |ws, event: &gpui::MouseDownEvent, _, _| {
                            ws.tab_pressed(&id, active && index == ws.active, event.click_count);
                            ws.press_sidebar_drag(
                                dragging::Grab::SidebarTab(index, session.clone(), id.clone()),
                                session.clone(),
                                event.position,
                            );
                        })
                    })
                    .when(selected, |d| {
                        d.on_mouse_down(MouseButton::Right, {
                            let id = window_id.clone();
                            cx.listener(move |ws, event: &gpui::MouseDownEvent, _, cx| {
                                if index != ws.active {
                                    ws.switch_host(index, cx);
                                }
                                ws.open_tab_menu(id.clone(), event.position, cx);
                                cx.stop_propagation();
                            })
                        })
                    })
                    .when(selected && hover, |d| {
                        d.hoverable_tooltip(
                            self.hover_card(hover_card::CardTarget::Tab(window_id.clone()), cx),
                        )
                        .tooltip_show_delay(hover_card::SHOW_DELAY)
                    })
                    .relative()
                    .child(self.track_bounds(format!("side-tab:{window_id}"), cx))
                    .on_click(cx.listener({
                        let session = session_id.to_owned();
                        move |ws, event: &gpui::ClickEvent, window, cx| {
                            if ws.sidebar_drag_consumed {
                                return;
                            }
                            if selected {
                                ws.tab_clicked(window_id.clone(), event.click_count(), window, cx);
                            } else {
                                ws.select_session(index, session.clone(), cx);
                                ws.focus_tab(index, session.clone(), window_id.clone());
                            }
                        }
                    }))
                    .into_any_element(),
            );
        }

        if insertion == Some(None) {
            rows.push(gap());
        }
        rows
    }
}
