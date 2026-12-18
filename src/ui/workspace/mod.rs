//! The main window: a sidebar of hosts, sessions and tabs along any edge, and the active
//! tab's panes laid out exactly as the server arranges them.
mod actions;
pub mod agents;
mod attention;
pub mod autobalance;
pub mod close_guard;
pub mod context_menu;
mod cursor_shaders;
mod developer;
pub mod dragging;
mod edge_glow;
mod extras;
mod filter;
mod floating_layout;
mod forwards;
pub mod gestures;
mod highlight;
mod host_icons;
pub mod hover_card;
pub mod links;
pub mod motion;
mod mute;
pub mod onboarding;
mod overlay;
pub mod palette_host;
mod preferences;
mod presentation;
pub mod quick_look;
pub mod remote;
mod reveal;
mod script_prompt;
pub mod server_status;
pub mod sessions;
pub mod settings_search;
pub mod shortcuts_page;
mod sidebar;
mod sidebar_tree;
pub mod sidebar_width;
mod ssh;
pub mod ssh_questions;
pub mod status_motion;
pub mod tab_hints;
pub mod tab_icons;
mod tab_strip;
pub mod tailscale_notes;
mod themes_page;
pub mod updates;
pub mod uploads;
mod windows;

use super::{
    components::{SMALL_ICON_BUTTON_WIDTH, dot, small_icon_button},
    fonts::{self, TerminalFont},
    icons::icon,
    terminal::{FrameChrome, PaneEvent, TerminalPane},
    theme::Theme,
    titles,
};
use crate::{
    keymap::{self, Keymap},
    noctalia,
    rex::{
        activity::ProgramState,
        client::Identity,
        endpoint::Endpoint,
        host::{HostCommand, HostHandle, HostModel},
        view::{self, Rect},
    },
    settings::{
        FadeInactive, FontSmoothing, HighlightAnimation, HostConfig, PaneHeaders, PaneStyle,
        Settings, SidebarEdge,
    },
};
pub use actions::{Outcome, Target};
use gpui::{
    AnimationExt as _, AnyElement, App, Bounds, Context, DispatchPhase, Entity, FocusHandle,
    Focusable, Hsla, MouseButton, MouseMoveEvent, MouseUpEvent, Pixels, Point, Role, SharedString,
    Task, TextRenderingMode, Window, canvas, div, prelude::*, px, relative,
};
pub use overlay::{Confirm, ListKind, RenameTarget};
pub use preferences::Section as SettingsSection;
use status_motion::{StatusClock, StatusMotion};

/// Settings that apply to the whole process: the startup command, generated titles and
/// font smoothing.
fn apply_global_settings(settings: &Settings, cx: &mut App) {
    crate::rex::install::choose(settings.rex_location.clone());
    let command = crate::rex::host::split_command(&settings.terminal.startup_command);
    crate::rex::host::set_startup_command(Some(command));
    crate::ui::titles::set_prefer_generated(settings.terminal.prefer_generated_titles);
    let mode = text_rendering_mode(settings.terminal.font_smoothing);
    if cx.text_rendering_mode() != mode {
        cx.set_text_rendering_mode(mode);
        cx.refresh_windows();
    }
}

fn text_rendering_mode(smoothing: FontSmoothing) -> TextRenderingMode {
    match smoothing {
        FontSmoothing::Grayscale => TextRenderingMode::Grayscale,
        FontSmoothing::Subpixel => TextRenderingMode::Subpixel,
    }
}
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

pub struct HostEntry {
    pub config: HostConfig,
    pub handle: HostHandle,
    /// The host's ID in the home server's host list, for hosts that come from it.
    pub server_id: Option<String>,
    _wake: Task<()>,
    _frames: Task<()>,
}

/// Start a host worker and the tasks that redraw the workspace when it changes, and only
/// a pane when just its terminal drew.
fn spawn_host(
    config: HostConfig,
    identity: &Identity,
    preferred: Option<String>,
    visible: bool,
    shortcuts: &super::actions::Shortcuts,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> HostEntry {
    let handle = HostHandle::spawn(endpoint_for(&config), identity.clone(), preferred);
    handle.send(HostCommand::TerminalTheme(Some(
        Theme::get(cx).terminal_theme(),
    )));
    handle.send(HostCommand::Visible(visible));
    handle.send(HostCommand::Keymap(super::actions::keymap_request(
        shortcuts,
    )));
    let wake = handle.wake.clone();
    let task = cx.spawn_in(window, async move |this, cx| {
        while wake.recv_async().await.is_ok() {
            if this
                .update_in(cx, |ws, window, cx| ws.sync(window, cx))
                .is_err()
            {
                break;
            }
        }
    });
    let frames = handle.frames.clone();
    let frame_task = cx.spawn(async move |this, cx| {
        loop {
            let blocks = frames.next().await;
            if this
                .update(cx, |ws, cx| ws.sync_frames(blocks, cx))
                .is_err()
            {
                break;
            }
        }
    });
    HostEntry {
        config,
        handle,
        server_id: None,
        _wake: task,
        _frames: frame_task,
    }
}

enum Drag {
    Divider {
        session: String,
        divider: view::Divider,
        limits: floating_layout::Limits,
        sent: Option<Instant>,
        original_ratio: f64,
    },
    Layer {
        session: String,
        layer_id: String,
        start: Point<Pixels>,
        origin: Rect,
        bounds: Rect,
    },
    Minimized {
        start: Point<Pixels>,
        moved: bool,
    },
}

pub struct Workspace {
    pub settings: Settings,
    settings_path: Option<PathBuf>,
    pub state: crate::settings::State,
    state_path: Option<PathBuf>,
    pub hosts: Vec<HostEntry>,
    pub active: usize,
    panes: HashMap<String, Entity<TerminalPane>>,
    /// What the workspace last saw of each pane's frame.
    pane_chrome: HashMap<String, FrameChrome>,
    font: TerminalFont,
    focus: FocusHandle,
    /// The pane area in window coordinates, from the last paint.
    area: Bounds<Pixels>,
    /// Where the notice was drawn, from the last paint.
    notice_area: Option<Bounds<Pixels>>,
    /// Where tabs and pane headers were last drawn, by `tab:ID`, `side-tab:ID` and
    /// `header:BLOCK`.
    element_bounds: HashMap<String, Bounds<Pixels>>,
    /// The previous frame's, read while this frame's are being recorded.
    drawn_bounds: HashMap<String, Bounds<Pixels>>,
    /// The tab each pane was last seen in, by host and block, for sessions whose layout
    /// isn't loaded now.
    known_tabs: HashMap<(usize, String), String>,
    /// Sessions whose layout is being fetched to learn their panes' tabs.
    fetching_tabs: HashSet<(usize, String)>,
    /// A tab or pane pressed for dragging, and the drag once it moves.
    moving: Option<dragging::Moving>,
    session_preview: Option<dragging::SessionPreview>,
    /// Offer another cross-session drop only after the last one has settled focus and fallback.
    tab_transfer_pending: bool,
    sidebar_drag_consumed: bool,
    /// The sidebar's edge while it's dragged, and the width it's being dragged to.
    sidebar_resizing: Option<sidebar_width::Resizing>,
    /// Change Shortcut came from the Shortcuts page, so it goes back there after.
    shortcut_return: bool,
    /// The tab a click started on, if it was already selected then.
    tab_selected_at_press: Option<String>,
    /// Holding the Go to Tab modifier: the wait before the hints show, and whether they do.
    tab_hint_wait: Option<Task<()>>,
    tab_hints_shown: bool,
    tab_hint_generation: u64,
    /// Each host's Tailscale as rexia last saw it, for its notifications.
    tailscale_seen: HashMap<usize, tailscale_notes::Seen>,
    /// The pane focus follows mouse asked the server to focus, until it answers.
    hover_asked: Option<String>,
    /// The terminal font family's faces, read from fontconfig when the family changes.
    font_faces: Option<(String, Vec<fonts::Face>)>,
    sidebar_drag_width: Option<f32>,
    reveal: reveal::Reveal,
    highlight: highlight::Track,
    swipe: gestures::SwipeTracker,
    /// Each tab's tiled panes as autobalance last saw them, and the dividers people placed.
    tiled_seen: HashMap<String, Vec<String>>,
    pinned_splits: HashSet<String>,
    /// Files going to terminals on other machines, and how the last one ended.
    uploads: Vec<uploads::Upload>,
    next_upload: u64,
    last_upload: Option<Result<(), String>>,
    /// The terminal's right-click menu, while it's open.
    context_menu: Option<Box<context_menu::ContextMenu>>,
    /// ssh's questions waiting for another dialog to close.
    ssh_questions: std::collections::VecDeque<crate::rex::askpass::Question>,
    ssh_open: Option<Box<ssh_questions::SshQuestion>>,
    /// The bus GNOME's previewer is on, if not the session bus, and what Quick Look showed.
    preview_bus: Option<String>,
    quick_looks: Vec<quick_look::Shown>,
    download_directory: Option<std::path::PathBuf>,
    preview_generation: u64,
    preview_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    quick_preview: Option<quick_look::Preview>,
    pending_settings_link: Option<String>,
    /// Onboarding walkthroughs' steps as the server last answered rexia, by block, and
    /// the blocks already asked.
    onboarding: HashMap<String, (u64, String)>,
    onboarding_asked: std::collections::HashSet<String>,
    /// Why the last origin pattern wasn't added.
    origin_error: Option<String>,
    /// The chosen rex's check: which location, and what was found.
    rex_check: Option<(
        Option<PathBuf>,
        Result<crate::rex::install::Installation, String>,
    )>,
    motion: motion::Motion,
    agents: agents::AgentsState,
    shader_preview: cursor_shaders::ShaderPreview,
    focus_trails: std::rc::Rc<std::cell::RefCell<crate::ui::cursor_trail::FocusTrails>>,
    /// The chosen SSH agent's status in words, and the socket it describes.
    ssh_agent_status: ssh::AgentStatus,
    server_report: server_status::ServerReportState,
    /// The last Tailscale call's error, the call under way, and whether turning it on
    /// lets tailnet members in.
    tailscale_error: Option<String>,
    tailscale_busy: Option<&'static str>,
    tailscale_members: bool,
    pinch: gestures::PinchTracker,
    swipes: usize,
    /// Whether the window had the desktop's focus at the last draw.
    window_active: bool,
    status_clock: StatusClock,
    drag: Option<Drag>,
    /// The block this client last focused for the server's focused block.
    focused: Option<String>,
    presented_tab: Option<presentation::Tab>,
    pending_tab: Option<presentation::Pending>,
    /// Sessions whose tabs this window asked for, by host and session ID.
    loaded_sessions: HashSet<(String, String)>,
    host_filter_open: bool,
    /// The Settings choice whose menu is open, by its row's ID.
    settings_choice: Option<&'static str>,
    /// The Settings slider being dragged.
    slider_drag: Option<preferences::SliderDrag>,
    /// A host being dragged in Settings: where it was, and where it would drop.
    host_drag: Option<(usize, usize)>,
    sessions_scroll: gpui::ScrollHandle,
    sidebar_scroll_target: Option<String>,
    sidebar_scroll_pending: bool,
    /// Git branches by directory, with when each was read, for sessions' subtitles.
    branches: RefCell<HashMap<String, (Instant, Option<String>)>>,
    pub notice: Option<String>,
    collapsed_notice: Option<String>,
    /// Dismisses the notice it was started for once it has been up long enough.
    notice_timer: Option<(String, Task<()>)>,
    notice_hovered: bool,
    forwards: forwards::Forwards,
    new_window_session: Option<(String, Option<String>)>,
    /// The active host's keymap, and the reply it came from.
    keymap: Keymap,
    keymap_source: Option<Value>,
    /// Active key modes, innermost last.
    modes: Vec<String>,
    /// Keys typed so far of a sequence, each as its spellings.
    pending: Vec<Vec<String>>,
    overlay: Option<overlay::Overlay>,
    find: Option<overlay::FindBar>,
    filter: filter::TabFilter,
    identity: Identity,
    /// How Toggle Visibility hides the window.
    hide_window: std::rc::Rc<dyn Fn(&mut Window)>,
    /// Opens links on the desktop; tests swap it for a recorder.
    link_opener: links::LinkOpener,
    /// The window this workspace fills, to tell it from rexia's other windows.
    window_handle: Option<gpui::AnyWindowHandle>,
    /// Preferences changed since other windows last heard.
    settings_changed: std::cell::Cell<bool>,
    /// Local state changed since other windows last heard.
    state_changed: std::cell::Cell<bool>,
    tracker: crate::ui::activity::Tracker,
    notifier: Option<crate::notify::Notifier>,
    _tasks: Vec<Task<()>>,
    _watcher: Option<noctalia::Watcher>,
    _shortcuts_watcher: Option<::notify::RecommendedWatcher>,
}

fn endpoint_for(config: &HostConfig) -> Endpoint {
    if config.is_local() {
        Endpoint::local()
    } else {
        Endpoint::parse(&config.endpoint).unwrap_or_else(|_| Endpoint::local())
    }
}

pub fn terminal_font(settings: &Settings) -> TerminalFont {
    let mut font = fonts::default_terminal_font();
    if let Some(family) = settings
        .terminal
        .font_family
        .clone()
        .filter(|f| !f.trim().is_empty())
    {
        font.family = family;
    }
    if let Some(size) = settings.terminal.font_size {
        font.size = size.clamp(6., 72.);
    }
    font.line_height = settings.terminal.line_height.clamp(0.8, 2.0);
    if let Some(weight) = settings.terminal.font_weight {
        font.weight = f32::from(weight).clamp(100., 900.);
    }
    let terminal = &settings.terminal;
    font.spacing = terminal.character_spacing.clamp(-4., 16.);
    font.ligatures = terminal.ligatures;
    font.bold = terminal.text_styles.bold();
    font.italic = terminal.text_styles.italic();
    font.fallbacks = terminal
        .fallback_fonts
        .iter()
        .map(|f| f.trim().to_owned())
        .filter(|f| !f.is_empty())
        .collect();
    font
}

impl Workspace {
    pub fn new(
        settings: Settings,
        settings_path: Option<PathBuf>,
        state: crate::settings::State,
        state_path: Option<PathBuf>,
        watch_theme: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // ssh:// hosts below connect with the chosen agent.
        crate::rex::ssh_agent::choose(settings.ssh_agent.clone());
        apply_global_settings(&settings, cx);
        let identity = Identity {
            label: settings.client_label.clone(),
            ..Default::default()
        };
        let active = state
            .last_host
            .as_ref()
            .and_then(|id| settings.hosts.iter().position(|h| &h.id == id))
            .unwrap_or(0);
        let mut tasks = vec![Self::listen_for_ssh_questions(window, cx)];
        let shortcuts_watcher = settings_path.as_ref().and_then(|path| {
            let (watcher, task) = Self::watch_shortcuts(path.clone(), cx)?;
            tasks.push(task);
            Some(watcher)
        });
        let hosts: Vec<HostEntry> = settings
            .hosts
            .iter()
            .enumerate()
            .map(|(index, config)| {
                let preferred = (index == active)
                    .then(|| state.last_session.clone())
                    .flatten();
                let entry = spawn_host(
                    config.clone(),
                    &identity,
                    preferred,
                    index == active,
                    &settings.shortcuts,
                    window,
                    cx,
                );
                entry.handle.send(HostCommand::DefaultCursor(Some(
                    settings.terminal.cursor_style,
                )));
                entry
            })
            .collect();

        updates::Updater::observe(cx);

        let watcher = if watch_theme {
            let (themes, received) = flume::unbounded();
            let current = noctalia::load();
            let watcher = noctalia::watch(&current, move |theme| {
                let _ = themes.send(theme);
            })
            .ok();
            tasks.push(cx.spawn(async move |this, cx| {
                while let Ok(noctalia) = received.recv_async().await {
                    let applied = this.update(cx, |ws, cx| ws.apply_noctalia(noctalia, cx));
                    if applied.is_err() {
                        break;
                    }
                }
            }));
            watcher
        } else {
            None
        };

        let filter = filter::TabFilter::new(window, cx);
        let fallback = super::actions::fallback_keymap(&settings.shortcuts);
        let font_faces = {
            let family = terminal_font(&settings).family;
            let faces = fonts::faces(&family);
            Some((family, faces))
        };
        Self {
            font: terminal_font(&settings),
            settings,
            settings_path,
            state,
            state_path,
            hosts,
            active,
            panes: HashMap::new(),
            pane_chrome: HashMap::new(),
            focus: cx.focus_handle(),
            area: Bounds::default(),
            notice_area: None,
            element_bounds: HashMap::new(),
            drawn_bounds: HashMap::new(),
            known_tabs: HashMap::new(),
            fetching_tabs: HashSet::new(),
            moving: None,
            session_preview: None,
            tab_transfer_pending: false,
            sidebar_drag_consumed: false,
            sidebar_resizing: None,
            shortcut_return: false,
            tab_selected_at_press: None,
            tab_hint_wait: None,
            tab_hints_shown: false,
            tab_hint_generation: 0,
            tailscale_seen: HashMap::new(),
            hover_asked: None,
            font_faces,
            sidebar_drag_width: None,
            reveal: Default::default(),
            highlight: Default::default(),
            swipe: Default::default(),
            tiled_seen: HashMap::new(),
            pinned_splits: HashSet::new(),
            uploads: Vec::new(),
            next_upload: 0,
            last_upload: None,
            context_menu: None,
            ssh_questions: Default::default(),
            ssh_open: None,
            preview_bus: None,
            quick_looks: Vec::new(),
            download_directory: None,
            preview_generation: 0,
            preview_cancel: None,
            quick_preview: None,
            pending_settings_link: None,
            onboarding: HashMap::new(),
            onboarding_asked: Default::default(),
            origin_error: None,
            rex_check: None,
            motion: Default::default(),
            agents: Default::default(),
            shader_preview: Default::default(),
            focus_trails: Default::default(),
            ssh_agent_status: Default::default(),
            server_report: Default::default(),
            tailscale_error: None,
            tailscale_busy: None,
            tailscale_members: false,
            pinch: Default::default(),
            swipes: 0,
            window_active: true,
            status_clock: StatusClock::default(),
            drag: None,
            focused: None,
            presented_tab: None,
            pending_tab: None,
            loaded_sessions: HashSet::new(),
            host_filter_open: false,
            settings_choice: None,
            slider_drag: None,
            host_drag: None,
            sessions_scroll: gpui::ScrollHandle::new(),
            sidebar_scroll_target: None,
            sidebar_scroll_pending: false,
            branches: RefCell::default(),
            notice: None,
            collapsed_notice: None,
            notice_timer: None,
            notice_hovered: false,
            forwards: forwards::Forwards::default(),
            new_window_session: None,
            keymap: fallback,
            keymap_source: None,
            modes: Vec::new(),
            pending: Vec::new(),
            overlay: None,
            find: None,
            filter,
            identity,
            hide_window: std::rc::Rc::new(|window: &mut Window| window.minimize_window()),
            link_opener: std::rc::Rc::new(|link: &str, cx: &mut gpui::App| cx.open_url(link)),
            window_handle: Some(window.window_handle()),
            settings_changed: std::cell::Cell::new(false),
            state_changed: std::cell::Cell::new(false),
            tracker: Default::default(),
            notifier: None,
            _tasks: tasks,
            _watcher: watcher,
            _shortcuts_watcher: shortcuts_watcher,
        }
    }

    /// The host whose server keeps the host list: this machine's, else the first.
    pub fn home(&self) -> usize {
        // This computer's server; without one, the first host rexia was set up with, not
        // one the home server listed (the user can move those above it).
        self.hosts
            .iter()
            .position(|h| h.config.is_local())
            .or_else(|| self.hosts.iter().position(|h| h.server_id.is_none()))
            .unwrap_or(0)
    }

    /// Show the remote hosts saved on the home server, as every Rex client does.
    fn reconcile_hosts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let home = &self.hosts[self.home()];
        // A socket on this computer is trusted as this computer: its files and startup
        // command. Only this computer's server may list one.
        let home_is_local = home.handle.endpoint.is_local();
        let listed = home.handle.snapshot().hosts;
        let listed: Vec<(String, String, String)> = listed
            .iter()
            .filter_map(|h| {
                let id = h["id"].as_str()?.to_owned();
                let label = h["label"].as_str()?.to_owned();
                let endpoint = h["endpoints"].as_array()?.first()?.as_str()?.to_owned();
                let local =
                    crate::rex::endpoint::Endpoint::parse(&endpoint).map_or(true, |e| e.is_local());
                (home_is_local || !local).then_some((id, label, endpoint))
            })
            .collect();
        let active_id = self.hosts[self.active].config.id.clone();
        let before = self.hosts.len();
        // A host whose address changed connects anew, so its old connection goes.
        self.hosts.retain(|h| {
            h.server_id.as_ref().is_none_or(|id| {
                listed
                    .iter()
                    .any(|(listed, _, endpoint)| listed == id && *endpoint == h.config.endpoint)
            })
        });
        for (id, label, endpoint) in listed {
            if let Some(host) = self
                .hosts
                .iter_mut()
                .find(|h| h.server_id.as_ref() == Some(&id))
            {
                host.config.label = label;
                continue;
            }
            let config = HostConfig {
                id: id.clone(),
                label,
                endpoint,
            };
            let mut entry = spawn_host(
                config,
                &self.identity,
                None,
                false,
                &self.settings.shortcuts,
                window,
                cx,
            );
            entry.handle.send(HostCommand::DefaultCursor(Some(
                self.settings.terminal.cursor_style,
            )));
            entry.server_id = Some(id);
            self.hosts.push(entry);
        }
        self.order_hosts();
        if self.hosts.len() != before
            || self
                .hosts
                .get(self.active)
                .is_none_or(|h| h.config.id != active_id)
        {
            self.active = self
                .hosts
                .iter()
                .position(|h| h.config.id == active_id)
                .unwrap_or_else(|| self.home());
            self.hosts[self.active]
                .handle
                .send(HostCommand::Visible(true));
        }
    }

    /// Take a new Noctalia theme, such as a switch to light mode, with the chosen themes.
    pub fn apply_noctalia(&mut self, noctalia: noctalia::NoctaliaTheme, cx: &mut Context<Self>) {
        let theme = Theme::resolve(&noctalia, &self.settings.themes);
        self.apply_theme(theme, cx);
    }

    /// Restyle every window with `theme`, and send its terminal colors to the hosts.
    fn apply_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        if *Theme::get(cx) == theme {
            return;
        }
        let terminal = theme.terminal_theme();
        for host in &self.hosts {
            host.handle
                .send(HostCommand::TerminalTheme(Some(terminal.clone())));
        }
        cx.set_global(theme);
        cx.refresh_windows();
    }

    /// The hosts' labels, in the order the sidebar and Settings list them.
    pub fn host_labels(&self) -> Vec<String> {
        self.hosts.iter().map(|h| h.config.label.clone()).collect()
    }

    pub fn host(&self) -> &HostEntry {
        &self.hosts[self.active]
    }

    pub fn model(&self) -> HostModel {
        self.host().handle.snapshot()
    }

    fn save_settings(&self) {
        self.settings_changed.set(true);
        if let Some(path) = &self.settings_path
            && let Err(error) = self.settings.save(path)
        {
            eprintln!("rexia: couldn't save settings: {error:#}");
        }
    }

    fn save_state(&self) {
        self.state_changed.set(true);
        if let Some(path) = &self.state_path
            && let Err(error) = self.state.save(path)
        {
            eprintln!("rexia: couldn't save state: {error:#}");
        }
    }

    /// Bring panes in line with the active host's model after it changed.
    pub fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reconcile_hosts(window, cx);
        self.prune_forwards();
        self.refresh_keymap();
        self.handle_performs(window, cx);
        self.sync_script_prompt(window, cx);
        self.fetch_unknown_tabs(cx);
        self.load_expanded_sessions();
        self.process_activity(window);
        self.check_tailscale();
        self.autobalance();
        let model = self.model();
        if self.restore_previous_session_after_last_tab(&model, window, cx) {
            return;
        }
        if let Some(id) = &model.selected {
            self.loaded_sessions
                .insert((self.host().config.id.clone(), id.clone()));
        }
        if let Some(message) = model.notices.last().cloned() {
            self.notice = Some(message);
            self.host()
                .handle
                .model
                .lock()
                .expect("host model")
                .notices
                .clear();
        }
        // Onboarding walkthroughs are drawn by rexia, not streamed as terminals.
        let session_id = model.selected.clone().unwrap_or_default();
        let mut walkthroughs = Vec::new();
        let visible: Vec<(String, String)> = model
            .view()
            .and_then(view::View::active_window)
            .map(|w| {
                w.panes()
                    .into_iter()
                    .filter(|p| {
                        let walkthrough =
                            w.block(&p.block_id).is_some_and(onboarding::is_onboarding);
                        if walkthrough {
                            walkthroughs.push(p.block_id.clone());
                        }
                        !walkthrough
                    })
                    .map(|p| (session_id.clone(), p.block_id))
                    .collect()
            })
            .unwrap_or_default();
        for block in walkthroughs {
            self.fetch_onboarding(&session_id, &block, cx);
        }
        if let Some(block) = self
            .focused
            .as_ref()
            .filter(|id| !model.panes.contains_key(*id))
        {
            // Preserve workspace shortcuts when a tab closes before its successor can draw.
            if self
                .panes
                .get(block)
                .is_some_and(|pane| pane.read(cx).has_focus(window))
            {
                window.focus(&self.focus, cx);
            }
            self.focused = None;
        }
        // Keep the GPUI terminal entities for tabs we've shown. A switch then
        // reuses focus, sizing and drawing state rather than creating new panes.
        self.panes
            .retain(|block, _| model.panes.contains_key(block));
        let panes = &self.panes;
        self.pane_chrome
            .retain(|block, _| panes.contains_key(block));
        let copy_on_select = self.settings.terminal.copy_on_select;
        let force_cursor = self
            .settings
            .terminal
            .force_cursor_style
            .then_some(self.settings.terminal.cursor_style);
        let blink = self.settings.terminal.blink_interval();
        let padding_fill = self.settings.terminal.padding_fill;
        let smooth_scrolling = self.settings.terminal.smooth_scrolling;
        let inertial_scrolling = self.settings.terminal.inertial_scrolling;
        let smooth_resizing = self.settings.terminal.smooth_resizing;
        let anchor = self.settings.terminal.anchor;
        let selection = self.settings.terminal.selection;
        let cursor_shader = self
            .settings
            .terminal
            .cursor_shaders
            .then_some(self.settings.terminal.cursor_shader);
        let colors = super::terminal::TextColors {
            improve_contrast: self.settings.terminal.improve_contrast,
            theme_palette: self.settings.terminal.theme_palette,
        };
        let padding = Point::new(
            px(self.settings.terminal.padding_x),
            px(self.settings.terminal.padding_y),
        );
        for (session, block) in visible {
            let shown = block.clone();
            // A transferred tab keeps its block IDs, but its input target changed.
            if self
                .panes
                .get(&block)
                .is_some_and(|pane| pane.read(cx).session_id != session)
            {
                self.panes.remove(&block);
                if self.focused.as_ref() == Some(&block) {
                    self.focused = None;
                }
            }
            if !self.panes.contains_key(&block) {
                let host = self.hosts[self.active].handle.clone();
                let font = self.font.clone();
                let key = block.clone();
                let pane = cx.new(|cx| {
                    let mut pane = TerminalPane::new(host, session.clone(), block, font, cx);
                    pane.copy_on_select = copy_on_select;
                    pane.padding = padding;
                    pane.force_cursor = force_cursor;
                    pane.blink = blink;
                    pane.colors = colors;
                    pane.padding_fill = padding_fill;
                    pane.smooth_scrolling = smooth_scrolling;
                    pane.inertial_scrolling = inertial_scrolling;
                    pane.smooth_resizing = smooth_resizing;
                    pane.anchor = anchor;
                    pane.selection = selection;
                    pane.cursor_shader = cursor_shader;
                    pane
                });
                let block = key.clone();
                cx.subscribe(&pane, move |ws, _, event: &PaneEvent, cx| match event {
                    PaneEvent::OpenLink(link) => ws.open_link(link.clone(), cx),
                    PaneEvent::OpenPath(path) => ws.show_quick_target(
                        crate::quick_look::Target::Path(path.clone()),
                        false,
                        &block,
                        cx,
                    ),
                    PaneEvent::QuickLook => {
                        if let Err(error) = ws.quick_look_one(cx) {
                            ws.notice = Some(error);
                        }
                    }
                    PaneEvent::ContextMenu { position, cell } => {
                        ws.open_context_menu(block.clone(), *position, *cell, cx)
                    }
                    PaneEvent::ConfirmPaste(text) => {
                        ws.confirm_paste(block.clone(), text.clone(), cx)
                    }
                    PaneEvent::Upload(files) => ws.start_upload(block.clone(), files.clone(), cx),
                    PaneEvent::ConfirmUpload(paths) => {
                        ws.confirm_upload(block.clone(), paths.clone(), cx)
                    }
                })
                .detach();
                self.panes.insert(key, pane);
            }
            let pane = &self.panes[&shown];
            // A program asked to read the clipboard (an OSC 52 query): answer with
            // the system clipboard, as terminals with clipboard-read support do.
            // Answer even with no text, so a pasting program falls back instead
            // of waiting on a timeout. Writes go the other way through
            // pane.sync_clipboard below.
            if pane
                .read(cx)
                .handle()
                .is_some_and(|handle| handle.take_clipboard_read())
            {
                use base64::Engine;
                let text = cx
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .unwrap_or_default();
                let answer = format!(
                    "\x1b]52;c;{}\x1b\\",
                    base64::engine::general_purpose::STANDARD.encode(&text)
                );
                self.host().handle.send(HostCommand::Input {
                    session_id: session.clone(),
                    block_id: shown.clone(),
                    method: "com.superlogical.terminal.write",
                    payload: json!({
                        "session_id": session,
                        "block_id": shown,
                        "args": {"data": answer},
                    }),
                    claim: false,
                });
            }
            pane.update(cx, |pane, cx| {
                pane.sync_clipboard(window, cx);
                if pane.changed() {
                    cx.notify();
                }
            });
        }
        self.sync_presented_tab(&model, window, cx);
        let focused = model
            .view()
            .and_then(view::View::active_window)
            .and_then(|w| w.focused_block_id.clone());
        if self.pending_tab.is_none()
            && self.overlay.is_none()
            && focused != self.focused
            && let Some(block) = &focused
            && let Some(pane) = self.panes.get(block)
        {
            let handle = pane.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
            self.focused = focused.clone();
        }
        // The server answered the hover's request, or focus went elsewhere since.
        if self.hover_asked.is_some() && focused == self.hover_asked {
            self.hover_asked = None;
        }
        if let Some(id) = model.selected.clone()
            && self.state.last_session.as_ref() != Some(&id)
        {
            self.state.last_session = Some(id);
            self.state.last_host = Some(self.host().config.id.clone());
            self.save_state();
        }
        cx.notify();
    }

    /// Redraw the panes whose terminals drew, and the workspace only when what it shows of
    /// them changed.
    fn sync_frames(&mut self, blocks: HashSet<String>, cx: &mut Context<Self>) {
        let mut chrome_changed = false;
        for block in blocks {
            let Some(pane) = self.panes.get(&block) else {
                continue;
            };
            let chrome = pane.update(cx, |pane, cx| {
                if pane.changed() {
                    cx.notify();
                }
                pane.chrome()
            });
            chrome_changed |= self.pane_chrome.insert(block, chrome) != Some(chrome);
        }
        if chrome_changed {
            cx.notify();
        }
    }

    fn call(&self, method: &str, payload: Value) {
        self.host().handle.call(method, payload);
    }

    fn session_id(&self) -> Option<String> {
        self.model().selected
    }

    /// Show another host's sessions; only the shown host streams terminals.
    pub fn switch_host(&mut self, host: usize, cx: &mut Context<Self>) {
        if host == self.active || host >= self.hosts.len() {
            return;
        }
        self.hosts[self.active]
            .handle
            .send(HostCommand::Visible(false));
        self.new_window_session = None;
        self.active = host;
        self.panes.clear();
        self.focused = None;
        self.hover_asked = None;
        self.modes.clear();
        self.pending.clear();
        self.hosts[host].handle.send(HostCommand::Visible(true));
        self.refresh_keymap();
        cx.notify();
    }

    pub fn select_session(&mut self, host: usize, session: String, cx: &mut Context<Self>) {
        self.switch_host(host, cx);
        self.hosts[host].handle.send(HostCommand::Select(session));
        cx.notify();
    }

    pub fn new_session(&mut self, host: usize, cx: &mut Context<Self>) {
        self.switch_host(host, cx);
        self.hosts[host].handle.send(HostCommand::CreateSession {
            label: None,
            reply: None,
        });
        cx.notify();
    }

    pub fn new_tab(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session_id() else {
            return;
        };
        self.new_tab_in(self.active, session, cx);
    }

    fn new_tab_in(&self, index: usize, session: String, cx: &mut Context<Self>) {
        let host = self.hosts[index].handle.clone();
        let source = host
            .snapshot()
            .views
            .get(&session)
            .and_then(view::View::active_window)
            .and_then(|window| window.focused_block_id.clone());
        let mut payload = json!({"session_id": session, "focus": true});
        let pinned = self.pinned(index, &session);
        cx.spawn(async move |_, _| {
            payload["layout"] = host.shell_layout_from(&session, source.as_deref()).await;
            if !pinned {
                host.call("session.new_window", payload);
            } else if let Ok(created) = host.request("session.new_window", payload).await
                && let Some(window) = created["window_id"].as_str()
            {
                host.send(HostCommand::Pin {
                    session,
                    window: Some(window.to_owned()),
                });
            }
        })
        .detach();
    }

    /// The first press of a click on a tab notes whether it was already selected, so a
    /// double-click renames only a tab that was; one that wasn't just gets selected.
    fn tab_pressed(&mut self, id: &str, selected: bool, clicks: usize) {
        if clicks <= 1 {
            self.tab_selected_at_press = selected.then(|| id.to_owned());
        }
    }

    /// A click on a tab selects it; a double-click on the tab that was already selected
    /// renames it.
    fn tab_clicked(
        &mut self,
        id: String,
        clicks: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if clicks >= 2 && self.tab_selected_at_press.as_deref() == Some(id.as_str()) {
            self.tab_command(context_menu::TabCommand::Rename, id, window, cx);
        } else {
            self.select_tab(id, cx);
        }
    }

    pub fn select_tab(&mut self, window_id: String, _: &mut Context<Self>) {
        let Some(session) = self.session_id() else {
            return;
        };
        self.focus_tab(self.active, session, window_id);
    }

    pub fn close_tab(&mut self, window_id: String, _: &mut Context<Self>) {
        let Some(session) = self.session_id() else {
            return;
        };
        self.close_tab_in_session(&session, &window_id);
    }

    /// Split the focused pane (or `anchor`): `horizontal` puts the new pane beside it.
    pub fn split(
        &mut self,
        anchor: Option<String>,
        horizontal: bool,
        after: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session_id() else {
            return;
        };
        let anchor = anchor.or_else(|| self.focused_block());
        let mut payload = json!({
            "session_id": session,
            "direction": if horizontal { "horizontal" } else { "vertical" },
            "side": if after { "after" } else { "before" },
            "focus": true,
        });
        if let Some(anchor) = &anchor {
            payload["anchor_id"] = json!(anchor);
        }
        self.create_terminal("session.new_split", payload, anchor, cx);
    }

    fn create_terminal(
        &self,
        method: &'static str,
        mut payload: Value,
        source: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let host = self.host().handle.clone();
        let session = payload["session_id"]
            .as_str()
            .expect("terminal creation has a session")
            .to_owned();
        cx.spawn(async move |_, _| {
            payload["layout"] = host.shell_layout_from(&session, source.as_deref()).await;
            host.call(method, payload);
        })
        .detach();
    }

    pub fn close_pane(&mut self, block: String) {
        let Some(session) = self.session_id() else {
            return;
        };
        self.call(
            "block.close",
            json!({"session_id": session, "block_id": block}),
        );
    }

    pub fn toggle_zoom(&mut self, block: String) {
        let Some(session) = self.session_id() else {
            return;
        };
        self.call(
            "session.zoom_block",
            json!({"session_id": session, "block_id": block}),
        );
    }

    /// Float a tiled pane over its window, or dock a floating one beside the focused tile.
    pub fn toggle_float(&mut self, block: String) {
        let model = self.model();
        let Some(session) = model.selected.clone() else {
            return;
        };
        let Some(window) = model.view().and_then(view::View::active_window) else {
            return;
        };
        let floating = window.layer_of(&block).is_some_and(|l| l.kind != "tiled");
        if floating {
            let anchor = window
                .layers
                .iter()
                .filter(|l| l.kind == "tiled")
                .find_map(|l| l.layout.as_ref().and_then(view::first_block))
                .map(str::to_owned);
            match anchor {
                Some(anchor) => self.call(
                    "session.move_block",
                    json!({"session_id": session, "block_id": block, "anchor_block_id": anchor}),
                ),
                None => self.notice = Some("There's no tiled pane to dock beside".into()),
            }
        } else {
            self.call(
                "session.float_block",
                json!({"session_id": session, "block_id": block, "bounds": [0.15, 0.12, 0.7, 0.72]}),
            );
        }
    }

    pub fn restore_layer(&mut self, layer: String) {
        let Some(session) = self.session_id() else {
            return;
        };
        self.call(
            "session.set_layer_state",
            json!({"session_id": session, "layer_id": layer, "state": "normal", "focus": true}),
        );
    }

    pub fn minimize_layer(&mut self, layer: String) {
        let Some(session) = self.session_id() else {
            return;
        };
        self.call(
            "session.set_layer_state",
            json!({"session_id": session, "layer_id": layer, "state": "minimized"}),
        );
    }

    /// With focus follows mouse, the pane under the pointer takes focus.
    fn focus_on_hover(&mut self, session: &str, block: &str) {
        if !self.settings.interface.focus_follows_mouse
            || self.drag.is_some()
            || self.overlay.is_some()
            || self.hover_asked.as_deref() == Some(block)
        {
            return;
        }
        let model = self.model();
        let Some(window) = model.view().and_then(view::View::active_window) else {
            return;
        };
        // The pointer can still be over a pane that has closed since it was drawn.
        let shown = window.panes().iter().any(|pane| pane.block_id == block);
        if !shown || window.focused_block_id.as_deref() == Some(block) {
            return;
        }
        // Only ask once per pane until the server answers. This mustn't touch
        // `self.focused`: the answer moves keyboard focus only when it differs from that.
        self.hover_asked = Some(block.to_owned());
        self.call(
            "session.focus_block",
            json!({"session_id": session, "block_id": block}),
        );
    }

    fn fraction(&self, at: Point<Pixels>) -> (f64, f64) {
        let size = self.area.size;
        let x = f64::from((at.x - self.area.origin.x) / size.width.max(px(1.)));
        let y = f64::from((at.y - self.area.origin.y) / size.height.max(px(1.)));
        (x, y)
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.track_pointer(event.position, cx);
        let pressed = event.pressed_button == Some(MouseButton::Left);
        if self.sidebar_resize_moved(event.position.x, pressed, cx) {
            return;
        }
        if self.moving.is_some() {
            if event.pressed_button != Some(MouseButton::Left) {
                // The press ended somewhere we didn't hear about.
                self.cancel_drag(cx);
            } else if self.drag_moved(event.position, cx) {
                return;
            }
        }
        let (fx, fy) = self.fraction(event.position);
        let start_fraction = match &self.drag {
            Some(Drag::Layer { start, .. }) => Some(self.fraction(*start)),
            _ => None,
        };
        let mut send = None;
        match &mut self.drag {
            Some(Drag::Divider {
                session,
                divider,
                limits,
                sent,
                ..
            }) => {
                let rect = divider.rect;
                let ratio = if divider.horizontal {
                    (fx - rect.x) / rect.w.max(1e-6)
                } else {
                    (fy - rect.y) / rect.h.max(1e-6)
                };
                divider.ratio = autobalance::snapped(ratio).clamp(limits.0, limits.1);
                // Floating splits preview locally; tiled splits follow the server.
                if let Some(sent) = sent
                    && sent.elapsed() > Duration::from_millis(50)
                {
                    *sent = Instant::now();
                    send = Some(resize_pane(session, divider));
                }
            }
            Some(Drag::Layer { origin, bounds, .. }) => {
                let (sx, sy) = start_fraction.unwrap_or((fx, fy));
                bounds.x = (origin.x + fx - sx).clamp(0., 1. - origin.w);
                bounds.y = (origin.y + fy - sy).clamp(0., 1. - origin.h);
            }
            Some(Drag::Minimized { start, moved }) => {
                if pressed {
                    let delta = event.position - *start;
                    *moved |= delta.x.abs() > px(4.) || delta.y.abs() > px(4.);
                } else {
                    self.drag = None;
                }
            }
            None => return,
        }
        if let Some((method, payload)) = send {
            self.call(method, payload);
        }
        cx.notify();
    }

    fn on_mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.sidebar_resize_released(cx) {
            return;
        }
        if self.drag_released(cx) {
            return;
        }
        match self.drag.take() {
            Some(Drag::Divider {
                session,
                divider,
                sent,
                original_ratio,
                ..
            }) => {
                if sent.is_some() || (divider.ratio - original_ratio).abs() > 1e-6 {
                    self.pin_split(divider.split_id.clone());
                    let (method, payload) = resize_pane(&session, &divider);
                    self.call(method, payload);
                }
            }
            Some(Drag::Layer {
                session,
                layer_id,
                origin,
                bounds,
                ..
            }) if bounds != origin => self.call(
                "session.resize_layer",
                json!({"session_id": session, "layer_id": layer_id,
                    "bounds": [bounds.x, bounds.y, bounds.w, bounds.h]}),
            ),
            Some(Drag::Layer { .. }) => {}
            Some(Drag::Minimized { moved: true, .. }) => {
                let (x, y) = self.fraction(event.position);
                let corner = crate::settings::MinimizedCorner::from_position(x, y);
                self.update_settings(|s| s.interface.minimized_corner = corner, cx);
            }
            Some(Drag::Minimized { .. }) => {}
            None => return,
        }
        cx.notify();
    }

    /// A drag keeps receiving input when the pointer leaves its handle or crosses an occluding pane.
    fn drag_input(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let moved = cx.listener(|ws, event: &MouseMoveEvent, window, cx| {
            if ws.drag_input_active() {
                ws.on_mouse_move(event, window, cx);
            }
        });
        let released = cx.listener(Self::on_mouse_up);
        canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        moved(event, window, cx);
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                        released(event, window, cx);
                    }
                });
            },
        )
        .absolute()
        .size_full()
    }

    fn drag_input_active(&self) -> bool {
        self.drag.is_some() || self.moving.is_some() || self.sidebar_resizing.is_some()
    }

    fn render_panes(
        &mut self,
        model: &HostModel,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> (AnyElement, bool) {
        let entity = cx.entity();
        let tracker = canvas(
            move |bounds, _, cx| {
                entity.update(cx, |ws, cx| {
                    let width_changed = ws.area.size.width != bounds.size.width
                        || (ws.area.size.height == px(0.) && bounds.size.height > px(0.));
                    ws.area = bounds;
                    if width_changed {
                        cx.notify();
                    }
                })
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        let Some(window) = model.view().and_then(view::View::active_window).cloned() else {
            let message = match &model.connection {
                crate::rex::host::Connection::Connected if model.sessions.is_empty() => {
                    "No sessions on this host".to_owned()
                }
                crate::rex::host::Connection::Connected => "Choose a session".to_owned(),
                crate::rex::host::Connection::Connecting => "Connecting…".to_owned(),
                crate::rex::host::Connection::Disconnected(reason) => reason.clone(),
            };
            let empty = div()
                .flex_1()
                .relative()
                .flex()
                .items_center()
                .justify_center()
                .px(px(24.))
                .text_color(theme.text_muted)
                .child(tracker)
                .child(div().max_w(px(420.)).text_center().child(message))
                .into_any_element();
            return (empty, false);
        };
        let session = model.selected.clone().unwrap_or_default();
        let gap = self.pane_gap();
        // Fading needs something to stand out against.
        let fade = if window.panes().len() > 1 {
            self.settings.interface.fade_inactive
        } else {
            FadeInactive::Off
        };
        let fade_header = matches!(fade, FadeInactive::Surface | FadeInactive::Both);
        let fade_content = matches!(fade, FadeInactive::Content | FadeInactive::Both);
        let focused = window.focused_block_id.clone();
        let zoomed = window.zoomed_block_id.is_some();
        let mut panes = window.panes();
        let floating_layouts: HashMap<_, _> = window
            .layers
            .iter()
            .filter_map(|layer| {
                Some((
                    layer.layer_id.as_deref()?,
                    self.fit_floating_layer(layer, theme)?,
                ))
            })
            .collect();
        for pane in &mut panes {
            if let Some(layout) = pane
                .floating
                .as_deref()
                .and_then(|id| floating_layouts.get(id))
                && let Some(rect) = layout.panes.get(pane.block_id.as_str())
            {
                pane.rect = *rect;
            }
        }
        let highlighting = self.settings.interface.highlight_active_pane && panes.len() > 1;
        let focused_slot = panes
            .iter()
            .find(|p| focused.as_deref() == Some(p.block_id.as_str()))
            .map(|p| (p.rect, p.floating.is_some()));
        self.track_highlight(focused.clone().filter(|_| highlighting), focused_slot);
        let animation = self.settings.interface.highlight_animation;
        let tint = self.highlight_color(theme);
        let moves = self.highlight.moves;
        let window_fade = self.window_fade();
        let mut area = div().flex_1().relative().overflow_hidden().child(tracker);
        // A tab that's just been switched to shows its panes in place.
        let first = self.motion.window.as_deref() != Some(window.id());
        self.motion.window = Some(window.id().to_owned());
        let shown: Vec<String> = panes.iter().map(|p| p.block_id.clone()).collect();
        self.keep_pane_motion(&shown);
        let style = self.settings.interface.animation;
        let mut shared_actions = false;
        // Use the drawn bounds, not the server rectangles: floating layers can be
        // moved, expanded, or animated locally. Cards are drawn back to front.
        let hover_bounds = self
            .settings
            .interface
            .focus_follows_mouse
            .then(|| Rc::new(RefCell::new(Vec::<(String, Bounds<Pixels>)>::new())));
        let mut tiled_dividers = Some(window.dividers());
        let mut previous_layer = None;
        let mut add_dividers =
            |ws: &Self, mut area: gpui::Div, layer: Option<&str>, cx: &mut Context<Self>| {
                if let Some(layer) = layer {
                    if let Some(layout) = floating_layouts.get(layer) {
                        for (divider, limits) in &layout.dividers {
                            area = area.child(ws.divider(
                                &session,
                                divider.clone(),
                                Some(*limits),
                                theme,
                                cx,
                            ));
                        }
                    }
                } else if let Some(dividers) = tiled_dividers.take() {
                    for divider in dividers {
                        area = area.child(ws.divider(&session, divider, None, theme, cx));
                    }
                }
                area
            };
        for pane in &panes {
            let layer = pane.floating.as_deref();
            if layer != previous_layer {
                area = add_dividers(self, area, previous_layer, cx);
                previous_layer = layer;
            }
            let walkthrough = window
                .block(&pane.block_id)
                .is_some_and(onboarding::is_onboarding);
            let terminal = self.panes.get(&pane.block_id).cloned();
            if terminal.is_none() && !walkthrough {
                continue;
            }
            let rect = pane.rect;
            let inset = pane_inset(rect, pane.floating.is_some(), gap);
            let dragging = matches!(&self.drag, Some(Drag::Layer { layer_id, .. }) if layer == Some(layer_id))
                || (layer.is_some()
                    && matches!(&self.drag, Some(Drag::Divider { sent: None, .. })));
            let place = self.place_pane(&pane.block_id, rect, dragging, first, cx);
            let block = window.block(&pane.block_id).cloned().unwrap_or_default();
            let state = model.blocks.get(&pane.block_id);
            let is_focused = focused.as_deref() == Some(pane.block_id.as_str());
            let opacity = self
                .settings
                .interface
                .pane_opacity(is_focused, self.window_active);
            let faded_header =
                (fade_header && !is_focused) || window_fade.is_some_and(|(header, _)| header);
            let faded_content =
                (fade_content && !is_focused) || window_fade.is_some_and(|(_, content)| content);
            let floating = pane.floating.clone();
            if let Some(terminal) = &terminal {
                let corner = pane_inner_radius(
                    theme,
                    floating.is_some(),
                    self.settings.interface.pane_style,
                );
                let top = if self.header_shown(&pane.block_id) {
                    px(0.)
                } else {
                    corner
                };
                terminal.update(cx, |pane, cx| {
                    pane.set_appearance(opacity, faded_content, cx);
                    pane.set_corners(
                        gpui::Corners {
                            top_left: top,
                            top_right: top,
                            bottom_right: corner,
                            bottom_left: corner,
                        },
                        cx,
                    );
                });
            }
            let header_fill = self
                .settings
                .terminal
                .padding_fill_header
                .then(|| terminal.as_ref().and_then(|t| t.read(cx).header_fill()))
                .flatten();
            let header = self.header_shown(&pane.block_id).then(|| {
                let inner_width = f32::from(self.area.size.width) * rect.w as f32
                    - inset.left
                    - inset.right
                    - 2. * f32::from(theme.border_width);
                let overflow = floating.is_some()
                    && self.area.size.height > px(0.)
                    && inner_width < SMALL_ICON_BUTTON_WIDTH;
                shared_actions |= overflow;
                self.pane_header(
                    &pane.block_id,
                    &block,
                    state,
                    floating.as_deref(),
                    zoomed,
                    is_focused,
                    &session,
                    layer
                        .and_then(|id| floating_layouts.get(id).map(|layout| layout.rect))
                        .unwrap_or(rect),
                    inner_width,
                    overflow,
                    header_fill,
                    opacity,
                    faded_header,
                    theme,
                    cx,
                )
            });
            let highlighted = is_focused && highlighting;
            // A moving highlight is drawn over the panes instead of on one.
            let edge = pane_edge(
                theme,
                floating.is_some(),
                self.settings.interface.pane_style,
            );
            let border = match edge {
                Some(_) if highlighted && animation != HighlightAnimation::Move => tint,
                Some((_, color)) => color,
                None => theme.border,
            };
            let card = div()
                .size_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .rounded(theme.radius())
                .when_some(edge, |d, (width, _)| d.border(width).border_color(border))
                .when(floating.is_some() && theme.popup_shadows, |d| d.shadow_lg())
                .group(SharedString::from(format!("pane-{}", pane.block_id)))
                .children(header.map(|header| div().flex_none().child(header)))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .relative()
                        .when(terminal.is_none(), |d| {
                            d.bg(theme.background.opacity(opacity))
                        })
                        .child(match &terminal {
                            // A pane redraws only when it's notified or moves, not whenever
                            // the workspace does.
                            Some(terminal) => terminal
                                .clone()
                                .cached(gpui::StyleRefinement::default().size_full())
                                .into_any_element(),
                            None => self.render_onboarding(&session, &pane.block_id, theme, cx),
                        }),
                );
            let bordered = edge.is_some();
            // A fading highlight comes up on the newly focused pane.
            let card = if highlighted && bordered && animation == HighlightAnimation::Fade {
                card.with_animation(
                    SharedString::from(format!("highlight-{}-{moves}", pane.block_id)),
                    gpui::Animation::new(
                        self.settings
                            .interface
                            .animation
                            .duration()
                            .unwrap_or(highlight::HIGHLIGHT_MOTION),
                    ),
                    move |card, t| card.border_color(tint.opacity(t)),
                )
                .into_any_element()
            } else {
                card.into_any_element()
            };
            let pinch_block = pane.block_id.clone();
            let grab_block = pane.block_id.clone();
            let card = div()
                .id(SharedString::from(format!("card-{}", pane.block_id)))
                .size_full()
                .relative()
                .when(floating.is_some(), |card| card.block_mouse_except_scroll())
                // Ctrl-drag picks the pane up from anywhere over it.
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |ws, event: &gpui::MouseDownEvent, _, _| {
                        let m = &event.modifiers;
                        if m.control && !m.shift && !m.alt && !m.platform {
                            ws.press_for_drag(
                                dragging::Grab::Pane(grab_block.clone()),
                                event.position,
                            );
                        }
                    }),
                )
                .when_some(hover_bounds.clone(), |card, hover_bounds| {
                    let record = hover_bounds.clone();
                    let block = pane.block_id.clone();
                    let hover_block = block.clone();
                    let hover_session = session.clone();
                    card.child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, window, _| {
                                record
                                    .borrow_mut()
                                    .push((block, bounds.intersect(&window.content_mask().bounds)));
                            },
                        )
                        .absolute()
                        .size_full(),
                    )
                    .on_mouse_move(cx.listener(
                        move |ws, event: &MouseMoveEvent, _, _| {
                            let bounds = hover_bounds.borrow();
                            let front = bounds
                                .iter()
                                .rev()
                                .find(|(_, bounds)| bounds.contains(&event.position));
                            if front.is_some_and(|(block, _)| block == &hover_block) {
                                ws.focus_on_hover(&hover_session, &hover_block);
                            }
                        },
                    ))
                })
                .on_pinch(
                    cx.listener(move |ws, event, _, cx| ws.on_pane_pinch(&pinch_block, event, cx)),
                )
                .child(card);
            let positioned = div()
                .absolute()
                .left(relative(rect.x as f32))
                .top(relative(rect.y as f32))
                .w(relative(rect.w as f32))
                .h(relative(rect.h as f32))
                // The gaps show the sidebar's surface underneath, as in Rex.
                .pt(px(inset.top))
                .pr(px(inset.right))
                .pb(px(inset.bottom))
                .pl(px(inset.left))
                .child(card);
            let duration = style.duration().unwrap_or_default();
            let curve = motion::easing(style);
            // A pane glides from its old place, or a new one fades in.
            let positioned = match place {
                motion::PanePlace::Still => positioned.into_any_element(),
                motion::PanePlace::Moving { from, moves } => positioned
                    .with_animation(
                        SharedString::from(format!("move-{}-{moves}", pane.block_id)),
                        gpui::Animation::new(duration).with_easing(curve),
                        move |el, t| {
                            let r = motion::lerp(from, rect, t);
                            el.left(relative(r.x as f32))
                                .top(relative(r.y as f32))
                                .w(relative(r.w as f32))
                                .h(relative(r.h as f32))
                        },
                    )
                    .into_any_element(),
                motion::PanePlace::Opening { moves } => positioned
                    .with_animation(
                        SharedString::from(format!("open-{}-{moves}", pane.block_id)),
                        gpui::Animation::new(duration).with_easing(curve),
                        |el, t| el.opacity(t),
                    )
                    .into_any_element(),
            };
            area = area.child(positioned);
        }
        area = add_dividers(self, area, previous_layer, cx);
        if highlighting {
            area = area.children(self.render_moving_highlight(gap, theme));
        }
        if let Some(Drag::Divider { divider, .. }) = &self.drag {
            area = area.child(divider_guide(divider, theme));
        }
        let minimized = window.minimized_layers();
        if !minimized.is_empty() {
            let corner = self.settings.interface.minimized_corner;
            let header_offset = if self
                .focused
                .as_deref()
                .is_some_and(|block| self.header_shown(block))
            {
                px(34.)
            } else {
                px(0.)
            };
            let chips = minimized.into_iter().filter_map(|layer| {
                let layer_id = layer.layer_id.clone()?;
                let block = layer.blocks.first()?;
                let label = titles::pane_title(
                    block,
                    block.block_id.as_ref().and_then(|b| model.blocks.get(b)),
                );
                Some(
                    div()
                        .id(SharedString::from(format!("restore-{layer_id}")))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .h(px(28.))
                        .px(px(10.))
                        .rounded(theme.radius_small())
                        .bg(theme.surface_high)
                        .border(theme.border_width)
                        .border_color(theme.border)
                        .cursor_pointer()
                        .text_size(px(12.))
                        .child(icon("picture-in-picture").size(px(14.)))
                        .child(label)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|ws, event: &gpui::MouseDownEvent, _, _| {
                                ws.drag = Some(Drag::Minimized {
                                    start: event.position,
                                    moved: false,
                                });
                            }),
                        )
                        .on_click(cx.listener(move |ws, _, _, _| {
                            if !matches!(ws.drag, Some(Drag::Minimized { moved: true, .. })) {
                                ws.restore_layer(layer_id.clone());
                            }
                        })),
                )
            });
            area = area.child(
                div()
                    .absolute()
                    .when(corner.top(), |d| d.top(px(12.) + header_offset))
                    .when(!corner.top(), |d| d.bottom(px(12.)))
                    .when(corner.right(), |d| d.right(px(12.)))
                    .when(!corner.right(), |d| d.left(px(12.)))
                    .flex()
                    .gap(px(6.))
                    .children(chips),
            );
        }
        (area.into_any_element(), shared_actions)
    }

    fn floating_actions_footer(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let button = div()
            .id("floating-pane-actions")
            .role(Role::Button)
            .aria_label("Floating Pane Actions")
            .relative()
            .focusable()
            .tab_index(0)
            .h(px(28.))
            .min_w(px(28.))
            .max_w_full()
            .px(px(6.))
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(theme.radius_small())
            .border_2()
            .border_color(theme.text.opacity(0.))
            .focus_visible(|d| d.border_color(theme.primary))
            .hover(|d| d.bg(theme.overlay(0.1)))
            .cursor_pointer()
            .child(self.track_bounds("floating-pane-actions".into(), cx))
            .child(icon("dots").size(px(14.)).text_color(theme.text))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child("Floating Pane Actions"),
            )
            .tooltip(self.tip("pane.floating_actions", None))
            .on_click(cx.listener(|ws, _, window, cx| {
                ws.open_list(overlay::ListKind::FloatingPaneActions, window, cx);
            }));
        div()
            .flex()
            .flex_none()
            .justify_end()
            .px(px(6.))
            .border_t(theme.border_width)
            .border_color(theme.border)
            .bg(theme.surface)
            .text_size(px(12.))
            .child(button)
            .into_any_element()
    }

    fn pane_gap(&self) -> f32 {
        match self.settings.interface.pane_style {
            PaneStyle::Comfortable => 8.,
            PaneStyle::Compact => 2.,
        }
    }

    /// Fit the layer independently of its ratios so dragging a split can't move the frame.
    fn fit_floating_layer<'a>(
        &self,
        layer: &'a view::Layer,
        theme: &Theme,
    ) -> Option<floating_layout::Layout<'a>> {
        let id = layer.layer_id.as_deref()?;
        let node = layer.layout.as_ref()?;
        let mut rect = layer.rect();
        if layer.kind == "tiled" || layer.state.as_deref() == Some("minimized") || rect.w <= 0. {
            return None;
        }
        let area = f32::from(self.area.size.width);
        let has_headers = layer.blocks.iter().any(|block| {
            block
                .block_id
                .as_deref()
                .is_some_and(|id| self.header_shown(id))
        });
        let columns = floating_layout::columns(node) as f64;
        let min_width = if area > 0. && has_headers {
            let frame = self.pane_gap() + 2. * f32::from(theme.border_width);
            let full = f64::from(FLOATING_HEADER_MIN_WIDTH + frame) / f64::from(area);
            if full * columns <= 1. {
                full
            } else {
                f64::from(FLOATING_HEADER_COMPACT_WIDTH + frame) / f64::from(area)
            }
        } else {
            0.
        };
        rect.w = rect.w.max((min_width * columns).min(1.));
        rect.x = rect.x.clamp(0., (1. - rect.w).max(0.));
        if let Some(Drag::Layer {
            layer_id, bounds, ..
        }) = &self.drag
            && layer_id == id
        {
            rect = *bounds;
        }
        let drag = match &self.drag {
            Some(Drag::Divider {
                divider,
                sent: None,
                ..
            }) => Some(divider),
            _ => None,
        };
        let min_width = min_width.min(rect.w / columns);
        Some(floating_layout::Layout::fit(node, rect, min_width, drag))
    }

    #[allow(clippy::too_many_arguments)]
    fn pane_header(
        &self,
        block_id: &str,
        block: &view::Block,
        state: Option<&crate::rex::host::BlockState>,
        floating: Option<&str>,
        zoomed: bool,
        focused: bool,
        session: &str,
        rect: Rect,
        inner_width: f32,
        overflow: bool,
        fill: Option<u32>,
        opacity: f32,
        faded: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let motion = self.status_motion(cx);
        let label = titles::pane_title(block, state);
        let status = self.mark_for(self.active, block_id, state);
        let mut muted = if focused {
            theme.text
        } else {
            theme.text_muted
        };
        // On the program's color, the title stays readable: dark on light, light on dark.
        if let Some(rgb) = fill {
            let light = crate::ui::text_color::luminance(rgb) > 0.35;
            muted = gpui::hsla(
                0.,
                0.,
                if light { 0.08 } else { 0.95 },
                if focused { 1. } else { 0.7 },
            );
        }
        let surface = fill.map_or(theme.surface, crate::ui::theme::color);
        let surface_opacity = self
            .panes
            .get(block_id)
            .and_then(|pane| pane.read(cx).background())
            .zip(fill)
            .map_or(opacity, |(default, rgb)| {
                super::terminal::background_opacity(rgb, default, opacity)
            });
        let id = block_id.to_owned();
        let hover_only = self.settings.interface.pane_headers == PaneHeaders::Hover
            && !self.header_revealed(block_id);
        let group = SharedString::from(format!("pane-{block_id}"));
        let compact = floating.is_some()
            && self.area.size.width > px(0.)
            && inner_width + 0.01 < FLOATING_HEADER_MIN_WIDTH;
        let padding = if overflow {
            0.
        } else if compact {
            ((inner_width - SMALL_ICON_BUTTON_WIDTH - HEADER_GAP) / 2.).clamp(0., HEADER_PADDING)
        } else {
            HEADER_PADDING
        };
        let gap = if compact {
            HEADER_GAP.min((inner_width - SMALL_ICON_BUTTON_WIDTH).max(0.))
        } else {
            HEADER_GAP
        };
        let mut header = div()
            .id(SharedString::from(format!("header-{block_id}")))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(gap))
            .h(px(28.))
            .px(px(padding))
            .when(faded, |d| d.opacity(0.55))
            .border_b(theme.border_width)
            .border_color(theme.border)
            .text_size(px(12.))
            .text_color(muted)
            .when(hover_only, |d| {
                d.invisible().group_hover(group.clone(), |d| d.visible())
            })
            // The title and its activity: resting on them shows the pane's hover card.
            .child(
                div()
                    .id(SharedString::from(format!("header-title-{block_id}")))
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .h_full()
                    .items_center()
                    .gap(px(6.))
                    .hoverable_tooltip(
                        self.hover_card(hover_card::CardTarget::Pane(block_id.to_owned()), cx),
                    )
                    .tooltip_show_delay(hover_card::SHOW_DELAY)
                    .relative()
                    .child(self.track_bounds(format!("header:{block_id}"), cx))
                    // A double-click on the title renames the pane.
                    .on_click({
                        let (block, label) = (block_id.to_owned(), label.clone());
                        cx.listener(move |ws, event: &gpui::ClickEvent, window, cx| {
                            if event.click_count() >= 2 {
                                ws.open_rename(
                                    overlay::RenameTarget::Block(block.clone()),
                                    label.clone(),
                                    window,
                                    cx,
                                );
                            }
                        })
                    })
                    .child(crate::ui::program_icons::render_icon(
                        titles::program_icon(state),
                        18.,
                        muted,
                        theme,
                        self.panes
                            .get(block_id)
                            .and_then(|pane| pane.read(cx).default_colors()),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(label),
                    )
                    .children(
                        status.map(|(state, badge)| activity_mark(state, badge, &motion, theme)),
                    ),
            );
        let surface = if faded {
            theme.background.blend(surface.opacity(0.55))
        } else {
            surface
        };
        let background = div()
            .rounded_t(pane_inner_radius(
                theme,
                floating.is_some(),
                self.settings.interface.pane_style,
            ))
            .bg(surface.opacity(surface_opacity))
            .when(hover_only, |d| {
                d.bg(theme.background.opacity(opacity))
                    .group_hover(group, |d| d.bg(surface.opacity(surface_opacity)))
            });
        if floating.is_none() {
            let grab = block_id.to_owned();
            header = header.on_mouse_down(
                MouseButton::Left,
                cx.listener(move |ws, event: &gpui::MouseDownEvent, _, _| {
                    ws.press_for_drag(dragging::Grab::Pane(grab.clone()), event.position)
                }),
            );
        }
        if let Some(layer) = floating {
            let layer_id = layer.to_owned();
            let session = session.to_owned();
            header = header.cursor_move().on_mouse_down(
                MouseButton::Left,
                cx.listener(move |ws, event: &gpui::MouseDownEvent, _, cx| {
                    ws.drag = Some(Drag::Layer {
                        session: session.clone(),
                        layer_id: layer_id.clone(),
                        start: event.position,
                        origin: rect,
                        bounds: rect,
                    });
                    cx.stop_propagation();
                }),
            );
            if overflow {
                return background.child(header).into_any_element();
            }
            if compact {
                let block = block_id.to_owned();
                let actions = small_icon_button(
                    SharedString::from(format!("pane-actions-{block_id}")),
                    "dots",
                    muted,
                    theme,
                    cx.listener(move |ws, event: &gpui::ClickEvent, _, cx| {
                        ws.open_floating_header_menu(block.clone(), event.position(), cx);
                    }),
                )
                .role(Role::Button)
                .aria_label("Pane Actions")
                .tooltip(crate::ui::components::tooltip("Pane Actions", None));
                return background.child(header.child(actions)).into_any_element();
            }
            let minimize = layer.to_owned();
            header = header.child(
                small_icon_button(
                    SharedString::from(format!("minimize-{block_id}")),
                    "minus",
                    muted,
                    theme,
                    cx.listener(move |ws, _, _, _| ws.minimize_layer(minimize.clone())),
                )
                .tooltip(self.tip("pane.minimize_floating", Some("Minimize"))),
            );
        }
        let (zoom_id, float_id, close_id, split_id) =
            (id.clone(), id.clone(), id.clone(), id.clone());
        let header = header
            .child(
                small_icon_button(
                    SharedString::from(format!("split-{block_id}")),
                    "layout-columns",
                    muted,
                    theme,
                    cx.listener(move |ws, _, _, cx| {
                        ws.split(Some(split_id.clone()), true, true, cx)
                    }),
                )
                .tooltip(self.tip("pane.split.right", None)),
            )
            .child(
                small_icon_button(
                    SharedString::from(format!("zoom-{block_id}")),
                    if zoomed {
                        "arrows-minimize"
                    } else {
                        "arrows-maximize"
                    },
                    muted,
                    theme,
                    cx.listener(move |ws, _, _, _| ws.toggle_zoom(zoom_id.clone())),
                )
                .tooltip(self.tip(
                    "pane.zoom",
                    Some(if zoomed { "Unzoom Pane" } else { "Zoom Pane" }),
                )),
            )
            .child(
                small_icon_button(
                    SharedString::from(format!("float-{block_id}")),
                    if floating.is_some() {
                        "picture-in-picture-off"
                    } else {
                        "picture-in-picture"
                    },
                    muted,
                    theme,
                    cx.listener(move |ws, _, _, _| ws.toggle_float(float_id.clone())),
                )
                .tooltip(self.tip(
                    "pane.float",
                    Some(if floating.is_some() {
                        "Dock Pane"
                    } else {
                        "Float Pane"
                    }),
                )),
            )
            .child(
                small_icon_button(
                    SharedString::from(format!("close-{block_id}")),
                    "x",
                    muted,
                    theme,
                    cx.listener(move |ws, _, _, cx| {
                        ws.request_close(close_guard::CloseTarget::Pane(close_id.clone()), cx)
                    }),
                )
                .tooltip(self.tip("pane.close", None)),
            );
        background.child(header).into_any_element()
    }

    fn divider(
        &self,
        session: &str,
        divider: view::Divider,
        floating: Option<floating_layout::Limits>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rect = divider.rect;
        let horizontal = divider.horizontal;
        let id = SharedString::from(format!(
            "divider-{}-{}",
            divider.before_block, divider.after_block
        ));
        let session = session.to_owned();
        let ratio = divider.ratio;
        let handle = div()
            .id(id)
            .absolute()
            .hover(|d| d.bg(theme.overlay(0.12)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |ws, _, _, cx| {
                    ws.drag = Some(Drag::Divider {
                        session: session.clone(),
                        divider: divider.clone(),
                        limits: floating.unwrap_or(floating_layout::DEFAULT_LIMITS),
                        sent: floating.is_none().then(Instant::now),
                        original_ratio: ratio,
                    });
                    cx.stop_propagation();
                    cx.notify();
                }),
            );
        let handle = if horizontal {
            let x = rect.x + rect.w * ratio;
            handle
                .left(relative(x as f32))
                .ml(px(-4.))
                .w(px(8.))
                .top(relative(rect.y as f32))
                .h(relative(rect.h as f32))
                .cursor_col_resize()
        } else {
            let y = rect.y + rect.h * ratio;
            handle
                .top(relative(y as f32))
                .mt(px(-4.))
                .h(px(8.))
                .left(relative(rect.x as f32))
                .w(relative(rect.w as f32))
                .cursor_row_resize()
        };
        handle.into_any_element()
    }
}

/// The edge a pane card draws: Noctalia's card border, or with comfortable spacing a hairline
/// so the cards read apart on a background of the same color, as Rex draws them.
fn pane_edge(theme: &Theme, floating: bool, style: PaneStyle) -> Option<(Pixels, gpui::Hsla)> {
    // A floating pane is a popup over the others: Noctalia's popup border, or a faint edge
    // under its shadow as Rex draws it.
    if floating && !theme.card_borders {
        Some(if theme.popup_borders {
            (theme.border_width, theme.border)
        } else {
            (px(1.), theme.overlay(0.12))
        })
    } else if theme.card_borders || floating {
        Some((theme.border_width, theme.border))
    } else if style == PaneStyle::Comfortable {
        Some((px(1.), theme.overlay(0.08)))
    } else {
        None
    }
}

/// The radius inside a pane card's edge. The card clips its children to a rectangle,
/// so anything that fills the card to its edge rounds its own corners by this much.
/// The space around a pane in its slot. Neighbors each give half the gap; along the area's
/// edges a tiled pane gives the whole gap, so every gap is the same width. Floating panes
/// give half all round, which their minimum width allows for.
fn pane_inset(rect: Rect, floating: bool, gap: f32) -> gpui::Edges<f32> {
    const EDGE: f64 = 1e-6;
    let side = |at_edge: bool| if at_edge && !floating { gap } else { gap / 2. };
    gpui::Edges {
        top: side(rect.y <= EDGE),
        right: side(rect.x + rect.w >= 1. - EDGE),
        bottom: side(rect.y + rect.h >= 1. - EDGE),
        left: side(rect.x <= EDGE),
    }
}

fn pane_inner_radius(theme: &Theme, floating: bool, style: PaneStyle) -> Pixels {
    let inset = pane_edge(theme, floating, style).map_or(px(0.), |(width, _)| width);
    (theme.radius() - inset).max(px(0.))
}

fn resize_pane(session: &str, divider: &view::Divider) -> (&'static str, Value) {
    (
        "session.resize_pane",
        json!({
            "session_id": session,
            "direction": if divider.horizontal { "horizontal" } else { "vertical" },
            "before_block_id": divider.before_block,
            "after_block_id": divider.after_block,
            "ratio": divider.ratio,
        }),
    )
}

/// Sidebar row tints over the sidebar surface. They have to show on near-black themes, and
/// the selected tab stays a step above a hovered row.
const SIDEBAR_HOVER: f32 = 0.1;
const SIDEBAR_SELECTED: f32 = 0.15;

const HEADER_GAP: f32 = 6.;
const HEADER_PADDING: f32 = 8.;
const HEADER_TITLE_WIDTH: f32 = 48.;
const FLOATING_HEADER_MIN_WIDTH: f32 =
    5. * (SMALL_ICON_BUTTON_WIDTH + HEADER_GAP) + 2. * HEADER_PADDING + HEADER_TITLE_WIDTH;
const FLOATING_HEADER_COMPACT_WIDTH: f32 =
    SMALL_ICON_BUTTON_WIDTH + HEADER_GAP + 2. * HEADER_PADDING + HEADER_TITLE_WIDTH;

/// A line where a dragged divider will land.
fn divider_guide(divider: &view::Divider, theme: &Theme) -> AnyElement {
    let rect = divider.rect;
    let line = div().absolute().bg(theme.primary);
    if divider.horizontal {
        let x = rect.x + rect.w * divider.ratio;
        line.left(relative(x as f32))
            .ml(px(-1.))
            .w(px(2.))
            .top(relative(rect.y as f32))
            .h(relative(rect.h as f32))
            .into_any_element()
    } else {
        let y = rect.y + rect.h * divider.ratio;
        line.top(relative(y as f32))
            .mt(px(-1.))
            .h(px(2.))
            .left(relative(rect.x as f32))
            .w(relative(rect.w as f32))
            .into_any_element()
    }
}

/// The crossed-out speaker a muted tab shows.
fn muted_mark(color: Hsla, _theme: &Theme) -> AnyElement {
    icon("volume-off")
        .flex_none()
        .size(px(13.))
        .text_color(color.opacity(0.8))
        .into_any_element()
}

pub(super) fn state_color(state: ProgramState, theme: &Theme) -> Hsla {
    match state {
        ProgramState::Blocked => theme.secondary,
        ProgramState::Error => theme.error,
        ProgramState::Done => theme.tertiary,
        ProgramState::Working => theme.primary,
        ProgramState::Idle => theme.text_muted,
    }
}

/// Selection lifts the label; collapsing dims it against its own host surface.
fn disclosure_color(
    theme: &Theme,
    surface: gpui::Hsla,
    selected: bool,
    expanded: bool,
) -> gpui::Hsla {
    let label = if selected {
        theme.text_muted.blend(theme.text.opacity(0.5))
    } else {
        theme.text_muted
    };
    if expanded {
        label
    } else {
        surface.blend(label.opacity(0.75))
    }
}

/// A program's status, as Rex marks it: dots that light in turn while it works, and a
/// dot and its word when it needs the user, hopping now and then until it gets attention.
fn activity_mark(
    state: ProgramState,
    badge: &'static str,
    motion: &StatusMotion,
    theme: &Theme,
) -> AnyElement {
    if state == ProgramState::Working {
        return working_dots(motion, theme);
    }
    let tint = state_color(state, theme);
    let mut mark = div()
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(4.))
        .child(dot(tint, 7.));
    if matches!(
        state,
        ProgramState::Blocked | ProgramState::Error | ProgramState::Done
    ) {
        mark = mark.child(div().text_size(px(11.)).text_color(tint).child(badge));
    }
    if matches!(state, ProgramState::Blocked | ProgramState::Error)
        && let Some(hop) = motion.hop()
    {
        mark = mark.top(px(-hop));
    }
    mark.into_any_element()
}

fn working_dots(motion: &StatusMotion, theme: &Theme) -> AnyElement {
    let dots = (0..3).map(|index| {
        let opacity = motion.dot_opacity(index).unwrap_or(0.6);
        dot(theme.text, 4.).opacity(opacity)
    });
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(2.5))
        .px(px(2.))
        .children(dots)
        .into_any_element()
}

impl Workspace {
    /// Where a tab (`tab:ID`, or `side-tab:ID` in the sidebar) or a pane header's title
    /// (`header:BLOCK`) was last drawn, in window coordinates.
    pub fn element_bounds(&self, key: &str) -> Option<Bounds<Pixels>> {
        self.element_bounds
            .get(key)
            .or_else(|| self.drawn_bounds.get(key))
            .copied()
    }

    /// Records where its parent is drawn under `key`; the parent must be `relative`.
    fn track_bounds(&self, key: String, cx: &Context<Self>) -> impl IntoElement + use<> {
        let entity = cx.entity();
        canvas(
            move |bounds, _, cx| {
                entity.update(cx, |ws, cx| {
                    ws.element_bounds.insert(key.clone(), bounds);
                    if ws.sidebar_scroll_pending && ws.sidebar_scroll_target.as_ref() == Some(&key)
                    {
                        ws.sidebar_scroll_pending = false;
                        let workspace = cx.entity().downgrade();
                        cx.defer(move |cx| {
                            let _ = workspace
                                .update(cx, |ws, cx| ws.reveal_sidebar_session(bounds, cx));
                        });
                    }
                })
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    /// Where the last notice was drawn, in window coordinates.
    pub fn notice_bounds(&self) -> Option<Bounds<Pixels>> {
        self.notice_area
    }

    /// Start the dismissal timer for a notice that just appeared. The notice stays while the
    /// pointer is on it, and a replacement starts over.
    fn time_notice(&mut self, cx: &mut Context<Self>) {
        let Some(message) = self.notice.clone() else {
            self.notice_timer = None;
            return;
        };
        if self
            .notice_timer
            .as_ref()
            .is_some_and(|(timed, _)| *timed == message)
        {
            return;
        }
        let shown_for = notice_duration(&message);
        let timed = message.clone();
        let task = cx.spawn(async move |this, cx| {
            let mut wait = shown_for;
            loop {
                cx.background_executor().timer(wait).await;
                let Ok(done) = this.update(cx, |ws, cx| {
                    if ws.notice.as_ref() != Some(&timed) {
                        return true;
                    }
                    if ws.notice_hovered {
                        return false;
                    }
                    ws.notice = None;
                    cx.notify();
                    true
                }) else {
                    return;
                };
                if done {
                    return;
                }
                wait = NOTICE_LINGER;
            }
        });
        self.notice_timer = Some((message, task));
    }

    fn toggle_notice_details(&mut self, cx: &mut Context<Self>) {
        let Some(message) = self
            .notice
            .as_ref()
            .filter(|message| notice_summary(message).is_some())
        else {
            return;
        };
        self.collapsed_notice =
            (self.collapsed_notice.as_ref() != Some(message)).then(|| message.clone());
        cx.notify();
    }

    /// The innermost active key mode.
    pub fn active_mode(&self) -> Option<String> {
        let copy = self
            .focused
            .as_deref()
            .and_then(|block| self.host().handle.pane(block))
            .is_some_and(|pane| pane.in_copy_mode());
        if copy {
            Some("copy".into())
        } else {
            self.modes.last().cloned()
        }
    }

    /// How many keys of a sequence are waiting for the rest.
    pub fn pending_keys(&self) -> usize {
        self.pending.len()
    }

    /// The active mode, and the keys that can follow a started sequence.
    /// Whether the next keys of a sequence are listed now, for tests.
    pub fn showing_key_hints(&self) -> bool {
        self.settings.terminal.key_hints && !self.pending.is_empty()
    }

    fn key_hint(&self, theme: &Theme) -> Option<AnyElement> {
        let mode = self.active_mode();
        // The pane draws its own mode badge; only the sequence hint belongs here.
        let badge = mode.as_deref().filter(|&mode| mode != "copy");
        let hints = self.settings.terminal.key_hints && !self.pending.is_empty();
        if badge.is_none() && !hints {
            return None;
        }
        let mut pill = div()
            .absolute()
            .bottom(px(16.))
            .right(px(16.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .p(px(10.))
            .max_w(px(420.))
            .rounded(theme.radius())
            .bg(theme.surface_high)
            .when(theme.popup_borders, |d| {
                d.border(theme.border_width).border_color(theme.border)
            })
            .when(theme.popup_shadows, |d| d.shadow_lg())
            .text_size(px(12.));
        if let Some(mode) = badge {
            pill = pill.child(
                div()
                    .flex()
                    .gap(px(6.))
                    .child(
                        div()
                            .px(px(6.))
                            .rounded(theme.radius_small())
                            .bg(theme.primary)
                            .text_color(theme.on_primary)
                            .child(mode.to_owned()),
                    )
                    .child(div().text_color(theme.text_muted).child("Esc leaves")),
            );
        }
        if hints {
            let typed = self.pending.len();
            for binding in self
                .keymap
                .continuations(mode.as_deref(), &self.pending)
                .into_iter()
                .take(12)
            {
                let title = super::actions::find(&binding.action)
                    .map(|a| a.title.to_owned())
                    .or_else(|| {
                        self.keymap
                            .actions
                            .iter()
                            .find(|a| a.name == binding.action)
                            .and_then(|a| a.title.clone())
                    })
                    .unwrap_or_else(|| binding.action.clone());
                pill = pill.child(
                    div()
                        .flex()
                        .gap(px(10.))
                        .child(
                            div()
                                .min_w(px(70.))
                                .text_color(theme.primary)
                                .child(keymap::display(&binding.keys[typed..])),
                        )
                        .child(title),
                );
            }
        }
        Some(pill.into_any_element())
    }
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(link) = self.pending_settings_link.take() {
            cx.spawn_in(window, async move |this, cx| {
                let _ = this.update_in(cx, |ws, window, cx| {
                    if let Err(error) = ws.open_settings_link(&link, window, cx) {
                        ws.notice = Some(error);
                    }
                });
            })
            .detach();
        }
        self.window_active = window.is_window_active();
        if self.status_motion(cx).moving() {
            self.keep_status_moving(cx);
        }
        let translucent = self.settings.interface.translucent();
        window.set_background_appearance(if translucent {
            gpui::WindowBackgroundAppearance::Blurred
        } else {
            gpui::WindowBackgroundAppearance::Opaque
        });
        if self.settings_changed.take() {
            self.share_settings(cx);
        }
        if self.state_changed.take() {
            self.share_state(cx);
        }
        // Tabs and headers record where they're drawn again this frame; until then, reads
        // see the last frame's.
        self.drawn_bounds = std::mem::take(&mut self.element_bounds);
        self.settle_session_preview();
        let theme = Theme::get(cx).clone();
        let mut model = self.model();
        let loading_tab = self.apply_presented_tab(&mut model);
        let edge = self.settings.interface.sidebar_edge;
        let horizontal = edge.horizontal();
        let floats = self.sidebar_floats();
        self.reveal.window = window.viewport_size();
        if !floats {
            self.reveal.sidebar = false;
            self.reveal.slide = None;
            self.reveal.glow = 0.;
        }
        // An always-shown sidebar slides in and out beside the panes; one that isn't floats
        // over them while it's revealed.
        let docked_shown = !floats && self.settings.interface.sidebar;
        let slide = self.sidebar_slide(docked_shown, cx);
        let docked_drawn = docked_shown || slide.is_some_and(|(showing, _)| !showing);
        let floating_drawn = floats && (self.reveal.sidebar || self.sidebar_sliding_out());
        let sidebar_drawn = docked_drawn || floating_drawn;
        let activity_only = self.settings.interface.activity_view;
        let sidebar_target = (sidebar_drawn && !activity_only)
            .then(|| {
                model
                    .selected
                    .as_ref()
                    .map(|id| format!("session:{}:{id}", self.active))
            })
            .flatten();
        if self.sidebar_scroll_target != sidebar_target {
            self.sidebar_scroll_pending = sidebar_target.is_some();
            self.sidebar_scroll_target = sidebar_target;
        }
        let sidebar_width = self.sidebar_width();
        let bar_height = self.sidebar_bar_height();
        let content =
            sidebar_drawn.then(|| self.render_sidebar_content(&model, window, &theme, cx));
        let (docked, floating) = if floating_drawn {
            (None, content)
        } else {
            (content, None)
        };
        let docked = docked.map(|content| {
            let frame = div().relative().flex().flex_none().child(content).map(|d| {
                if horizontal {
                    d.w_full().h(px(bar_height))
                } else {
                    d.flex_col().h_full().w(px(sidebar_width))
                }
            });
            // Sliding in or out, the sidebar grows or shrinks across its edge; its contents
            // stay their size and are cut off.
            match slide {
                Some((showing, moves)) => {
                    let style = self.settings.interface.animation;
                    let full = if horizontal {
                        bar_height
                    } else {
                        sidebar_width
                    };
                    div()
                        .flex_none()
                        .overflow_hidden()
                        .map(|d| if horizontal { d.w_full() } else { d.h_full() })
                        .child(frame)
                        .with_animation(
                            ("sidebar-slide", moves as usize),
                            gpui::Animation::new(style.duration().unwrap_or_default())
                                .with_easing(motion::easing(style)),
                            move |el, t| {
                                let shown = if showing { t } else { 1. - t };
                                if horizontal {
                                    el.h(px(full * shown))
                                } else {
                                    el.w(px(full * shown))
                                }
                            },
                        )
                        .into_any_element()
                }
                None => frame.into_any_element(),
            }
        });
        let (panes, shared_actions) = if loading_tab {
            let previous_available = model
                .view()
                .is_some_and(|view| view.active_window_id.is_some());
            let (previous, shared_actions) = if previous_available {
                let (panes, shared_actions) = self.render_panes(&model, &theme, cx);
                (Some(panes), shared_actions)
            } else {
                (None, false)
            };
            let area = div()
                .relative()
                .flex()
                .flex_1()
                .min_w_0()
                .children(previous)
                .bg(theme.background)
                .child(self.render_tab_wait(previous_available, &theme, cx))
                .into_any_element();
            (area, shared_actions)
        } else {
            self.render_panes(&model, &theme, cx)
        };
        // With sessions only in the sidebar, the selected one's tabs run above the panes,
        // or float down over them on hover.
        let floating_strip = (self.tab_strip_floats() && self.tab_strip_drawn())
            .then(|| self.render_floating_tab_strip(&model, window, &theme, cx));
        let panes = if self.tab_strip_floats() {
            let glow = self.render_strip_glow(&theme, window, cx);
            div()
                .relative()
                .flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .child(panes)
                .children(glow)
                .into_any_element()
        } else if self.tabs_above() {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .child(self.render_tab_strip(&model, window, &theme, cx))
                .child(panes)
                .into_any_element()
        } else {
            panes
        };
        // The sidebar's surface spans the window, so the panes sit on it.
        let row = div()
            .relative()
            .flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .when(horizontal, |d| d.flex_col())
            .bg(self.sidebar_surface(&theme));
        // The side sidebar's edge goes over both sides of the seam, drawn after the panes so
        // its pane side can be grabbed too. Not while the sidebar slides.
        let resize = (docked.is_some() && slide.is_none() && !horizontal)
            .then(|| self.render_sidebar_edge(edge, sidebar_width, cx));
        let body = match docked {
            Some(side) if matches!(edge, SidebarEdge::Right | SidebarEdge::Bottom) => {
                row.child(panes).child(side)
            }
            Some(side) => row.child(side).child(panes),
            None => row.child(panes),
        }
        .children(resize);
        let glow = self.render_sidebar_glow(&theme, window, cx);
        let floating = floating.map(|content| {
            self.render_floating_sidebar(content, sidebar_width, bar_height, &theme, cx)
        });
        if self.notice.is_none() {
            self.notice_area = None;
            self.notice_hovered = false;
        }
        self.time_notice(cx);
        if self.collapsed_notice != self.notice {
            self.collapsed_notice = None;
        }
        let position = self.settings.notifications.notice_position;
        // Notices keep clear of a sidebar docked along the edge they're near.
        let docked_along = |side: SidebarEdge| {
            if !floats && self.settings.interface.sidebar && edge == side {
                bar_height
            } else {
                0.
            }
        };
        let (notice_top, notice_bottom) = (
            16. + docked_along(SidebarEdge::Top),
            16. + docked_along(SidebarEdge::Bottom),
        );
        let entity = cx.entity();
        let notice = self.notice.clone().map(|message| {
            let copy_link = self.notice_forward_link(&message);
            let summary = notice_summary(&message);
            let collapsed = summary.is_some() && self.collapsed_notice.is_some();
            let visible = if collapsed {
                summary.unwrap_or(&message)
            } else {
                &message
            };
            let tracker = canvas(
                move |bounds, _, cx| entity.update(cx, |ws, _| ws.notice_area = Some(bounds)),
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0();
            let card = div()
                .id("notice")
                .occlude()
                .on_hover(cx.listener(|ws, hovered: &bool, _, _| ws.notice_hovered = *hovered))
                .relative()
                .max_w(px(440.))
                .child(tracker)
                .flex()
                .items_center()
                .gap(px(10.))
                .p(px(10.))
                .rounded(theme.radius())
                .bg(theme.surface_high)
                .border(theme.border_width)
                .border_color(if theme.popup_borders {
                    theme.border
                } else {
                    theme.overlay(0.1)
                })
                .when(theme.popup_shadows, |d| d.shadow_lg())
                .child(if copy_link.is_some() {
                    icon("world")
                        .flex_none()
                        .size(px(16.))
                        .text_color(theme.primary)
                } else {
                    icon("alert-triangle")
                        .flex_none()
                        .size(px(16.))
                        .text_color(theme.error)
                })
                .child(
                    div()
                        .min_w_0()
                        .text_size(px(13.))
                        .when(collapsed, |d| {
                            d.overflow_hidden().text_ellipsis().whitespace_nowrap()
                        })
                        .child(visible.to_owned()),
                )
                .children(copy_link.map(|link| {
                    preferences::button("copy-forward-link", "Copy Link", false, &theme).on_click(
                        move |_, _, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(link.clone()));
                        },
                    )
                }))
                .when(summary.is_some(), |card| {
                    let label = if collapsed {
                        "Expand Notice"
                    } else {
                        "Collapse Notice"
                    };
                    card.child(
                        small_icon_button(
                            "notice-disclosure",
                            if collapsed {
                                "chevron-down"
                            } else {
                                "chevron-up"
                            },
                            theme.text_muted,
                            &theme,
                            cx.listener(|ws, _, _, cx| ws.toggle_notice_details(cx)),
                        )
                        .size(px(24.))
                        .relative()
                        .focusable()
                        .tab_index(0)
                        .role(Role::Button)
                        .aria_label(label)
                        .aria_expanded(!collapsed)
                        .border_2()
                        .border_color(theme.text.opacity(0.))
                        .focus_visible(|d| d.border_color(theme.primary))
                        .tooltip(crate::ui::components::tooltip(label, None))
                        .child(self.track_bounds("notice-disclosure".into(), cx)),
                    )
                })
                .child(
                    small_icon_button(
                        "dismiss-notice",
                        "x",
                        theme.text_muted,
                        &theme,
                        cx.listener(|ws, _, _, cx| {
                            ws.notice = None;
                            cx.notify();
                        }),
                    )
                    .tooltip(self.tip("client.notice.dismiss", None)),
                );
            div()
                .absolute()
                .left(px(16.))
                .right(px(16.))
                .when(position.top(), |d| d.top(px(notice_top)))
                .when(!position.top(), |d| d.bottom(px(notice_bottom)))
                .flex()
                .map(|d| match position.column() {
                    0 => d.justify_start(),
                    2 => d.justify_end(),
                    _ => d.justify_center(),
                })
                .child(card)
        });
        div()
            .id("workspace")
            .track_focus(&self.focus)
            .key_context("Workspace")
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .when(!translucent, |d| d.bg(theme.background))
            .text_color(theme.text)
            .font_family(theme.ui_font.clone())
            .capture_key_down(cx.listener(Self::on_key_down))
            .on_modifiers_changed(
                cx.listener(|ws, event: &gpui::ModifiersChangedEvent, _, cx| {
                    ws.tab_hint_modifiers_changed(event.modifiers, cx);
                    for pane in ws.panes.values() {
                        pane.update(cx, |pane, cx| pane.link_modifiers_changed(cx));
                    }
                }),
            )
            .on_mouse_move(cx.listener(|ws, event: &MouseMoveEvent, window, cx| {
                if !ws.drag_input_active() {
                    ws.on_mouse_move(event, window, cx);
                }
            }))
            .on_scroll(cx.listener(|ws, event, _, cx| ws.on_swipe(event, cx)))
            .child(self.drag_input(cx))
            .child(body)
            .children(shared_actions.then(|| self.floating_actions_footer(&theme, cx)))
            .children(glow)
            // Floating panels come after every glow, so no glow's bend reaches them.
            .children(floating_strip)
            .children(floating)
            .children(notice)
            .children(self.key_hint(&theme))
            .children(self.render_find(&theme, cx))
            .children(self.render_overlay(window, &theme, cx))
            .children(self.render_uploads(&theme, cx))
            .children(self.render_update(&theme, cx))
            .children(self.render_quick_look(&theme, cx))
            .children(self.render_context_menu(&theme, cx))
            .children(self.render_drag(&theme))
            .children(self.render_ssh_question(&theme, cx))
            .children(self.render_focus_trail(window, &theme, cx))
    }
}

/// How long a notice stays up: about three seconds as in Rex, plus reading time for
/// longer messages.
fn notice_duration(message: &str) -> std::time::Duration {
    let reading = 50 * message.chars().count() as u64;
    std::time::Duration::from_millis((3_000 + reading).min(12_000))
}

/// How long a notice lingers after the pointer leaves it.
const NOTICE_LINGER: std::time::Duration = std::time::Duration::from_millis(1_500);

fn notice_summary(message: &str) -> Option<&str> {
    let (first, _) = message.trim().split_once('\n')?;
    Some(first.trim_end())
}

#[cfg(test)]
mod notice_tests {
    use super::notice_duration;

    #[test]
    fn notices_stay_longer_for_longer_messages() {
        assert_eq!(notice_duration("Copied").as_millis(), 3_300);
        assert_eq!(notice_duration(&"x".repeat(80)).as_millis(), 7_000);
        assert_eq!(notice_duration(&"x".repeat(1_000)).as_millis(), 12_000);
    }
}

#[cfg(test)]
mod pane_inset_tests {
    use super::{Rect, pane_inset};

    #[test]
    fn tiled_gaps_are_as_wide_at_the_edges_as_between_panes() {
        let left = Rect {
            x: 0.,
            y: 0.,
            w: 0.5,
            h: 1.,
        };
        let right = Rect { x: 0.5, ..left };
        let (tiled_left, tiled_right) = (pane_inset(left, false, 8.), pane_inset(right, false, 8.));
        assert_eq!(tiled_left.right + tiled_right.left, 8.);
        assert_eq!(
            [
                tiled_left.left,
                tiled_left.top,
                tiled_left.bottom,
                tiled_right.right
            ],
            [8.; 4]
        );
        let floating = pane_inset(left, true, 8.);
        assert_eq!([floating.left, floating.right], [4.; 2]);
    }
}
