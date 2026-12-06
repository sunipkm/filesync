//! The desktop window: devices, a remote file browser for pulling,
//! transfers, and settings, plus the send dialog (drag-and-drop, tray,
//! context menu via IPC) and prompts for pair requests and incoming offers.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::{Color32, Id, Label, RichText, Sense, Ui};
use egui_phosphor::regular as ic;

use crate::chat;
use crate::config::Share;
use crate::fsutil::{human_bytes, human_duration, human_rate};
use crate::identity::short_id;
use crate::node::{Answer, Direction, Node, PromptKind, Target, TransferState, UiEvent};
use crate::protocol::DirEntry;
use crate::theme::{
    self, ACCENT, BORDER, DANGER, OK, SURFACE, TEXT, TEXT_DIM, TEXT_FAINT, WARN, dim, faint,
};
use crate::transport::Preference;
use crate::{discovery, icon, integration, tray, window_chrome};

pub fn run(node: Arc<Node>) -> eframe::Result<()> {
    #[cfg(all(unix, not(target_os = "macos")))]
    integration::spawn_desktop_registration();

    #[allow(unused_mut)]
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("FileSync")
        .with_inner_size([960.0, 640.0])
        .with_min_inner_size([720.0, 460.0])
        .with_drag_and_drop(true)
        .with_icon(icon::app_icon());
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        viewport = viewport.with_app_id(integration::APP_ID);
    }
    // Dev-only: FILESYNC_WINDOW=WxH (UI snapshots).
    #[cfg(debug_assertions)]
    if let Some((w, h)) = std::env::var("FILESYNC_WINDOW")
        .ok()
        .and_then(|v| {
            v.split_once('x')
                .map(|(w, h)| (w.parse::<f32>(), h.parse::<f32>()))
        })
        .and_then(|(w, h)| Some((w.ok()?, h.ok()?)))
    {
        viewport = viewport.with_inner_size([w, h]);
    }
    let viewport = window_chrome::configure(viewport);
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "FileSync",
        options,
        Box::new(move |cc| {
            theme::install(&cc.egui_ctx);
            let ctx = cc.egui_ctx.clone();
            node.set_notifier(move |_| ctx.request_repaint());
            // Clicking the Dock icon brings the hidden window back.
            #[cfg(target_os = "macos")]
            {
                let n = node.clone();
                crate::macos::on_dock_reopen(move || n.push_ui_event(UiEvent::Show));
            }
            let tray = tray::build();
            Ok(Box::new(App::new(node, tray)))
        }),
    )
}

/// Result slot for work spawned on the tokio runtime.
type Slot<T> = Arc<Mutex<Option<T>>>;

fn spawn_into<T, F>(node: &Arc<Node>, fut: F) -> Slot<T>
where
    T: Send + 'static,
    F: Future<Output = T> + Send + 'static,
{
    let slot: Slot<T> = Arc::new(Mutex::new(None));
    let s = slot.clone();
    let n = node.clone();
    node.rt.spawn(async move {
        let r = fut.await;
        *s.lock().unwrap() = Some(r);
        n.notify();
    });
    slot
}

fn take<T>(slot: &Slot<T>) -> Option<T> {
    slot.lock().unwrap().take()
}

fn format_mtime(secs: i64) -> String {
    use chrono::TimeZone;
    match chrono::Local.timestamp_opt(secs, 0).single() {
        Some(t) if secs > 0 => t.format("%Y-%m-%d %H:%M").to_string(),
        _ => "—".into(),
    }
}

fn plural(n: u64, one: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {one}s")
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Devices,
    Chat,
    Browse,
    Transfers,
    Settings,
}

/// Title row of a view, with optional right-aligned actions.
fn header(ui: &mut Ui, title: &str, actions: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.set_height(32.0);
        ui.label(RichText::new(title).font(theme::semibold(18.0)).color(TEXT));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), actions);
    });
    ui.add_space(4.0);
}

// ─────────────────────────── remote browser ───────────────────────────

struct RemoteBrowser {
    peer_id: String,
    path: String,
    listing: Option<Result<Vec<DirEntry>, String>>,
    pending: Option<Slot<Result<Vec<DirEntry>, String>>>,
    selected: BTreeSet<String>,
}

impl RemoteBrowser {
    fn new(node: &Arc<Node>, peer_id: String, path: String) -> Self {
        let mut b = RemoteBrowser {
            peer_id,
            path,
            listing: None,
            pending: None,
            selected: BTreeSet::new(),
        };
        b.load(node);
        b
    }

    fn load(&mut self, node: &Arc<Node>) {
        let (n, id, p) = (node.clone(), self.peer_id.clone(), self.path.clone());
        self.pending = Some(spawn_into(node, async move {
            n.list(&id, &p).await.map_err(|e| {
                let name = n.device_name(&id).unwrap_or_default();
                crate::node::describe_failure(&e, &name)
            })
        }));
        self.selected.clear();
    }

    fn cd(&mut self, node: &Arc<Node>, path: String) {
        self.path = path;
        self.listing = None;
        self.load(node);
    }

    fn poll(&mut self) {
        if let Some(r) = self.pending.as_ref().and_then(take) {
            self.listing = Some(r);
            self.pending = None;
        }
    }

    fn join(&self, name: &str) -> String {
        if self.path.is_empty() {
            name.to_string()
        } else {
            format!("{}/{}", self.path, name)
        }
    }

    fn selected_bytes(&self) -> u64 {
        match &self.listing {
            Some(Ok(entries)) => entries
                .iter()
                .filter(|e| self.selected.contains(&self.join(&e.name)))
                .map(|e| e.size)
                .sum(),
            _ => 0,
        }
    }

    fn breadcrumb(&mut self, ui: &mut Ui, node: &Arc<Node>, device_name: &str) {
        let mut go: Option<String> = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if ui
                .add_enabled(!self.path.is_empty(), theme::ghost_icon(ic::ARROW_UP))
                .on_hover_text("Up")
                .clicked()
            {
                go = Some(match self.path.rsplit_once('/') {
                    Some((parent, _)) => parent.to_string(),
                    None => String::new(),
                });
            }
            if ui.add(theme::ghost(device_name)).clicked() {
                go = Some(String::new());
            }
            let mut acc = String::new();
            for part in self.path.split('/').filter(|p| !p.is_empty()) {
                ui.label(theme::icon(ic::CARET_RIGHT).color(TEXT_FAINT).small());
                if !acc.is_empty() {
                    acc.push('/');
                }
                acc.push_str(part);
                if ui.add(theme::ghost(part)).clicked() {
                    go = Some(acc.clone());
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(theme::ghost_icon(ic::ARROWS_CLOCKWISE))
                    .on_hover_text("Refresh")
                    .clicked()
                {
                    go = Some(self.path.clone());
                }
                if self.pending.is_some() {
                    ui.spinner();
                }
            });
        });
        if let Some(p) = go {
            self.cd(node, p);
        }
    }

    /// The listing as a table. `dirs_only` hides files (destination
    /// picking); `selectable` adds checkboxes (pulling).
    fn table(&mut self, ui: &mut Ui, node: &Arc<Node>, dirs_only: bool, selectable: bool) {
        self.poll();
        const SIZE_W: f32 = 80.0;
        const DATE_W: f32 = 130.0;
        let show_meta = !dirs_only;
        let mut go: Option<String> = None;

        // Column header.
        ui.horizontal(|ui| {
            ui.add_space(10.0);
            if selectable {
                ui.add_space(26.0);
            }
            ui.label(faint("NAME"));
            if show_meta {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_space(10.0);
                    ui.add_sized([DATE_W, 16.0], Label::new(faint("MODIFIED")));
                    ui.add_sized([SIZE_W, 16.0], Label::new(faint("SIZE")));
                });
            }
        });
        ui.painter().hline(
            ui.available_rect_before_wrap().x_range(),
            ui.cursor().top(),
            egui::Stroke::new(1.0, BORDER),
        );

        let entries = match &self.listing {
            None => {
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(dim("Loading"));
                });
                return;
            }
            Some(Err(e)) => {
                ui.add_space(8.0);
                ui.colored_label(DANGER, e.as_str());
                return;
            }
            Some(Ok(entries)) => entries
                .iter()
                .filter(|e| e.is_dir || !dirs_only)
                .cloned()
                .collect::<Vec<_>>(),
        };
        let at_root = self.path.is_empty();
        if entries.is_empty() {
            ui.add_space(8.0);
            ui.label(dim("Empty"));
        }
        egui::ScrollArea::vertical()
            .id_salt(("remote_table", dirs_only))
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for e in &entries {
                    let full = self.join(&e.name);
                    theme::row(ui, 30.0, |ui| {
                        if selectable {
                            let mut on = self.selected.contains(&full);
                            if ui.checkbox(&mut on, "").changed() {
                                if on {
                                    self.selected.insert(full.clone());
                                } else {
                                    self.selected.remove(&full);
                                }
                            }
                        }
                        let (glyph, color) = if at_root {
                            (ic::HARD_DRIVES, ACCENT)
                        } else if e.is_dir {
                            (ic::FOLDER_SIMPLE, ACCENT)
                        } else {
                            (ic::FILE, TEXT_FAINT)
                        };
                        ui.label(theme::icon(glyph).color(color));
                        let meta_w = if show_meta {
                            SIZE_W + DATE_W + 20.0
                        } else {
                            0.0
                        };
                        let name_w = (ui.available_width() - meta_w).max(40.0);
                        ui.allocate_ui(egui::vec2(name_w, 28.0), |ui| {
                            ui.set_min_width(name_w);
                            let text = RichText::new(&e.name).color(TEXT);
                            if e.is_dir {
                                let r = ui
                                    .add(Label::new(text).truncate().sense(Sense::click()))
                                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                                if r.clicked() {
                                    go = Some(full.clone());
                                }
                            } else {
                                ui.add(Label::new(text).truncate());
                            }
                        });
                        if show_meta {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.add_sized(
                                        [DATE_W, 16.0],
                                        Label::new(dim(if at_root {
                                            String::new()
                                        } else {
                                            format_mtime(e.mtime)
                                        })),
                                    );
                                    ui.add_sized(
                                        [SIZE_W, 16.0],
                                        Label::new(dim(if e.is_dir {
                                            "—".to_string()
                                        } else {
                                            human_bytes(e.size)
                                        })),
                                    );
                                },
                            );
                        }
                    });
                }
            });
        if let Some(p) = go {
            self.cd(node, p);
        }
    }
}

// ───────────────────────────── send dialog ─────────────────────────────

struct SendDialog {
    paths: Vec<PathBuf>,
    target: Option<Target>,
    manual_addr: String,
    /// Remote destination directory (paired targets). `None`: the
    /// receiver's download folder.
    dest: Option<String>,
    browser: Option<RemoteBrowser>,
    delete: bool,
}

impl SendDialog {
    fn new(paths: Vec<PathBuf>) -> Self {
        SendDialog {
            paths,
            target: None,
            manual_addr: String::new(),
            dest: None,
            browser: None,
            delete: false,
        }
    }

    fn add(&mut self, more: Vec<PathBuf>) {
        for p in more {
            if !self.paths.contains(&p) {
                self.paths.push(p);
            }
        }
    }
}

// ─────────────────────────────── settings ───────────────────────────────

struct SettingsDraft {
    name: String,
    port: String,
    download_dir: String,
    accept_unpaired: bool,
    close_to_tray: bool,
    transport: Preference,
    shares: Vec<Share>,
}

impl SettingsDraft {
    fn from_node(node: &Node) -> Self {
        let c = node.config.lock().unwrap();
        SettingsDraft {
            name: c.name.clone(),
            port: c.port.to_string(),
            download_dir: c.download_dir.display().to_string(),
            accept_unpaired: c.accept_unpaired,
            close_to_tray: c.close_to_tray,
            transport: c.transport,
            shares: c.shares.clone(),
        }
    }
}

// ──────────────────────────────── app ────────────────────────────────

struct Toast {
    at: Instant,
    text: String,
    ok: bool,
    /// Clicking opens the chat with this device.
    chat: Option<String>,
}

struct App {
    node: Arc<Node>,
    tab: Tab,
    tray: Option<tray_icon::TrayIcon>,
    force_quit: bool,
    send: Option<SendDialog>,
    browse: Option<RemoteBrowser>,
    browse_delete: bool,
    addr_input: String,
    edit_addr: Option<(String, String)>,
    pairing: Vec<(String, Slot<anyhow::Result<String>>)>,
    settings: SettingsDraft,
    toasts: Vec<Toast>,
    integration_installed: bool,
    offer_dest: HashMap<u64, PathBuf>,
    seen_prompts: HashSet<u64>,
    chat_peer: Option<String>,
    composer: String,
    thumbs: HashMap<String, Thumb>,
    #[cfg(debug_assertions)]
    snapshot: Option<dev::Snapshot>,
    /// Dev-only: FILESYNC_DEBUG_CLOSE_AFTER=secs requests a window close
    /// (the user-facing close path: hide to tray) once, for testing.
    #[cfg(debug_assertions)]
    debug_close_at: Option<Instant>,
}

/// Inline image preview state, keyed by message ID.
enum Thumb {
    Loading(Slot<Option<egui::ColorImage>>),
    Ready(egui::TextureHandle),
    Failed,
}

/// Dev-only: `FILESYNC_SNAPSHOT=out.png [FILESYNC_SNAPSHOT_DELAY=secs]
/// [FILESYNC_TAB=devices|browse|transfers|settings]` renders the window to
/// a PNG via egui's own framebuffer capture (no OS screen-recording
/// permission needed), then quits. Used to review the UI while iterating.
#[cfg(debug_assertions)]
mod dev {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    pub struct Snapshot {
        path: PathBuf,
        at: Instant,
        requested: bool,
        done: Arc<AtomicBool>,
    }

    impl Snapshot {
        pub fn from_env() -> Option<Self> {
            let path = PathBuf::from(std::env::var_os("FILESYNC_SNAPSHOT")?);
            let delay: f32 = std::env::var("FILESYNC_SNAPSHOT_DELAY")
                .ok()
                .and_then(|d| d.parse().ok())
                .unwrap_or(2.0);
            Some(Snapshot {
                path,
                at: Instant::now() + Duration::from_secs_f32(delay),
                requested: false,
                done: Arc::new(AtomicBool::new(false)),
            })
        }

        /// Returns true once the PNG is written and the app should quit.
        pub fn tick(&mut self, ctx: &egui::Context) -> bool {
            ctx.request_repaint_after(Duration::from_millis(50));
            if !self.requested && Instant::now() >= self.at {
                self.requested = true;
                let (path, done) = (self.path.clone(), self.done.clone());
                let c = ctx.clone();
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(
                    egui::ScreenshotCallback::new(move |img| {
                        let [w, h] = img.resolution();
                        let bytes: Vec<u8> =
                            img.pixels().iter().flat_map(|p| p.to_array()).collect();
                        if let Some(buf) = image::RgbaImage::from_raw(w as u32, h as u32, bytes) {
                            let _ = buf.save(&path);
                        }
                        done.store(true, Ordering::SeqCst);
                        c.request_repaint();
                    }),
                ));
            }
            self.done.load(Ordering::SeqCst)
        }
    }
}

impl App {
    fn new(node: Arc<Node>, tray: Option<tray_icon::TrayIcon>) -> Self {
        let mut app = App {
            settings: SettingsDraft::from_node(&node),
            node,
            tab: Tab::Devices,
            tray,
            force_quit: false,
            send: None,
            browse: None,
            browse_delete: false,
            addr_input: String::new(),
            edit_addr: None,
            pairing: Vec::new(),
            toasts: Vec::new(),
            integration_installed: integration::is_installed(),
            offer_dest: Default::default(),
            seen_prompts: Default::default(),
            chat_peer: None,
            composer: String::new(),
            thumbs: HashMap::new(),
            #[cfg(debug_assertions)]
            snapshot: dev::Snapshot::from_env(),
            #[cfg(debug_assertions)]
            debug_close_at: std::env::var("FILESYNC_DEBUG_CLOSE_AFTER")
                .ok()
                .and_then(|s| s.parse::<f32>().ok())
                .map(|s| Instant::now() + Duration::from_secs_f32(s)),
        };
        if cfg!(debug_assertions) {
            app.tab = match std::env::var("FILESYNC_TAB").as_deref() {
                Ok("browse") => Tab::Browse,
                Ok("chat") => Tab::Chat,
                Ok("transfers") => Tab::Transfers,
                Ok("settings") => Tab::Settings,
                _ => app.tab,
            };
        }
        app
    }

    fn toast(&mut self, text: impl Into<String>, ok: bool) {
        self.toasts.push(Toast {
            at: Instant::now(),
            text: text.into(),
            ok,
            chat: None,
        });
    }

    fn open_chat(&mut self, peer: &str) {
        self.chat_peer = Some(peer.to_string());
        self.tab = Tab::Chat;
    }

    fn show_and_focus(ctx: &egui::Context) {
        log::debug!("showing window");
        // Visible(true) undoes the hide; Minimized(false) undoes the
        // Wayland fallback (where Visible is a no-op).
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn open_send(&mut self, paths: Vec<PathBuf>, target: Option<Target>) {
        match &mut self.send {
            // Explorer launches one process per selected file: merge them.
            Some(d) => {
                d.add(paths);
                if target.is_some() {
                    d.target = target;
                }
            }
            None => {
                let mut d = SendDialog::new(paths);
                d.target = target;
                self.send = Some(d);
            }
        }
    }

    fn pick_and_send(&mut self, target: Option<Target>) {
        if let Some(files) = rfd::FileDialog::new().pick_files() {
            self.open_send(files, target);
        }
    }

    fn start_pair(&mut self, target: Target) {
        let label = self.node.target_label(&target);
        let n = self.node.clone();
        let slot = spawn_into(&self.node, async move { n.pair(&target).await });
        self.pairing.push((label, slot));
    }

    // ───────────── background events (runs even while hidden) ─────────────

    fn drain_events(&mut self, ctx: &egui::Context) {
        let events: Vec<UiEvent> = std::mem::take(&mut *self.node.ui_events.lock().unwrap());
        for ev in events {
            match ev {
                UiEvent::Show => Self::show_and_focus(ctx),
                UiEvent::Send(paths) => {
                    Self::show_and_focus(ctx);
                    self.open_send(paths, None);
                }
                UiEvent::Chat(peer) => {
                    let focused = ctx.input(|i| i.viewport().focused.unwrap_or(false));
                    let viewing = self.tab == Tab::Chat && self.chat_peer.as_deref() == Some(&peer);
                    if !(focused && viewing) {
                        ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                            egui::UserAttentionType::Informational,
                        ));
                    }
                    if focused && !viewing {
                        let name = self.node.device_name(&peer).unwrap_or_default();
                        let preview = self
                            .node
                            .chat
                            .lock()
                            .unwrap()
                            .last(&peer)
                            .map(|m| m.preview())
                            .unwrap_or_default();
                        self.toasts.push(Toast {
                            at: Instant::now(),
                            text: format!("{name}: {preview}"),
                            ok: true,
                            chat: Some(peer.clone()),
                        });
                    }
                }
            }
        }

        while let Ok(event) = tray_icon::TrayIconEvent::receiver().try_recv() {
            if let tray_icon::TrayIconEvent::Click {
                button: tray_icon::MouseButton::Left,
                button_state: tray_icon::MouseButtonState::Up,
                ..
            } = event
            {
                Self::show_and_focus(ctx);
            }
        }
        while let Ok(event) = tray_icon::menu::MenuEvent::receiver().try_recv() {
            match event.id.as_ref() {
                tray::MENU_SHOW => Self::show_and_focus(ctx),
                tray::MENU_SEND => {
                    Self::show_and_focus(ctx);
                    self.pick_and_send(None);
                }
                tray::MENU_QUIT => {
                    self.force_quit = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                _ => {}
            }
        }

        // A new prompt (pair request, incoming offer) pops the window.
        let ids: Vec<u64> = self
            .node
            .prompts
            .lock()
            .unwrap()
            .iter()
            .map(|p| p.id)
            .collect();
        for id in &ids {
            if self.seen_prompts.insert(*id) {
                Self::show_and_focus(ctx);
                ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                    egui::UserAttentionType::Informational,
                ));
            }
        }
        self.seen_prompts.retain(|id| ids.contains(id));

        let mut done = Vec::new();
        for (i, (label, slot)) in self.pairing.iter().enumerate() {
            if let Some(r) = take(slot) {
                done.push((i, label.clone(), r));
            }
        }
        for (i, label, r) in done.into_iter().rev() {
            self.pairing.remove(i);
            match r {
                Ok(name) => self.toast(format!("Paired with {name}"), true),
                Err(e) => self.toast(
                    format!(
                        "Pairing with {label} failed: {}",
                        crate::node::describe_failure(&e, &label)
                    ),
                    false,
                ),
            }
        }

        let close_to_tray = self.node.config.lock().unwrap().close_to_tray;
        if ctx.input(|i| i.viewport().close_requested())
            && !self.force_quit
            && close_to_tray
            && self.tray.is_some()
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            #[cfg(all(unix, not(target_os = "macos")))]
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }

        let busy = self
            .node
            .transfers
            .lock()
            .unwrap()
            .iter()
            .any(|t| !t.is_finished());
        // Tray events don't wake the event loop on their own: keep polling.
        // Faster while transferring, for smooth progress and rates.
        ctx.request_repaint_after(Duration::from_millis(if busy { 200 } else { 250 }));
    }

    // ─────────────────────────────── chrome ───────────────────────────────

    fn sidebar(&mut self, ui: &mut Ui) {
        ui.add_space(10.0);
        let active = self
            .node
            .transfers
            .lock()
            .unwrap()
            .iter()
            .filter(|t| !t.is_finished())
            .count();
        let prompts = self.node.prompts.lock().unwrap().len();
        let unread: usize = self.node.chat.lock().unwrap().unread.values().sum();
        let items = [
            (Tab::Devices, ic::DEVICES, "Devices", prompts),
            (Tab::Chat, ic::CHAT_CIRCLE, "Chat", unread),
            (Tab::Browse, ic::FOLDER_OPEN, "Browse", 0),
            (Tab::Transfers, ic::ARROWS_DOWN_UP, "Transfers", active),
            (Tab::Settings, ic::GEAR_SIX, "Settings", 0),
        ];
        for (tab, glyph, label, badge) in items {
            let selected = self.tab == tab;
            let (_, resp) = theme::nav_item(ui, selected, |ui| {
                ui.label(theme::icon(glyph).size(15.0).color(if selected {
                    ACCENT
                } else {
                    TEXT_DIM
                }));
                ui.label(
                    RichText::new(label)
                        .font(theme::medium(13.0))
                        .color(if selected { TEXT } else { TEXT_DIM }),
                );
                if badge > 0 {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(badge.to_string())
                                .font(theme::medium(11.0))
                                .color(ACCENT),
                        );
                    });
                }
            });
            if resp.clicked() {
                self.tab = tab;
            }
        }

        // This device, at the bottom.
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.add_space(14.0);
            let cfg = self.node.config.lock().unwrap();
            let port = self.node.listen_port.lock().unwrap().unwrap_or(cfg.port);
            let transport = match cfg.transport {
                Preference::Auto => "QUIC, TCP",
                Preference::Quic => "QUIC",
                Preference::Tcp => "TCP",
            };
            ui.horizontal(|ui| {
                ui.add_space(10.0);
                ui.label(faint(format!(":{port} · {transport}")));
            });
            ui.horizontal(|ui| {
                ui.add_space(10.0);
                ui.label(
                    RichText::new(short_id(self.node.id()))
                        .monospace()
                        .small()
                        .color(TEXT_FAINT),
                );
            });
            ui.horizontal(|ui| {
                ui.add_space(10.0);
                theme::status_dot(ui, OK);
                ui.label(
                    RichText::new(&cfg.name)
                        .font(theme::medium(13.0))
                        .color(TEXT),
                );
            });
        });
    }

    // ─────────────────────────────── devices ───────────────────────────────

    fn devices_tab(&mut self, ui: &mut Ui) {
        let node = self.node.clone();
        let cfg = node.config.lock().unwrap().clone();
        let disc = node.discovered.lock().unwrap().clone();

        header(ui, "Devices", |ui| {
            if ui
                .add(theme::primary_icon(ic::PAPER_PLANE_TILT, "Send Files…"))
                .clicked()
            {
                self.pick_and_send(None);
            }
        });

        for (label, _) in &self.pairing {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(dim(format!("Pairing with {label}")));
            });
        }

        theme::section(ui, "Paired", Some(cfg.peers.len()));
        if cfg.peers.is_empty() {
            ui.label(dim("None"));
        }
        let mut unpair: Option<String> = None;
        for p in &cfg.peers {
            let online = disc.get(&p.id);
            let (dot, place) = match (online, &p.manual_addr) {
                (Some(d), _) => (OK, d.addrs[0].to_string()),
                (None, Some(a)) => (WARN, a.clone()),
                (None, None) => (
                    TEXT_FAINT,
                    p.last_addrs
                        .first()
                        .map(|a| format!("last seen at {a}"))
                        .unwrap_or_else(|| "offline".into()),
                ),
            };
            theme::row(ui, 50.0, |ui| {
                theme::status_dot(ui, dot);
                theme::two_line(
                    ui,
                    RichText::new(&p.name).font(theme::medium(14.0)).color(TEXT),
                    faint(format!("{place} · {}", short_id(&p.id))),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.menu_button(theme::icon(ic::DOTS_THREE).color(TEXT_DIM), |ui| {
                        if ui.button("Set Address…").clicked() {
                            self.edit_addr =
                                Some((p.id.clone(), p.manual_addr.clone().unwrap_or_default()));
                            ui.close();
                        }
                        if ui.button(RichText::new("Unpair").color(DANGER)).clicked() {
                            unpair = Some(p.id.clone());
                            ui.close();
                        }
                    });
                    if ui.button("Browse").clicked() {
                        self.browse = Some(RemoteBrowser::new(&node, p.id.clone(), String::new()));
                        self.tab = Tab::Browse;
                    }
                    if ui.button("Chat").clicked() {
                        self.chat_peer = Some(p.id.clone());
                        self.tab = Tab::Chat;
                    }
                    if ui.button("Send…").clicked() {
                        self.pick_and_send(Some(Target::Device(p.id.clone())));
                    }
                });
            });
        }
        if let Some(id) = unpair
            && let Err(e) = node.unpair(&id)
        {
            self.toast(format!("{e:#}"), false);
        }

        let nearby: Vec<_> = disc.values().filter(|d| !cfg.is_paired(&d.id)).collect();
        theme::section(ui, "Nearby", Some(nearby.len()));
        if nearby.is_empty() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(dim("Searching"));
            });
        }
        for d in nearby {
            theme::row(ui, 50.0, |ui| {
                theme::status_dot(ui, TEXT_FAINT);
                theme::two_line(
                    ui,
                    RichText::new(&d.name).font(theme::medium(14.0)).color(TEXT),
                    faint(format!("{} · {}", d.addrs[0], short_id(&d.id))),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Pair").clicked() {
                        self.start_pair(Target::Device(d.id.clone()));
                    }
                    if ui.button("Send…").clicked() {
                        self.pick_and_send(Some(Target::Device(d.id.clone())));
                    }
                });
            });
        }

        theme::section(ui, "Other networks", None);
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.addr_input)
                    .hint_text("host or host:port")
                    .desired_width(260.0),
            )
            .on_hover_text("Devices not on this network: VPN peers, servers, the internet");
            let addr = self.addr_input.trim().to_string();
            let has = !addr.is_empty();
            if ui.add_enabled(has, egui::Button::new("Pair")).clicked() {
                self.start_pair(Target::Addr(addr.clone()));
            }
            if ui.add_enabled(has, egui::Button::new("Send…")).clicked() {
                self.pick_and_send(Some(Target::Addr(addr)));
            }
        });
    }

    // ─────────────────────────────── browse ───────────────────────────────

    fn browse_tab(&mut self, ui: &mut Ui) {
        let node = self.node.clone();
        let cfg = node.config.lock().unwrap().clone();
        if self.browse.is_none() {
            // Open the first paired device, preferring one that's online.
            let disc = node.discovered.lock().unwrap();
            let pick = cfg
                .peers
                .iter()
                .find(|p| disc.contains_key(&p.id))
                .or(cfg.peers.first())
                .map(|p| p.id.clone());
            drop(disc);
            if let Some(id) = pick {
                // Dev-only: FILESYNC_BROWSE_PATH opens a folder (UI snapshots).
                let path = if cfg!(debug_assertions) {
                    std::env::var("FILESYNC_BROWSE_PATH").unwrap_or_default()
                } else {
                    String::new()
                };
                self.browse = Some(RemoteBrowser::new(&node, id, path));
            }
        }
        let current = self.browse.as_ref().map(|b| b.peer_id.clone());
        let current_name = current
            .as_ref()
            .and_then(|id| cfg.peer(id))
            .map(|p| p.name.clone());

        header(ui, "Browse", |ui| {
            egui::ComboBox::from_id_salt("browse_device")
                .selected_text(
                    current_name
                        .clone()
                        .unwrap_or_else(|| "Select device".into()),
                )
                .width(180.0)
                .show_ui(ui, |ui| {
                    for p in &cfg.peers {
                        let sel = current.as_deref() == Some(&p.id);
                        if ui.selectable_label(sel, &p.name).clicked() && !sel {
                            self.browse =
                                Some(RemoteBrowser::new(&node, p.id.clone(), String::new()));
                        }
                    }
                });
        });
        if cfg.peers.is_empty() {
            ui.label(dim("No paired devices"));
            return;
        }
        let Some(b) = self.browse.as_mut() else {
            ui.label(dim("Select a device"));
            return;
        };
        b.breadcrumb(ui, &node, current_name.as_deref().unwrap_or("Device"));

        let selected: Vec<String> = b.selected.iter().cloned().collect();
        let selected_bytes = b.selected_bytes();
        let peer_id = b.peer_id.clone();
        let mut start: Option<PathBuf> = None;
        egui::Panel::bottom("browse_actions")
            .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(0, 10)))
            .show_separator_line(true)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let n = selected.len() as u64;
                    ui.label(dim(if n == 0 {
                        "Nothing selected".to_string()
                    } else if selected_bytes > 0 {
                        format!(
                            "{} selected · {}+",
                            plural(n, "item"),
                            human_bytes(selected_bytes)
                        )
                    } else {
                        format!("{} selected", plural(n, "item"))
                    }));
                    ui.add_space(12.0);
                    ui.checkbox(&mut self.browse_delete, "Mirror")
                        .on_hover_text(
                            "Delete local files that no longer exist on the remote \
                             (rsync --delete), within the downloaded folders",
                        );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let any = n > 0;
                        if ui
                            .add_enabled(any, theme::primary("Download"))
                            .on_hover_text(cfg.download_dir.display().to_string())
                            .clicked()
                        {
                            start = Some(cfg.download_dir.clone());
                        }
                        if ui
                            .add_enabled(any, egui::Button::new("Download To…"))
                            .clicked()
                            && let Some(dir) = rfd::FileDialog::new()
                                .set_directory(&cfg.download_dir)
                                .pick_folder()
                        {
                            start = Some(dir);
                        }
                    });
                });
            });
        b.table(ui, &node, false, true);
        if let Some(dest) = start {
            node.start_pull(peer_id, selected, dest, self.browse_delete);
            if let Some(b) = self.browse.as_mut() {
                b.selected.clear();
            }
            self.tab = Tab::Transfers;
        }
    }

    // ────────────────────────────── transfers ──────────────────────────────

    fn transfers_tab(&mut self, ui: &mut Ui) {
        let transfers: Vec<_> = self
            .node
            .transfers
            .lock()
            .unwrap()
            .iter()
            .rev()
            .cloned()
            .collect();
        header(ui, "Transfers", |ui| {
            if ui
                .add_enabled(
                    transfers.iter().any(|t| t.is_finished()),
                    egui::Button::new("Clear Finished"),
                )
                .clicked()
            {
                self.node
                    .transfers
                    .lock()
                    .unwrap()
                    .retain(|t| !t.is_finished());
            }
        });
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if transfers.is_empty() {
                    ui.add_space(6.0);
                    ui.label(dim("No transfers"));
                }
                for t in transfers {
                    let state = t.state();
                    let p = &t.progress;
                    let kind = t
                        .transport
                        .lock()
                        .unwrap()
                        .map(|k| format!(" · {k}"))
                        .unwrap_or_default();
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        let (glyph, verb) = match t.direction {
                            Direction::Outgoing => (ic::ARROW_UP_RIGHT, "to"),
                            Direction::Incoming => (ic::ARROW_DOWN_LEFT, "from"),
                        };
                        ui.label(theme::icon(glyph).size(15.0).color(TEXT_DIM));
                        ui.label(
                            RichText::new(&t.label)
                                .font(theme::medium(14.0))
                                .color(TEXT),
                        );
                        ui.label(dim(format!("{verb} {}", t.peer)));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if !t.is_finished()
                                && ui
                                    .add(theme::ghost_icon(ic::X))
                                    .on_hover_text("Cancel")
                                    .clicked()
                            {
                                p.cancelled.store(true, Relaxed);
                            }
                            let (text, color) = match &state {
                                TransferState::Waiting(_) => ("Waiting".to_string(), TEXT_DIM),
                                TransferState::Running => {
                                    (format!("{:.0}%", p.fraction() * 100.0), TEXT)
                                }
                                TransferState::Done(s) if s.files_failed > 0 => {
                                    (format!("{} failed", s.files_failed), WARN)
                                }
                                TransferState::Done(_) => ("Done".to_string(), OK),
                                TransferState::Failed(_) => ("Stopped".to_string(), DANGER),
                            };
                            ui.label(RichText::new(text).font(theme::medium(13.0)).color(color));
                        });
                    });
                    match &state {
                        TransferState::Waiting(msg) => {
                            theme::progress_bar(ui, 0.0, ACCENT);
                            ui.label(faint(msg));
                        }
                        TransferState::Running => {
                            theme::progress_bar(ui, p.fraction(), ACCENT);
                            let mut detail = format!(
                                "{} of {}",
                                human_bytes(p.done_bytes.load(Relaxed)),
                                human_bytes(p.total_bytes.load(Relaxed))
                            );
                            if let Some(r) = p.rate() {
                                detail += &format!(" · {}", human_rate(r));
                            }
                            if let Some(eta) = p.eta() {
                                detail += &format!(" · {} left", human_duration(eta));
                            }
                            detail += &format!(
                                " · {}/{} files{kind}",
                                p.done_files.load(Relaxed),
                                p.total_files.load(Relaxed)
                            );
                            ui.horizontal(|ui| {
                                ui.label(faint(detail));
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.add(
                                            Label::new(faint(p.current.lock().unwrap().clone()))
                                                .truncate(),
                                        );
                                    },
                                );
                            });
                        }
                        TransferState::Done(s) => {
                            theme::progress_bar(
                                ui,
                                1.0,
                                if s.files_failed > 0 { WARN } else { OK },
                            );
                            let mut detail = format!(
                                "{} of {} updated · {} transferred",
                                s.files_transferred,
                                plural(s.files_total, "file"),
                                human_bytes(s.bytes_sent)
                            );
                            if let Some(el) = p.elapsed() {
                                detail += &format!(" in {}", human_duration(el));
                            }
                            if let Some(avg) = p.average_rate()
                                && s.bytes_logical > 0
                            {
                                detail += &format!(" · avg {}", human_rate(avg));
                            }
                            if s.deleted > 0 {
                                detail += &format!(" · {} deleted", s.deleted);
                            }
                            detail += &kind;
                            ui.label(faint(detail));
                        }
                        TransferState::Failed(e) => {
                            theme::progress_bar(ui, p.fraction(), DANGER);
                            ui.label(RichText::new(e).small().color(DANGER));
                        }
                    }
                    ui.add_space(6.0);
                    ui.separator();
                }
                ui.add_space(6.0);
                egui::CollapsingHeader::new(RichText::new("Activity").color(TEXT_DIM)).show(
                    ui,
                    |ui| {
                        for line in self.node.log.lock().unwrap().iter().rev() {
                            ui.label(RichText::new(line).small().monospace().color(TEXT_DIM));
                        }
                    },
                );
            });
    }

    // ────────────────────────────── settings ──────────────────────────────

    fn settings_tab(&mut self, ui: &mut Ui) {
        let node = self.node.clone();
        header(ui, "Settings", |ui| {
            if ui.add(theme::primary("Save")).clicked() {
                match self.save_settings() {
                    Ok(()) => self.toast("Saved", true),
                    Err(e) => self.toast(format!("{e:#}"), false),
                }
            }
            if ui.button("Revert").clicked() {
                self.settings = SettingsDraft::from_node(&node);
            }
        });
        let mut integration_action: Option<bool> = None;
        let installed = self.integration_installed;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let field = |ui: &mut Ui, label: &str, add: &mut dyn FnMut(&mut Ui)| {
                    ui.horizontal(|ui| {
                        ui.allocate_ui_with_layout(
                            egui::vec2(150.0, 28.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.set_min_width(150.0);
                                ui.label(dim(label));
                            },
                        );
                        add(ui);
                    });
                };

                let s = &mut self.settings;
                theme::section(ui, "General", None);
                field(ui, "Device name", &mut |ui| {
                    ui.add(egui::TextEdit::singleline(&mut s.name).desired_width(260.0));
                });
                field(ui, "Download folder", &mut |ui| {
                    ui.add(egui::TextEdit::singleline(&mut s.download_dir).desired_width(320.0));
                    if ui.button("Choose…").clicked()
                        && let Some(d) = rfd::FileDialog::new().pick_folder()
                    {
                        s.download_dir = d.display().to_string();
                    }
                });
                field(ui, "Unpaired devices", &mut |ui| {
                    ui.checkbox(&mut s.accept_unpaired, "Allow offers (asks each time)");
                });
                field(ui, "Window", &mut |ui| {
                    ui.checkbox(&mut s.close_to_tray, "Keep running in the tray when closed");
                });

                theme::section(ui, "Network", None);
                field(ui, "Port", &mut |ui| {
                    ui.add(egui::TextEdit::singleline(&mut s.port).desired_width(70.0))
                        .on_hover_text("TCP and UDP. Applies after restart.");
                });
                field(ui, "Transport", &mut |ui| {
                    egui::ComboBox::from_id_salt("transport")
                        .selected_text(transport_label(s.transport))
                        .width(200.0)
                        .show_ui(ui, |ui| {
                            for p in [Preference::Auto, Preference::Quic, Preference::Tcp] {
                                ui.selectable_value(&mut s.transport, p, transport_label(p));
                            }
                        });
                });

                theme::section(ui, "Shared folders", Some(s.shares.len()));
                let mut remove = None;
                for (i, sh) in s.shares.iter_mut().enumerate() {
                    theme::row(ui, 36.0, |ui| {
                        ui.label(theme::icon(ic::FOLDER_SIMPLE).color(ACCENT));
                        ui.add(egui::TextEdit::singleline(&mut sh.name).desired_width(120.0));
                        ui.add(
                            Label::new(dim(sh.path.display().to_string()).monospace()).truncate(),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(theme::ghost_icon(ic::TRASH))
                                .on_hover_text("Remove")
                                .clicked()
                            {
                                remove = Some(i);
                            }
                            ui.checkbox(&mut sh.writable, "Writable");
                        });
                    });
                }
                if let Some(i) = remove {
                    s.shares.remove(i);
                }
                ui.add_space(4.0);
                if ui.button("Add Folder…").clicked()
                    && let Some(dir) = rfd::FileDialog::new().pick_folder()
                {
                    let base = dir
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "Share".into());
                    let mut name = base.clone();
                    let mut n = 2;
                    while s.shares.iter().any(|x| x.name == name) {
                        name = format!("{base} {n}");
                        n += 1;
                    }
                    s.shares.push(Share {
                        name,
                        path: dir,
                        writable: true,
                    });
                }

                theme::section(ui, "Integration", None);
                let label = if cfg!(target_os = "macos") {
                    "Finder Quick Action"
                } else if cfg!(windows) {
                    "Explorer menu"
                } else {
                    "File manager menu"
                };
                field(ui, label, &mut |ui| {
                    if installed {
                        ui.label(RichText::new("Installed").color(OK));
                        if ui.button("Remove").clicked() {
                            integration_action = Some(false);
                        }
                    } else if ui.button("Install").clicked() {
                        integration_action = Some(true);
                    }
                });

                theme::section(ui, "About", None);
                field(ui, "Device ID", &mut |ui| {
                    ui.label(RichText::new(node.id()).monospace().small().color(TEXT_DIM));
                });
                field(ui, "Configuration", &mut |ui| {
                    ui.label(
                        RichText::new(node.home.display().to_string())
                            .small()
                            .color(TEXT_DIM),
                    );
                });
                field(ui, "Version", &mut |ui| {
                    ui.label(dim(env!("CARGO_PKG_VERSION")));
                });
            });
        if let Some(install) = integration_action {
            let r = if install {
                integration::install()
            } else {
                integration::uninstall()
            };
            self.integration_installed = integration::is_installed();
            match r {
                Ok(m) => self.toast(m, true),
                Err(e) => self.toast(format!("{e:#}"), false),
            }
        }
    }

    fn save_settings(&mut self) -> anyhow::Result<()> {
        let s = &self.settings;
        let port: u16 = s
            .port
            .trim()
            .parse()
            .map_err(|_| anyhow::anyhow!("Invalid port"))?;
        if s.name.trim().is_empty() {
            anyhow::bail!("Device name can't be empty");
        }
        let mut names = HashSet::new();
        for sh in &s.shares {
            if sh.name.is_empty() || sh.name.contains('/') || !names.insert(sh.name.clone()) {
                anyhow::bail!("Share names must be unique and can't contain '/'");
            }
        }
        let old_name = {
            let mut c = self.node.config.lock().unwrap();
            let old = c.name.clone();
            c.name = s.name.trim().to_string();
            c.port = port;
            c.download_dir = PathBuf::from(s.download_dir.trim());
            c.accept_unpaired = s.accept_unpaired;
            c.close_to_tray = s.close_to_tray;
            c.transport = s.transport;
            c.shares = s.shares.clone();
            old
        };
        self.node.save_config()?;
        if old_name != s.name.trim() {
            discovery::readvertise(&self.node, &old_name);
        }
        Ok(())
    }

    // ─────────────────────────────── modals ───────────────────────────────

    fn send_modal(&mut self, ctx: &egui::Context) {
        let Some(mut d) = self.send.take() else {
            return;
        };
        let node = self.node.clone();
        let mut keep = true;
        let mut go = false;
        let cfg = node.config.lock().unwrap().clone();
        let disc = node.discovered.lock().unwrap().clone();

        let resp = egui::Modal::new(Id::unique("send_modal")).show(ctx, |ui| {
            ui.set_width(540.0);
            ui.label(
                RichText::new("Send")
                    .font(theme::semibold(17.0))
                    .color(TEXT),
            );

            // Items
            theme::section(ui, "Items", Some(d.paths.len()));
            let mut remove = None;
            egui::ScrollArea::vertical()
                .id_salt("send_items")
                .max_height(120.0)
                .show(ui, |ui| {
                    for (i, p) in d.paths.iter().enumerate() {
                        theme::row(ui, 28.0, |ui| {
                            let (glyph, color) = if p.is_dir() {
                                (ic::FOLDER_SIMPLE, ACCENT)
                            } else {
                                (ic::FILE, TEXT_FAINT)
                            };
                            ui.label(theme::icon(glyph).color(color));
                            ui.add(
                                Label::new(
                                    RichText::new(
                                        p.file_name().unwrap_or_default().to_string_lossy(),
                                    )
                                    .color(TEXT),
                                )
                                .truncate(),
                            )
                            .on_hover_text(p.display().to_string());
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.add(theme::ghost_icon(ic::X)).clicked() {
                                        remove = Some(i);
                                    }
                                },
                            );
                        });
                    }
                });
            if let Some(i) = remove {
                d.paths.remove(i);
            }
            ui.horizontal(|ui| {
                if ui.button("Add Files…").clicked()
                    && let Some(f) = rfd::FileDialog::new().pick_files()
                {
                    d.add(f);
                }
                if ui.button("Add Folders…").clicked()
                    && let Some(f) = rfd::FileDialog::new().pick_folders()
                {
                    d.add(f);
                }
            });

            // Recipient
            theme::section(ui, "To", None);
            let mut options: Vec<(Target, String, String, bool)> = Vec::new();
            for p in &cfg.peers {
                let online = disc.get(&p.id).map(|d| d.addrs[0].to_string());
                options.push((
                    Target::Device(p.id.clone()),
                    p.name.clone(),
                    online.unwrap_or_else(|| "offline".into()),
                    true,
                ));
            }
            for dv in disc.values().filter(|dv| !cfg.is_paired(&dv.id)) {
                options.push((
                    Target::Device(dv.id.clone()),
                    dv.name.clone(),
                    format!("{} · not paired", dv.addrs[0]),
                    false,
                ));
            }
            if let Some(t @ Target::Addr(a)) = &d.target
                && !options.iter().any(|o| &o.0 == t)
            {
                options.push((t.clone(), a.clone(), "address".into(), false));
            }
            egui::ScrollArea::vertical()
                .id_salt("send_targets")
                .max_height(160.0)
                .show(ui, |ui| {
                    if options.is_empty() {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(dim("Searching"));
                        });
                    }
                    for (t, name, sub, paired) in options {
                        let sel = d.target.as_ref() == Some(&t);
                        let online = match &t {
                            Target::Device(id) => disc.contains_key(id),
                            Target::Addr(_) => false,
                        };
                        let (_, r) = theme::row_ex(ui, 34.0, sel, true, |ui| {
                            theme::status_dot(ui, if online && paired { OK } else { TEXT_FAINT });
                            ui.label(RichText::new(&name).font(theme::medium(13.5)).color(TEXT));
                            ui.label(faint(sub));
                            if sel {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| ui.label(theme::icon(ic::CHECK).color(ACCENT)),
                                );
                            }
                        });
                        if r.clicked() && !sel {
                            d.target = Some(t);
                            d.dest = None;
                            d.browser = None;
                            d.delete = false;
                        }
                    }
                });
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut d.manual_addr)
                        .hint_text("host or host:port")
                        .desired_width(220.0),
                );
                if ui
                    .add_enabled(!d.manual_addr.trim().is_empty(), egui::Button::new("Use"))
                    .clicked()
                {
                    d.target = Some(Target::Addr(d.manual_addr.trim().to_string()));
                    d.dest = None;
                    d.browser = None;
                }
            });

            // Destination
            let paired_target = match &d.target {
                Some(Target::Device(id)) if cfg.is_paired(id) => Some(id.clone()),
                _ => None,
            };
            match (&d.target, &paired_target) {
                (None, _) => {}
                (Some(_), None) => {
                    theme::section(ui, "Destination", None);
                    ui.label(dim("Chosen by the recipient when they accept"));
                }
                (Some(_), Some(id)) => {
                    theme::section(ui, "Destination", None);
                    ui.horizontal(|ui| {
                        ui.label(theme::icon(ic::FOLDER_SIMPLE).color(ACCENT));
                        ui.label(
                            RichText::new(match &d.dest {
                                Some(p) => p.clone(),
                                None => "Downloads".to_string(),
                            })
                            .color(TEXT),
                        );
                        if d.dest.is_none() {
                            ui.label(faint("default"));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if d.browser.is_none() && ui.button("Choose…").clicked() {
                                d.browser =
                                    Some(RemoteBrowser::new(&node, id.clone(), String::new()));
                            }
                            if d.dest.is_some() && ui.add(theme::ghost("Reset")).clicked() {
                                d.dest = None;
                                d.delete = false;
                            }
                        });
                    });
                    let name = node.device_name(id).unwrap_or_default();
                    let mut close_browser = false;
                    if let Some(b) = d.browser.as_mut() {
                        egui::Frame::NONE
                            .fill(SURFACE)
                            .corner_radius(egui::CornerRadius::same(8))
                            .inner_margin(egui::Margin::same(8))
                            .show(ui, |ui| {
                                b.breadcrumb(ui, &node, &name);
                                ui.allocate_ui(egui::vec2(ui.available_width(), 170.0), |ui| {
                                    b.table(ui, &node, true, false);
                                });
                                ui.horizontal(|ui| {
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui
                                                .add_enabled(
                                                    !b.path.is_empty(),
                                                    theme::primary("Use This Folder"),
                                                )
                                                .clicked()
                                            {
                                                d.dest = Some(b.path.clone());
                                                close_browser = true;
                                            }
                                            if ui.button("Cancel").clicked() {
                                                close_browser = true;
                                            }
                                        },
                                    );
                                });
                            });
                    }
                    if close_browser {
                        d.browser = None;
                    }
                    if d.dest.is_some() {
                        ui.checkbox(&mut d.delete, "Mirror").on_hover_text(
                            "Delete files at the destination that aren't in the source \
                             (rsync --delete), within the folders being sent",
                        );
                    }
                }
            }

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let ready = d.target.is_some() && !d.paths.is_empty();
                    if ui.add_enabled(ready, theme::primary("Send")).clicked() {
                        go = true;
                    }
                    if ui.button("Cancel").clicked() {
                        keep = false;
                    }
                });
            });
        });
        if resp.should_close() && d.browser.is_none() {
            keep = false;
        }
        if go && let Some(target) = d.target.clone() {
            node.start_push(target, d.paths.clone(), d.dest.clone(), d.delete);
            self.tab = Tab::Transfers;
            keep = false;
        }
        if keep {
            self.send = Some(d);
        }
    }

    fn prompt_modal(&mut self, ctx: &egui::Context) {
        let Some(prompt) = self.node.prompts.lock().unwrap().first().cloned() else {
            return;
        };
        let mut answer: Option<Answer> = None;
        egui::Modal::new(Id::unique(("prompt", prompt.id))).show(ctx, |ui| {
            ui.set_width(420.0);
            match &prompt.kind {
                PromptKind::IncomingPair {
                    peer_name,
                    peer_id,
                    code,
                } => {
                    modal_title(ui, &format!("Pair with {peer_name}?"));
                    ui.label(faint(format!("Device ID {}", short_id(peer_id))));
                    code_block(ui, code);
                    ui.label(dim(format!("Confirm {peer_name} shows the same code.")));
                    modal_buttons(ui, "Decline", "Pair", &mut answer, Answer::Accept(None));
                }
                PromptKind::OutgoingPair {
                    peer_name,
                    peer_id,
                    code,
                } => {
                    modal_title(ui, &format!("Pairing with {peer_name}"));
                    ui.label(faint(format!("Device ID {}", short_id(peer_id))));
                    code_block(ui, code);
                    ui.label(dim(format!("Confirm {peer_name} shows the same code.")));
                    modal_buttons(
                        ui,
                        "Cancel",
                        "Codes Match",
                        &mut answer,
                        Answer::Accept(None),
                    );
                }
                PromptKind::IncomingOffer {
                    peer_name,
                    peer_id,
                    code,
                    items,
                    total_files,
                    total_bytes,
                    default_dest,
                } => {
                    let dest = self
                        .offer_dest
                        .entry(prompt.id)
                        .or_insert_with(|| default_dest.clone());
                    modal_title(ui, &format!("Incoming from {peer_name}"));
                    ui.label(faint(format!(
                        "Not paired · {} · code {code}",
                        short_id(peer_id)
                    )));
                    theme::section(ui, "Items", Some(items.len()));
                    egui::ScrollArea::vertical()
                        .max_height(120.0)
                        .show(ui, |ui| {
                            for it in items {
                                theme::row(ui, 26.0, |ui| {
                                    ui.label(theme::icon(ic::FILE).color(TEXT_FAINT));
                                    ui.add(Label::new(RichText::new(it).color(TEXT)).truncate());
                                });
                            }
                        });
                    ui.label(dim(format!(
                        "{} · {}",
                        plural(*total_files, "file"),
                        human_bytes(*total_bytes)
                    )));
                    theme::section(ui, "Save to", None);
                    ui.horizontal(|ui| {
                        ui.label(theme::icon(ic::FOLDER_SIMPLE).color(ACCENT));
                        // Leave room for the button: long paths truncate.
                        let w = (ui.available_width() - 100.0).max(60.0);
                        ui.allocate_ui(egui::vec2(w, 28.0), |ui| {
                            ui.set_min_width(w);
                            ui.add(
                                Label::new(RichText::new(dest.display().to_string()).color(TEXT))
                                    .truncate(),
                            )
                            .on_hover_text(dest.display().to_string());
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Change…").clicked()
                                && let Some(d) =
                                    rfd::FileDialog::new().set_directory(&*dest).pick_folder()
                            {
                                *dest = d;
                            }
                        });
                    });
                    let accept = Answer::Accept(Some(dest.clone()));
                    modal_buttons(ui, "Decline", "Accept", &mut answer, accept);
                }
            }
        });
        if let Some(a) = answer {
            self.offer_dest.remove(&prompt.id);
            self.node.answer(prompt.id, a);
        }
    }

    fn edit_addr_modal(&mut self, ctx: &egui::Context) {
        let Some((id, mut text)) = self.edit_addr.take() else {
            return;
        };
        let mut keep = true;
        let name = self.node.device_name(&id).unwrap_or_default();
        let resp = egui::Modal::new(Id::unique("edit_addr")).show(ctx, |ui| {
            ui.set_width(360.0);
            modal_title(ui, &format!("Address for {name}"));
            ui.label(faint("Used when the device isn't on the local network"));
            ui.add_space(6.0);
            ui.add(
                egui::TextEdit::singleline(&mut text)
                    .hint_text("host or host:port")
                    .desired_width(f32::INFINITY),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(theme::primary("Save")).clicked() {
                        if let Some(p) = self.node.config.lock().unwrap().peer_mut(&id) {
                            let t = text.trim();
                            p.manual_addr = (!t.is_empty()).then(|| t.to_string());
                        }
                        let _ = self.node.save_config();
                        keep = false;
                    }
                    if ui.button("Cancel").clicked() {
                        keep = false;
                    }
                });
            });
        });
        if resp.should_close() {
            keep = false;
        }
        if keep {
            self.edit_addr = Some((id, text));
        }
    }

    fn toasts_ui(&mut self, ctx: &egui::Context) {
        // Chat notifications stay up longer: they're actionable.
        self.toasts
            .retain(|t| t.at.elapsed() < Duration::from_secs(if t.chat.is_some() { 8 } else { 5 }));
        if self.toasts.is_empty() {
            return;
        }
        let mut clicked: Option<usize> = None;
        egui::Area::new(Id::unique("toasts"))
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-28.0, -32.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                for (i, t) in self.toasts.iter().enumerate() {
                    let frame = egui::Frame::NONE
                        .fill(theme::RAISED)
                        .stroke(egui::Stroke::new(1.0, BORDER))
                        .corner_radius(egui::CornerRadius::same(8))
                        .inner_margin(egui::Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_max_width(360.0);
                            ui.horizontal(|ui| {
                                if t.chat.is_some() {
                                    ui.label(theme::icon(ic::CHAT_CIRCLE).color(ACCENT));
                                } else {
                                    theme::status_dot(ui, if t.ok { OK } else { DANGER });
                                }
                                ui.add(
                                    Label::new(RichText::new(&t.text).color(TEXT))
                                        .wrap()
                                        .selectable(false),
                                );
                            });
                        });
                    if t.chat.is_some() {
                        let r = ui
                            .interact(
                                frame.response.rect,
                                Id::unique(("toast", i)),
                                Sense::click(),
                            )
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        if r.clicked() {
                            clicked = Some(i);
                        }
                    }
                    ui.add_space(6.0);
                }
            });
        if let Some(i) = clicked {
            let t = self.toasts.remove(i);
            if let Some(peer) = t.chat {
                self.open_chat(&peer);
            }
        }
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    fn drop_zone(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        if !dropped.is_empty() {
            match (&self.tab, self.chat_peer.clone()) {
                // In a conversation, dropped files become attachments.
                (Tab::Chat, Some(peer)) => self.attach(&peer, dropped),
                _ => self.open_send(dropped, None),
            }
        }
        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            let rect = ctx.content_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                Id::unique("dnd"),
            ));
            painter.rect_filled(rect, 0.0, Color32::from_black_alpha(190));
            painter.rect_stroke(
                rect.shrink(14.0),
                egui::CornerRadius::same(12),
                egui::Stroke::new(1.5, ACCENT),
                egui::StrokeKind::Inside,
            );
            let label = match (&self.tab, &self.chat_peer) {
                (Tab::Chat, Some(peer)) => format!(
                    "Drop to send to {}",
                    self.node.device_name(peer).unwrap_or_default()
                ),
                _ => "Drop to send".to_string(),
            };
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                label,
                theme::semibold(22.0),
                TEXT,
            );
        }
    }
}

// ───────────────────────────────── chat ─────────────────────────────────

impl App {
    fn attach(&mut self, peer: &str, paths: Vec<PathBuf>) {
        let skipped = self.node.chat_send_files(peer, paths);
        if skipped > 0 {
            self.toast(
                format!(
                    "{} skipped: folders can't be attached (use Send)",
                    plural(skipped as u64, "item")
                ),
                false,
            );
        }
    }

    fn send_composer(&mut self, peer: &str) {
        let text = self.composer.trim().to_string();
        if !text.is_empty() {
            self.node.chat_send_text(peer, text);
            self.composer.clear();
        }
    }

    fn chat_tab(&mut self, ui: &mut Ui) {
        let node = self.node.clone();
        let cfg = node.config.lock().unwrap().clone();
        let online: HashSet<String> = node.discovered.lock().unwrap().keys().cloned().collect();
        if cfg.peers.is_empty() {
            header(ui, "Chat", |_| {});
            ui.label(dim("Pair with a device to chat"));
            return;
        }
        if self.chat_peer.as_ref().is_none_or(|p| !cfg.is_paired(p)) {
            self.chat_peer = cfg.peers.first().map(|p| p.id.clone());
        }

        // Conversation list, most recent first.
        let mut convos: Vec<(String, String, Option<chat::Message>, usize)> = {
            let mut store = node.chat.lock().unwrap();
            cfg.peers
                .iter()
                .map(|p| {
                    let last = store.last(&p.id);
                    let unread = store.unread.get(&p.id).copied().unwrap_or(0);
                    (p.id.clone(), p.name.clone(), last, unread)
                })
                .collect()
        };
        convos.sort_by_key(|c| std::cmp::Reverse(c.2.as_ref().map(|m| m.ts).unwrap_or(0)));

        egui::Panel::left("chat_list")
            .exact_size(230.0)
            .resizable(false)
            .frame(egui::Frame::NONE.inner_margin(egui::Margin {
                left: 0,
                right: 12,
                top: 0,
                bottom: 0,
            }))
            .show_separator_line(true)
            .show(ui, |ui| {
                header(ui, "Chat", |_| {});
                egui::ScrollArea::vertical()
                    .id_salt("chat_list_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (id, name, last, unread) in &convos {
                            let selected = self.chat_peer.as_deref() == Some(id);
                            let (_, resp) = theme::row_ex(ui, 52.0, selected, false, |ui| {
                                theme::status_dot(
                                    ui,
                                    if online.contains(id) { OK } else { TEXT_FAINT },
                                );
                                let preview = last
                                    .as_ref()
                                    .map(|m| {
                                        let p = m.preview();
                                        if m.outgoing { format!("You: {p}") } else { p }
                                    })
                                    .unwrap_or_default();
                                let w = ui.available_width() - if *unread > 0 { 26.0 } else { 0.0 };
                                ui.allocate_ui(egui::vec2(w.max(40.0), 44.0), |ui| {
                                    ui.vertical(|ui| {
                                        ui.add_space(5.0);
                                        ui.spacing_mut().item_spacing.y = 1.0;
                                        ui.add(
                                            Label::new(
                                                RichText::new(name)
                                                    .font(theme::medium(13.5))
                                                    .color(TEXT),
                                            )
                                            .truncate(),
                                        );
                                        ui.add(Label::new(faint(preview)).truncate());
                                    });
                                });
                                if *unread > 0 {
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.label(
                                                RichText::new(unread.to_string())
                                                    .font(theme::medium(11.0))
                                                    .color(ACCENT),
                                            );
                                        },
                                    );
                                }
                            });
                            if resp.clicked() {
                                self.chat_peer = Some(id.clone());
                            }
                        }
                    });
            });

        let Some(peer) = self.chat_peer.clone() else {
            return;
        };
        let peer_name = cfg.peer(&peer).map(|p| p.name.clone()).unwrap_or_default();
        let is_online = online.contains(&peer);
        if ui.ctx().input(|i| i.viewport().focused.unwrap_or(true)) {
            node.chat.lock().unwrap().unread.remove(&peer);
        }

        // Header
        egui::Panel::top("chat_header")
            .frame(egui::Frame::NONE.inner_margin(egui::Margin {
                left: 16,
                right: 0,
                top: 0,
                bottom: 8,
            }))
            .show_separator_line(true)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.set_height(32.0);
                    theme::status_dot(ui, if is_online { OK } else { TEXT_FAINT });
                    ui.label(
                        RichText::new(&peer_name)
                            .font(theme::semibold(15.0))
                            .color(TEXT),
                    );
                    ui.label(faint(if is_online { "online" } else { "offline" }));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.menu_button(theme::icon(ic::DOTS_THREE).color(TEXT_DIM), |ui| {
                            if ui.button("Send Folder…").clicked() {
                                ui.close();
                                if let Some(dirs) = rfd::FileDialog::new().pick_folders() {
                                    self.open_send(dirs, Some(Target::Device(peer.clone())));
                                }
                            }
                            if ui
                                .button(RichText::new("Clear History").color(DANGER))
                                .clicked()
                            {
                                let _ = node.chat.lock().unwrap().clear(&peer);
                                ui.close();
                            }
                        });
                    });
                });
            });

        // Composer
        egui::Panel::bottom("chat_composer")
            .frame(egui::Frame::NONE.inner_margin(egui::Margin {
                left: 16,
                right: 0,
                top: 10,
                bottom: 0,
            }))
            .show_separator_line(true)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .add(theme::ghost_icon(ic::PAPERCLIP))
                        .on_hover_text("Attach files")
                        .clicked()
                        && let Some(files) = rfd::FileDialog::new().pick_files()
                    {
                        self.attach(&peer, files);
                    }
                    let id = Id::unique("chat_composer");
                    // Enter sends; Shift+Enter inserts a newline.
                    let enter = ui.memory(|m| m.has_focus(id))
                        && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
                    let w = ui.available_width() - 44.0;
                    ui.add(
                        egui::TextEdit::multiline(&mut self.composer)
                            .id(id)
                            .hint_text("Message")
                            .desired_rows(1)
                            .desired_width(w.max(80.0))
                            .return_key(Some(egui::KeyboardShortcut::new(
                                egui::Modifiers::SHIFT,
                                egui::Key::Enter,
                            ))),
                    );
                    let can = !self.composer.trim().is_empty();
                    let send = ui
                        .add_enabled(can, theme::primary_icon(ic::PAPER_PLANE_RIGHT, ""))
                        .on_hover_text("Send (Enter)")
                        .clicked();
                    if (enter || send) && can {
                        self.send_composer(&peer);
                        ui.memory_mut(|m| m.request_focus(id));
                    }
                });
            });

        // Messages
        let msgs = node.chat.lock().unwrap().messages(&peer).clone();
        let progress = node.chat_progress.lock().unwrap().clone();
        let mut retry: Option<String> = None;
        let mut delete: Option<String> = None;
        egui::Frame::NONE
            .inner_margin(egui::Margin {
                left: 16,
                right: 4,
                top: 8,
                bottom: 8,
            })
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt(("chat_msgs", &peer))
                    .stick_to_bottom(true)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if msgs.is_empty() {
                            ui.add_space(20.0);
                            ui.vertical_centered(|ui| ui.label(dim("No messages yet")));
                        }
                        let mut last_day: Option<chrono::NaiveDate> = None;
                        for m in &msgs {
                            let when = local_time(m.ts);
                            if let Some(t) = when
                                && last_day != Some(t.date_naive())
                            {
                                last_day = Some(t.date_naive());
                                ui.add_space(8.0);
                                ui.vertical_centered(|ui| ui.label(faint(day_label(t))));
                                ui.add_space(4.0);
                            }
                            let align = if m.outgoing {
                                egui::Align::Max
                            } else {
                                egui::Align::Min
                            };
                            ui.with_layout(egui::Layout::top_down(align), |ui| {
                                let max_w = (ui.available_width() * 0.72).max(200.0);
                                let resp =
                                    self.bubble(ui, m, max_w, progress.get(&m.id), &mut retry);
                                resp.context_menu(|ui| {
                                    if let chat::Body::Text(t) = &m.body
                                        && ui.button("Copy").clicked()
                                    {
                                        ui.ctx().copy_text(t.clone());
                                        ui.close();
                                    }
                                    if let Some(path) = &m.path {
                                        if ui.button("Open").clicked() {
                                            let _ = opener::open(path);
                                            ui.close();
                                        }
                                        if ui.button("Show in Folder").clicked() {
                                            let _ = opener::reveal(path);
                                            ui.close();
                                        }
                                    }
                                    if ui.button(RichText::new("Delete").color(DANGER)).clicked() {
                                        delete = Some(m.id.clone());
                                        ui.close();
                                    }
                                });
                            });
                            ui.add_space(6.0);
                        }
                    });
            });
        if let Some(id) = retry {
            node.chat_retry(&peer, &id);
        }
        if let Some(id) = delete {
            let _ = node.chat.lock().unwrap().delete(&peer, &id);
            self.thumbs.remove(&id);
        }
    }

    /// One message bubble. Returns its response (for the context menu).
    fn bubble(
        &mut self,
        ui: &mut Ui,
        m: &chat::Message,
        max_w: f32,
        progress: Option<&Arc<crate::sync::Progress>>,
        retry: &mut Option<String>,
    ) -> egui::Response {
        let fill = if m.outgoing {
            Color32::from_rgb(0x1f, 0x3a, 0x5f)
        } else {
            theme::RAISED
        };
        egui::Frame::NONE
            .fill(fill)
            .corner_radius(egui::CornerRadius::same(10))
            .inner_margin(egui::Margin::symmetric(10, 7))
            .show(ui, |ui| {
                ui.set_max_width(max_w);
                ui.spacing_mut().item_spacing.y = 4.0;
                match &m.body {
                    chat::Body::Text(text) => {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            for (is_link, part) in chat::split_links(text) {
                                if is_link {
                                    if ui.link(RichText::new(part).color(ACCENT)).clicked() {
                                        let _ = opener::open_browser(part);
                                    }
                                } else {
                                    ui.add(
                                        Label::new(RichText::new(part).color(TEXT))
                                            .wrap()
                                            .selectable(true),
                                    );
                                }
                            }
                        });
                    }
                    chat::Body::File { name, size, kind } => {
                        let path = m.path.clone().filter(|p| p.exists());
                        let shown_preview = match &path {
                            Some(p) if chat::FileKind::previewable(name) => {
                                self.preview(ui, &m.id, p)
                            }
                            _ => false,
                        };
                        if !shown_preview {
                            file_card(ui, name, *size, *kind, path.as_deref());
                        }
                    }
                }
                if let Some(p) = progress
                    && m.status == chat::Status::Sending
                {
                    theme::progress_bar(ui, p.fraction(), ACCENT);
                    let mut t = format!("{:.0}%", p.fraction() * 100.0);
                    if let Some(r) = p.rate() {
                        t += &format!(" · {}", human_rate(r));
                    }
                    ui.label(faint(t));
                }
                // Time and delivery status.
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let time = local_time(m.ts)
                        .map(|t| t.format("%H:%M").to_string())
                        .unwrap_or_default();
                    ui.label(faint(time));
                    if m.outgoing {
                        match &m.status {
                            chat::Status::Sending => {
                                ui.label(theme::icon(ic::CLOCK).color(TEXT_FAINT).small());
                            }
                            chat::Status::Sent => {
                                ui.label(theme::icon(ic::CHECK).color(TEXT_FAINT).small())
                                    .on_hover_text("Delivered");
                            }
                            chat::Status::Failed(e) => {
                                ui.label(RichText::new(e).small().color(DANGER));
                                if ui.link(RichText::new("Retry").small()).clicked() {
                                    *retry = Some(m.id.clone());
                                }
                            }
                            chat::Status::Received => {}
                        }
                    }
                });
            })
            .response
    }

    /// Draws an inline image preview, loading it in the background.
    /// Returns false if it can't be shown (caller falls back to a card).
    fn preview(&mut self, ui: &mut Ui, id: &str, path: &std::path::Path) -> bool {
        const MAX: f32 = 280.0;
        let entry = self.thumbs.entry(id.to_string()).or_insert_with(|| {
            let slot: Slot<Option<egui::ColorImage>> = Arc::new(Mutex::new(None));
            let (s, p, ctx) = (slot.clone(), path.to_path_buf(), ui.ctx().clone());
            std::thread::spawn(move || {
                let img = image::open(&p).ok().map(|img| {
                    // 2x for HiDPI displays.
                    let t = img
                        .thumbnail((MAX * 2.0) as u32, (MAX * 2.0) as u32)
                        .to_rgba8();
                    egui::ColorImage::from_rgba_unmultiplied(
                        [t.width() as usize, t.height() as usize],
                        t.as_raw(),
                    )
                });
                *s.lock().unwrap() = Some(img);
                ctx.request_repaint();
            });
            Thumb::Loading(slot)
        });
        if let Thumb::Loading(slot) = entry
            && let Some(result) = take(slot)
        {
            *entry = match result {
                Some(img) => Thumb::Ready(ui.ctx().load_texture(
                    format!("thumb-{id}"),
                    img,
                    egui::TextureOptions::LINEAR,
                )),
                None => Thumb::Failed,
            };
        }
        match entry {
            Thumb::Loading(_) => {
                let (rect, _) = ui.allocate_exact_size(egui::vec2(MAX, MAX * 0.6), Sense::hover());
                ui.put(rect, egui::Spinner::new());
                true
            }
            Thumb::Ready(tex) => {
                // The texture is decoded at up to 2x MAX for HiDPI: fit it
                // in MAX points, never upscaling small images.
                let size = tex.resolution_vec2();
                let shown = size * (MAX / size.x.max(size.y)).min(1.0);
                let r = ui
                    .add(
                        egui::Image::new(egui::load::SizedTexture::new(tex.id(), shown))
                            .corner_radius(egui::CornerRadius::same(6))
                            .sense(Sense::click()),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                if r.clicked() {
                    let _ = opener::open(path);
                }
                true
            }
            Thumb::Failed => false,
        }
    }
}

fn local_time(ms: i64) -> Option<chrono::DateTime<chrono::Local>> {
    use chrono::TimeZone;
    chrono::Local.timestamp_millis_opt(ms).single()
}

fn day_label(t: chrono::DateTime<chrono::Local>) -> String {
    let today = chrono::Local::now().date_naive();
    let d = t.date_naive();
    if d == today {
        "Today".into()
    } else if Some(d) == today.pred_opt() {
        "Yesterday".into()
    } else {
        t.format("%a, %b %-d, %Y").to_string()
    }
}

fn file_card(
    ui: &mut Ui,
    name: &str,
    size: u64,
    kind: chat::FileKind,
    path: Option<&std::path::Path>,
) {
    let glyph = match kind {
        chat::FileKind::Image => ic::IMAGE,
        chat::FileKind::Video => ic::FILM_STRIP,
        chat::FileKind::Audio => ic::MUSIC_NOTES,
        chat::FileKind::Document => ic::FILE_TEXT,
    };
    ui.horizontal(|ui| {
        ui.label(theme::icon(glyph).size(26.0).color(TEXT_DIM));
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.add(
                Label::new(RichText::new(name).font(theme::medium(13.5)).color(TEXT)).truncate(),
            );
            ui.label(faint(human_bytes(size)));
        });
    });
    match path {
        Some(p) => {
            ui.horizontal(|ui| {
                if ui.small_button("Open").clicked() {
                    let _ = opener::open(p);
                }
                if ui.small_button("Show in Folder").clicked() {
                    let _ = opener::reveal(p);
                }
            });
        }
        None => {
            ui.label(faint("File not available"));
        }
    }
}

fn transport_label(p: Preference) -> &'static str {
    match p {
        Preference::Auto => "QUIC, fall back to TCP",
        Preference::Quic => "QUIC only",
        Preference::Tcp => "TCP only",
    }
}

fn modal_title(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).font(theme::semibold(17.0)).color(TEXT));
}

fn code_block(ui: &mut Ui, code: &str) {
    ui.add_space(8.0);
    ui.vertical_centered(|ui| {
        ui.label(
            RichText::new(code)
                .font(egui::FontId::monospace(30.0))
                .color(TEXT),
        );
    });
    ui.add_space(8.0);
}

fn modal_buttons(ui: &mut Ui, no: &str, yes: &str, answer: &mut Option<Answer>, yes_val: Answer) {
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.add(theme::primary(yes)).clicked() {
                *answer = Some(yes_val);
            }
            if ui.button(no).clicked() {
                *answer = Some(Answer::Reject);
            }
        });
    });
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        #[cfg(debug_assertions)]
        if self.debug_close_at.is_some_and(|t| Instant::now() >= t) {
            self.debug_close_at = None;
            log::debug!("debug: requesting window close");
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        self.drain_events(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        egui::Panel::top("title_bar")
            .exact_size(window_chrome::BAR_HEIGHT)
            .frame(egui::Frame::NONE.fill(SURFACE))
            .show_separator_line(false)
            .show(ui, |ui| window_chrome::title_bar(ui, "FileSync"));

        egui::Panel::left("sidebar")
            .exact_size(200.0)
            .resizable(false)
            .frame(
                egui::Frame::NONE
                    .fill(SURFACE)
                    .inner_margin(egui::Margin::symmetric(8, 0)),
            )
            .show_separator_line(false)
            .show(ui, |ui| self.sidebar(ui));

        let frame = egui::Frame::NONE
            .fill(theme::BASE)
            .inner_margin(egui::Margin::symmetric(24, 18));
        egui::CentralPanel::default()
            .frame(frame)
            .show(ui, |ui| match self.tab {
                Tab::Devices => {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| self.devices_tab(ui));
                }
                Tab::Chat => self.chat_tab(ui),
                Tab::Browse => self.browse_tab(ui),
                Tab::Transfers => self.transfers_tab(ui),
                Tab::Settings => self.settings_tab(ui),
            });

        self.send_modal(&ctx);
        self.edit_addr_modal(&ctx);
        // Prompts last so they stack above the send dialog.
        self.prompt_modal(&ctx);
        self.toasts_ui(&ctx);
        self.drop_zone(&ctx);
        window_chrome::resize_edges(&ctx);

        #[cfg(debug_assertions)]
        if let Some(s) = self.snapshot.as_mut()
            && s.tick(&ctx)
        {
            self.force_quit = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn on_exit(&mut self) {
        discovery::shutdown(&self.node);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    struct Env {
        _home: tempfile::TempDir,
        _rt: tokio::runtime::Runtime,
        node: Arc<Node>,
    }

    fn env() -> Env {
        let home = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let node = Node::new(home.path().to_path_buf(), rt.handle().clone()).unwrap();
        Env {
            _home: home,
            _rt: rt,
            node,
        }
    }

    fn harness(node: Arc<Node>) -> Harness<'static, App> {
        let mut h = Harness::builder()
            .with_size(egui::vec2(960.0, 640.0))
            .build_eframe(move |cc| {
                theme::install(&cc.egui_ctx);
                App::new(node, None)
            });
        h.run_steps(2);
        h
    }

    /// Clicking a sidebar item's *text* must switch tabs (labels used to be
    /// selectable, which swallowed the click).
    #[test]
    fn sidebar_text_click_switches_tab() {
        let e = env();
        let mut h = harness(e.node.clone());
        assert!(h.state().tab == Tab::Devices);
        h.get_by_label("Chat").click();
        h.run_steps(2);
        assert!(
            h.state().tab == Tab::Chat,
            "clicking 'Chat' should open Chat"
        );
        h.get_by_label("Transfers").click();
        h.run_steps(2);
        assert!(h.state().tab == Tab::Transfers);
        h.get_by_label("Settings").click();
        h.run_steps(2);
        assert!(h.state().tab == Tab::Settings);
    }

    /// A chat notification is clickable and opens that conversation.
    #[test]
    fn chat_notification_click_opens_conversation() {
        let e = env();
        let peer = "ab".repeat(32);
        e.node
            .config
            .lock()
            .unwrap()
            .peers
            .push(crate::config::Peer {
                id: peer.clone(),
                name: "bravo".into(),
                manual_addr: None,
                last_addrs: vec![],
            });
        let mut h = harness(e.node.clone());
        h.state_mut().toasts.push(Toast {
            at: Instant::now(),
            text: "bravo: lunch?".into(),
            ok: true,
            chat: Some(peer.clone()),
        });
        h.run_steps(2);
        h.get_by_label("bravo: lunch?").click();
        h.run_steps(2);
        assert!(h.state().tab == Tab::Chat);
        assert_eq!(h.state().chat_peer.as_deref(), Some(peer.as_str()));
        assert!(
            h.state().toasts.is_empty(),
            "clicked notification is dismissed"
        );
    }
}
