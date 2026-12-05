//! The desktop window: devices (pair / send / browse), a remote file
//! browser for pulling, transfers with progress, and settings. Plus the
//! modal send dialog (opened by drag-and-drop onto the window, the tray,
//! a device's "Send…" button, or the OS context menu via IPC) and modal
//! prompts for pair requests and incoming offers.
//!
//! Look and window behaviour follow kicad-auto-importer: custom title bar,
//! dark theme with a blue accent, Phosphor icons, and close-to-tray.

use std::collections::{BTreeSet, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::{Color32, Id, RichText};
use egui_phosphor::regular as ic;

use crate::config::Share;
use crate::fsutil::human_bytes;
use crate::identity::short_id;
use crate::node::{Answer, Direction, Node, PromptKind, Target, TransferState, UiEvent};
use crate::protocol::DirEntry;
use crate::theme::{self, ACCENT, DANGER, OK, SIDEBAR_BG, TITLE_BAR_BG, WARN};
use crate::{discovery, icon, integration, tray, window_chrome};

pub fn run(node: Arc<Node>) -> eframe::Result<()> {
    #[cfg(all(unix, not(target_os = "macos")))]
    integration::spawn_desktop_registration();

    #[allow(unused_mut)]
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("FileSync")
        .with_inner_size([980.0, 680.0])
        .with_min_inner_size([720.0, 480.0])
        .with_decorations(false)
        .with_drag_and_drop(true)
        .with_icon(icon::app_icon());
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        viewport = viewport.with_app_id(integration::APP_ID);
    }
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Devices,
    Browse,
    Transfers,
    Settings,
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
            n.list(&id, &p).await.map_err(|e| format!("{e:#}"))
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

    fn breadcrumb(&mut self, ui: &mut egui::Ui, node: &Arc<Node>, device_name: &str) {
        let mut go: Option<String> = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if ui
                .add_enabled(!self.path.is_empty(), egui::Button::new(ic::ARROW_UP))
                .on_hover_text("Up one level")
                .clicked()
            {
                go = Some(match self.path.rsplit_once('/') {
                    Some((parent, _)) => parent.to_string(),
                    None => String::new(),
                });
            }
            if ui.link(format!("{} {device_name}", ic::DESKTOP)).clicked() {
                go = Some(String::new());
            }
            let mut acc = String::new();
            for part in self.path.split('/').filter(|p| !p.is_empty()) {
                ui.label(RichText::new(ic::CARET_RIGHT).weak());
                if !acc.is_empty() {
                    acc.push('/');
                }
                acc.push_str(part);
                if ui.link(part).clicked() {
                    go = Some(acc.clone());
                }
            }
            if ui
                .button(ic::ARROWS_CLOCKWISE)
                .on_hover_text("Refresh")
                .clicked()
            {
                go = Some(self.path.clone());
            }
        });
        if let Some(p) = go {
            self.cd(node, p);
        }
    }

    /// Draws the listing. `dirs_only` hides files (destination picking);
    /// `selectable` adds checkboxes (pulling).
    fn list(&mut self, ui: &mut egui::Ui, node: &Arc<Node>, dirs_only: bool, selectable: bool) {
        self.poll();
        let mut go: Option<String> = None;
        match &self.listing {
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Loading…");
                });
            }
            Some(Err(e)) => {
                ui.colored_label(DANGER, format!("{} {e}", ic::WARNING));
            }
            Some(Ok(entries)) => {
                let at_root = self.path.is_empty();
                let shown: Vec<DirEntry> = entries
                    .iter()
                    .filter(|e| e.is_dir || !dirs_only)
                    .cloned()
                    .collect();
                if shown.is_empty() {
                    ui.label(RichText::new("Empty folder").weak().italics());
                }
                egui::ScrollArea::vertical()
                    .id_salt(("remote_list", dirs_only))
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for e in shown {
                            let full = self.join(&e.name);
                            ui.horizontal(|ui| {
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
                                let glyph = if at_root {
                                    ic::HARD_DRIVES
                                } else if e.is_dir {
                                    ic::FOLDER
                                } else {
                                    ic::FILE
                                };
                                if e.is_dir {
                                    if ui
                                        .link(format!("{glyph}  {}", e.name))
                                        .on_hover_text("Open")
                                        .clicked()
                                    {
                                        go = Some(full.clone());
                                    }
                                } else {
                                    ui.label(format!("{glyph}  {}", e.name));
                                }
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if !e.is_dir {
                                            ui.label(RichText::new(human_bytes(e.size)).weak());
                                        }
                                    },
                                );
                            });
                        }
                    });
            }
        }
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
    /// Remote destination directory, for paired targets. `None` lets the
    /// receiver put it in its download folder.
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
            shares: c.shares.clone(),
        }
    }
}

// ──────────────────────────────── app ────────────────────────────────

struct Toast {
    at: Instant,
    text: String,
    ok: bool,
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
    /// Per-prompt chosen destination for incoming offers.
    offer_dest: std::collections::HashMap<u64, PathBuf>,
    seen_prompts: HashSet<u64>,
}

impl App {
    fn new(node: Arc<Node>, tray: Option<tray_icon::TrayIcon>) -> Self {
        App {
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
        }
    }

    fn toast(&mut self, text: impl Into<String>, ok: bool) {
        self.toasts.push(Toast {
            at: Instant::now(),
            text: text.into(),
            ok,
        });
    }

    fn show_and_focus(ctx: &egui::Context) {
        // Visible(true) undoes the X11/Windows/macOS hide; Minimized(false)
        // undoes the Wayland fallback (where Visible is a no-op).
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
                    if let Some(files) = rfd::FileDialog::new().pick_files() {
                        self.open_send(files, None);
                    }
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
                Err(e) => self.toast(format!("Pairing with {label} failed: {e:#}"), false),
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
        ctx.request_repaint_after(Duration::from_millis(if busy { 100 } else { 250 }));
    }

    // ─────────────────────────────── views ───────────────────────────────

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        ui.add_space(12.0);
        let active = self
            .node
            .transfers
            .lock()
            .unwrap()
            .iter()
            .filter(|t| !t.is_finished())
            .count();
        let items = [
            (Tab::Devices, ic::DEVICES, "Devices".to_string()),
            (Tab::Browse, ic::FOLDER_OPEN, "Browse".to_string()),
            (
                Tab::Transfers,
                ic::ARROWS_DOWN_UP,
                if active > 0 {
                    format!("Transfers ({active})")
                } else {
                    "Transfers".to_string()
                },
            ),
            (Tab::Settings, ic::GEAR_SIX, "Settings".to_string()),
        ];
        for (tab, glyph, label) in items {
            let selected = self.tab == tab;
            let text = RichText::new(format!("{glyph}   {label}")).size(15.0);
            let btn = egui::Button::new(if selected { text.color(ACCENT) } else { text })
                .fill(if selected {
                    Color32::from_white_alpha(10)
                } else {
                    Color32::TRANSPARENT
                })
                .stroke(egui::Stroke::NONE)
                .min_size(egui::vec2(ui.available_width(), 36.0));
            if ui.add(btn).clicked() {
                self.tab = tab;
            }
        }
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            ui.add_space(12.0);
            if ui
                .add(
                    theme::accent_button(format!("{}  Send files…", ic::PAPER_PLANE_TILT))
                        .min_size(egui::vec2(ui.available_width(), 36.0)),
                )
                .clicked()
                && let Some(files) = rfd::FileDialog::new().pick_files()
            {
                self.open_send(files, None);
            }
            ui.label(
                RichText::new("or drop files anywhere on this window")
                    .small()
                    .weak(),
            );
        });
    }

    fn devices_tab(&mut self, ui: &mut egui::Ui) {
        let node = self.node.clone();
        let cfg = node.config.lock().unwrap().clone();
        let disc = node.discovered.lock().unwrap().clone();
        let port = node.listen_port.lock().unwrap().unwrap_or(cfg.port);

        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(ic::DESKTOP_TOWER).size(28.0).color(ACCENT));
                ui.vertical(|ui| {
                    ui.label(RichText::new(&cfg.name).strong().size(17.0));
                    ui.label(
                        RichText::new(format!(
                            "This device · ID {} · port {port}",
                            short_id(node.id())
                        ))
                        .weak(),
                    );
                });
            });
        });
        ui.add_space(6.0);

        for (label, _) in &self.pairing {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!(
                    "Pairing with {label}… confirm the code on both devices"
                ));
            });
        }

        ui.heading("Paired devices");
        if cfg.peers.is_empty() {
            ui.label(
                RichText::new(
                    "No paired devices yet. Pair with a nearby device below, or connect by address.",
                )
                .weak(),
            );
        }
        let mut unpair: Option<String> = None;
        for p in &cfg.peers {
            let online = disc.get(&p.id);
            theme::card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(ic::LAPTOP).size(24.0));
                    ui.vertical(|ui| {
                        ui.label(RichText::new(&p.name).strong());
                        let (dot, status) = match (online, &p.manual_addr) {
                            (Some(d), _) => (OK, format!("Online · {}", d.addrs[0])),
                            (None, Some(a)) => (WARN, format!("Not on this network · {a}")),
                            (None, None) => (
                                Color32::from_gray(120),
                                match p.last_addrs.first() {
                                    Some(a) => format!("Not seen · last at {a}"),
                                    None => "Not seen".to_string(),
                                },
                            ),
                        };
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(ic::CIRCLE).color(dot).small());
                            ui.label(
                                RichText::new(format!("{status} · {}", short_id(&p.id)))
                                    .small()
                                    .weak(),
                            );
                        });
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.menu_button(ic::DOTS_THREE_VERTICAL, |ui| {
                            if ui.button(format!("{}  Set address…", ic::GLOBE)).clicked() {
                                self.edit_addr =
                                    Some((p.id.clone(), p.manual_addr.clone().unwrap_or_default()));
                            }
                            if ui
                                .button(
                                    RichText::new(format!("{}  Unpair", ic::LINK_BREAK))
                                        .color(DANGER),
                                )
                                .clicked()
                            {
                                unpair = Some(p.id.clone());
                            }
                        });
                        if ui.button(format!("{}  Browse", ic::FOLDER_OPEN)).clicked() {
                            self.browse =
                                Some(RemoteBrowser::new(&node, p.id.clone(), String::new()));
                            self.tab = Tab::Browse;
                        }
                        if ui
                            .add(theme::accent_button(format!(
                                "{}  Send…",
                                ic::PAPER_PLANE_TILT
                            )))
                            .clicked()
                        {
                            self.open_send(Vec::new(), Some(Target::Device(p.id.clone())));
                        }
                    });
                });
            });
        }
        if let Some(id) = unpair
            && let Err(e) = node.unpair(&id)
        {
            self.toast(format!("{e:#}"), false);
        }

        ui.add_space(8.0);
        ui.heading("Nearby");
        let nearby: Vec<_> = disc.values().filter(|d| !cfg.is_paired(&d.id)).collect();
        if nearby.is_empty() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    RichText::new("Looking for devices running FileSync on this network…").weak(),
                );
            });
        }
        for d in nearby {
            theme::card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(ic::DEVICES).size(24.0));
                    ui.vertical(|ui| {
                        ui.label(RichText::new(&d.name).strong());
                        ui.label(
                            RichText::new(format!(
                                "{} · {} · not paired",
                                d.addrs[0],
                                short_id(&d.id)
                            ))
                            .small()
                            .weak(),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(format!("{}  Pair", ic::LINK)).clicked() {
                            self.start_pair(Target::Device(d.id.clone()));
                        }
                        if ui
                            .button(format!("{}  Send…", ic::PAPER_PLANE_TILT))
                            .clicked()
                        {
                            self.open_send(Vec::new(), Some(Target::Device(d.id.clone())));
                        }
                    });
                });
            });
        }

        ui.add_space(8.0);
        ui.heading("Connect by address");
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(
                    "For devices on another network (VPN, remote server): host or IP, optionally :port.",
                )
                .weak(),
            );
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.addr_input)
                        .hint_text("e.g. 192.168.1.20 or nas.example.com:47821")
                        .desired_width(320.0),
                );
                let has = !self.addr_input.trim().is_empty();
                if ui
                    .add_enabled(has, egui::Button::new(format!("{}  Pair", ic::LINK)))
                    .clicked()
                {
                    self.start_pair(Target::Addr(self.addr_input.trim().to_string()));
                }
                if ui
                    .add_enabled(has, egui::Button::new(format!("{}  Send…", ic::PAPER_PLANE_TILT)))
                    .clicked()
                {
                    self.open_send(Vec::new(), Some(Target::Addr(self.addr_input.trim().to_string())));
                }
            });
        });
    }

    fn browse_tab(&mut self, ui: &mut egui::Ui) {
        let node = self.node.clone();
        let cfg = node.config.lock().unwrap().clone();
        if cfg.peers.is_empty() {
            ui.label("Pair with a device first to browse its shared folders.");
            return;
        }
        let current = self.browse.as_ref().map(|b| b.peer_id.clone());
        let current_name = current
            .as_ref()
            .and_then(|id| cfg.peer(id))
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "Choose a device".into());
        ui.horizontal(|ui| {
            ui.label("Device:");
            egui::ComboBox::from_id_salt("browse_device")
                .selected_text(&current_name)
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
        let Some(b) = self.browse.as_mut() else {
            ui.label(RichText::new("Pick a device to see the folders it shares.").weak());
            return;
        };
        ui.separator();
        b.breadcrumb(ui, &node, &current_name);
        ui.add_space(4.0);

        let selected: Vec<String> = b.selected.iter().cloned().collect();
        let peer_id = b.peer_id.clone();
        let mut start: Option<PathBuf> = None;
        egui::Panel::bottom("browse_actions")
            .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(0, 8)))
            .show_separator_line(true)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(format!("{} selected", selected.len()));
                    ui.checkbox(
                        &mut self.browse_delete,
                        "Mirror (delete local files not on remote)",
                    )
                    .on_hover_text("Like rsync --delete, scoped to the downloaded folders");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let any = !selected.is_empty();
                        if ui
                            .add_enabled(
                                any,
                                theme::accent_button(format!(
                                    "{}  Download to…",
                                    ic::DOWNLOAD_SIMPLE
                                )),
                            )
                            .clicked()
                            && let Some(dir) = rfd::FileDialog::new()
                                .set_directory(&cfg.download_dir)
                                .pick_folder()
                        {
                            start = Some(dir);
                        }
                        if ui
                            .add_enabled(
                                any,
                                egui::Button::new(format!("{}  To Downloads", ic::DOWNLOAD_SIMPLE)),
                            )
                            .on_hover_text(cfg.download_dir.display().to_string())
                            .clicked()
                        {
                            start = Some(cfg.download_dir.clone());
                        }
                    });
                });
            });
        b.list(ui, &node, false, true);
        if let Some(dest) = start {
            node.start_pull(peer_id, selected, dest, self.browse_delete);
            if let Some(b) = self.browse.as_mut() {
                b.selected.clear();
            }
            self.tab = Tab::Transfers;
        }
    }

    fn transfers_tab(&mut self, ui: &mut egui::Ui) {
        let transfers: Vec<_> = self
            .node
            .transfers
            .lock()
            .unwrap()
            .iter()
            .rev()
            .cloned()
            .collect();
        ui.horizontal(|ui| {
            ui.heading("Transfers");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button(format!("{}  Clear finished", ic::BROOM))
                    .clicked()
                {
                    self.node
                        .transfers
                        .lock()
                        .unwrap()
                        .retain(|t| !t.is_finished());
                }
            });
        });
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if transfers.is_empty() {
                    ui.label(
                        RichText::new("Nothing yet. Drop files on the window to send them.").weak(),
                    );
                }
                for t in transfers {
                    theme::card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let state = t.state();
                        ui.horizontal(|ui| {
                            let (glyph, verb) = match t.direction {
                                Direction::Outgoing => (ic::ARROW_UP_RIGHT, "to"),
                                Direction::Incoming => (ic::ARROW_DOWN_LEFT, "from"),
                            };
                            ui.label(RichText::new(glyph).size(20.0).color(ACCENT));
                            ui.vertical(|ui| {
                                ui.label(RichText::new(&t.label).strong());
                                ui.label(
                                    RichText::new(format!("{verb} {}", t.peer)).weak().small(),
                                );
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if !t.is_finished()
                                        && ui.button(format!("{}  Cancel", ic::X)).clicked()
                                    {
                                        t.progress.cancelled.store(true, Relaxed);
                                    }
                                },
                            );
                        });
                        let p = &t.progress;
                        match state {
                            TransferState::Waiting(msg) => {
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.label(msg);
                                });
                            }
                            TransferState::Running => {
                                ui.add(egui::ProgressBar::new(p.fraction()).show_percentage());
                                ui.label(
                                    RichText::new(format!(
                                        "{}/{} files · {} of {} · {}",
                                        p.done_files.load(Relaxed),
                                        p.total_files.load(Relaxed),
                                        human_bytes(p.done_bytes.load(Relaxed)),
                                        human_bytes(p.total_bytes.load(Relaxed)),
                                        p.current.lock().unwrap()
                                    ))
                                    .small()
                                    .weak(),
                                );
                            }
                            TransferState::Done(s) => {
                                let secs = t.started.elapsed().as_secs_f32();
                                let mut msg = format!(
                                    "{} Done · {} of {} files updated · {} transferred in {:.1}s",
                                    ic::CHECK_CIRCLE,
                                    s.files_transferred,
                                    s.files_total,
                                    human_bytes(s.bytes_sent),
                                    secs
                                );
                                if s.deleted > 0 {
                                    msg += &format!(" · {} deleted", s.deleted);
                                }
                                let color = if s.files_failed > 0 {
                                    msg += &format!(" · {} failed", s.files_failed);
                                    WARN
                                } else {
                                    OK
                                };
                                ui.colored_label(color, msg);
                            }
                            TransferState::Failed(e) => {
                                ui.colored_label(DANGER, format!("{} {e}", ic::WARNING_CIRCLE));
                            }
                        }
                    });
                }
                ui.add_space(10.0);
                egui::CollapsingHeader::new("Activity log").show(ui, |ui| {
                    for line in self.node.log.lock().unwrap().iter().rev() {
                        ui.label(RichText::new(line).small().monospace());
                    }
                });
            });
    }

    fn settings_tab(&mut self, ui: &mut egui::Ui) {
        let node = self.node.clone();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.heading("This device");
                egui::Grid::new("settings_grid")
                    .num_columns(2)
                    .spacing([16.0, 10.0])
                    .show(ui, |ui| {
                        ui.label("Device name");
                        ui.text_edit_singleline(&mut self.settings.name);
                        ui.end_row();
                        ui.label("Port");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.settings.port).desired_width(80.0),
                        )
                        .on_hover_text("Takes effect after restarting FileSync");
                        ui.end_row();
                        ui.label("Download folder");
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.settings.download_dir)
                                    .desired_width(320.0),
                            );
                            if ui.button(ic::FOLDER).clicked()
                                && let Some(d) = rfd::FileDialog::new().pick_folder()
                            {
                                self.settings.download_dir = d.display().to_string();
                            }
                        });
                        ui.end_row();
                    });
                ui.checkbox(
                    &mut self.settings.accept_unpaired,
                    "Allow unpaired devices to offer files (each offer asks you first)",
                );
                ui.checkbox(
                    &mut self.settings.close_to_tray,
                    "Keep running in the tray when the window is closed",
                );

                ui.add_space(10.0);
                ui.heading("Shared folders");
                ui.label(
                RichText::new(
                    "Paired devices can browse and pull from these, and push into writable ones.",
                )
                .weak(),
            );
                let mut remove = None;
                egui::Grid::new("shares_grid")
                    .num_columns(4)
                    .spacing([12.0, 8.0])
                    .show(ui, |ui| {
                        for (i, s) in self.settings.shares.iter_mut().enumerate() {
                            ui.add(egui::TextEdit::singleline(&mut s.name).desired_width(120.0));
                            ui.label(RichText::new(s.path.display().to_string()).monospace());
                            ui.checkbox(&mut s.writable, "Writable");
                            if ui.button(ic::TRASH).on_hover_text("Stop sharing").clicked() {
                                remove = Some(i);
                            }
                            ui.end_row();
                        }
                    });
                if let Some(i) = remove {
                    self.settings.shares.remove(i);
                }
                if ui.button(format!("{}  Add folder…", ic::PLUS)).clicked()
                    && let Some(dir) = rfd::FileDialog::new().pick_folder()
                {
                    let base = dir
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "Share".into());
                    let mut name = base.clone();
                    let mut n = 2;
                    while self.settings.shares.iter().any(|s| s.name == name) {
                        name = format!("{base} {n}");
                        n += 1;
                    }
                    self.settings.shares.push(Share {
                        name,
                        path: dir,
                        writable: true,
                    });
                }

                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(theme::accent_button(format!("{}  Save", ic::FLOPPY_DISK)))
                        .clicked()
                    {
                        match self.save_settings() {
                            Ok(()) => self.toast("Settings saved", true),
                            Err(e) => self.toast(format!("{e:#}"), false),
                        }
                    }
                    if ui.button("Revert").clicked() {
                        self.settings = SettingsDraft::from_node(&node);
                    }
                });

                ui.add_space(14.0);
                ui.heading("Context menu");
                ui.label(
                    RichText::new(format!(
                        "Adds \"{}\" to your file manager's right-click menu.",
                        integration::MENU_LABEL
                    ))
                    .weak(),
                );
                ui.horizontal(|ui| {
                    if self.integration_installed {
                        ui.colored_label(OK, format!("{} Installed", ic::CHECK));
                        if ui.button("Remove").clicked() {
                            let r = integration::uninstall();
                            self.integration_installed = integration::is_installed();
                            match r {
                                Ok(m) => self.toast(m, true),
                                Err(e) => self.toast(format!("{e:#}"), false),
                            }
                        }
                    } else if ui.button(format!("{}  Install", ic::PLUS)).clicked() {
                        let r = integration::install();
                        self.integration_installed = integration::is_installed();
                        match r {
                            Ok(m) => self.toast(m, true),
                            Err(e) => self.toast(format!("{e:#}"), false),
                        }
                    }
                });

                ui.add_space(14.0);
                ui.heading("Identity");
                ui.label(RichText::new(node.id()).monospace().small());
                ui.label(
                    RichText::new(format!("Config: {}", node.home.display()))
                        .weak()
                        .small(),
                );
            });
    }

    fn save_settings(&mut self) -> anyhow::Result<()> {
        let s = &self.settings;
        let port: u16 = s
            .port
            .trim()
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid port"))?;
        if s.name.trim().is_empty() {
            anyhow::bail!("device name can't be empty");
        }
        let mut names = HashSet::new();
        for sh in &s.shares {
            if sh.name.is_empty() || sh.name.contains('/') || !names.insert(sh.name.clone()) {
                anyhow::bail!("share names must be unique, non-empty and contain no '/'");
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
            ui.set_width(560.0);
            ui.heading(format!("{}  Send", ic::PAPER_PLANE_TILT));
            ui.add_space(4.0);

            // What
            theme::card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                let total = d.paths.len();
                ui.label(RichText::new(format!("{total} item{}", if total == 1 { "" } else { "s" })).strong());
                let mut remove = None;
                egui::ScrollArea::vertical()
                    .id_salt("send_items")
                    .max_height(110.0)
                    .show(ui, |ui| {
                        for (i, p) in d.paths.iter().enumerate() {
                            ui.horizontal(|ui| {
                                let glyph = if p.is_dir() { ic::FOLDER } else { ic::FILE };
                                ui.label(format!(
                                    "{glyph}  {}",
                                    p.file_name().unwrap_or_default().to_string_lossy()
                                ))
                                .on_hover_text(p.display().to_string());
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if ui.small_button(ic::X).clicked() {
                                        remove = Some(i);
                                    }
                                });
                            });
                        }
                    });
                if let Some(i) = remove {
                    d.paths.remove(i);
                }
                ui.horizontal(|ui| {
                    if ui.button(format!("{}  Add files…", ic::FILE_PLUS)).clicked()
                        && let Some(f) = rfd::FileDialog::new().pick_files()
                    {
                        d.add(f);
                    }
                    if ui.button(format!("{}  Add folder…", ic::FOLDER_PLUS)).clicked()
                        && let Some(f) = rfd::FileDialog::new().pick_folders()
                    {
                        d.add(f);
                    }
                });
            });

            // To whom
            ui.add_space(4.0);
            ui.label(RichText::new("To").strong());
            egui::ScrollArea::vertical()
                .id_salt("send_targets")
                .max_height(170.0)
                .show(ui, |ui| {
                    let mut options: Vec<(Target, String, String, bool)> = Vec::new();
                    for p in &cfg.peers {
                        let online = disc.contains_key(&p.id);
                        options.push((
                            Target::Device(p.id.clone()),
                            p.name.clone(),
                            if online { "paired · online".into() } else { "paired".into() },
                            true,
                        ));
                    }
                    for dv in disc.values().filter(|dv| !cfg.is_paired(&dv.id)) {
                        options.push((
                            Target::Device(dv.id.clone()),
                            dv.name.clone(),
                            "nearby · not paired".into(),
                            false,
                        ));
                    }
                    if let Some(t @ Target::Addr(a)) = &d.target
                        && !options.iter().any(|o| &o.0 == t)
                    {
                        options.push((t.clone(), a.clone(), "address".into(), false));
                    }
                    for (t, name, sub, paired) in options {
                        let sel = d.target.as_ref() == Some(&t);
                        let glyph = if paired { ic::LAPTOP } else { ic::DEVICES };
                        let text = format!("{glyph}  {name}    ");
                        let r = ui.horizontal(|ui| {
                            let r = ui.selectable_label(sel, text);
                            ui.label(RichText::new(sub).small().weak());
                            r
                        });
                        if r.inner.clicked() && !sel {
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
                        .hint_text("other device: host[:port]")
                        .desired_width(260.0),
                );
                if ui
                    .add_enabled(!d.manual_addr.trim().is_empty(), egui::Button::new("Use address"))
                    .clicked()
                {
                    d.target = Some(Target::Addr(d.manual_addr.trim().to_string()));
                    d.dest = None;
                    d.browser = None;
                }
            });

            // Where
            let paired_target = match &d.target {
                Some(Target::Device(id)) if cfg.is_paired(id) => Some(id.clone()),
                _ => None,
            };
            ui.add_space(4.0);
            match (&d.target, &paired_target) {
                (None, _) => {}
                (Some(_), None) => {
                    ui.label(
                        RichText::new(format!(
                            "{}  Not paired: the receiver will be asked to accept, and chooses where the files go.",
                            ic::INFO
                        ))
                        .weak(),
                    );
                }
                (Some(_), Some(id)) => {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Destination").strong());
                        ui.label(match &d.dest {
                            Some(p) => format!("{}  {p}", ic::FOLDER),
                            None => "Their download folder".to_string(),
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if d.dest.is_some() && ui.button("Use default").clicked() {
                                d.dest = None;
                                d.browser = None;
                                d.delete = false;
                            }
                            if d.browser.is_none() && ui.button(format!("{}  Choose…", ic::FOLDER_OPEN)).clicked() {
                                d.browser = Some(RemoteBrowser::new(&node, id.clone(), String::new()));
                            }
                        });
                    });
                    let name = node.device_name(id).unwrap_or_default();
                    let mut close_browser = false;
                    if let Some(b) = d.browser.as_mut() {
                        theme::card().show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            b.breadcrumb(ui, &node, &name);
                            ui.allocate_ui(egui::vec2(ui.available_width(), 160.0), |ui| {
                                b.list(ui, &node, true, false);
                            });
                            ui.horizontal(|ui| {
                                let can = !b.path.is_empty();
                                if ui
                                    .add_enabled(can, theme::accent_button(format!("{}  Send here", ic::CHECK)))
                                    .on_disabled_hover_text("Open one of the shared folders first")
                                    .clicked()
                                {
                                    d.dest = Some(b.path.clone());
                                    close_browser = true;
                                }
                                if ui.button("Close").clicked() {
                                    close_browser = true;
                                }
                            });
                        });
                    }
                    if close_browser {
                        d.browser = None;
                    }
                    if d.dest.is_some() {
                        ui.checkbox(&mut d.delete, "Mirror: delete files at the destination that aren't in the source")
                            .on_hover_text("rsync --delete, limited to the folders being sent");
                    }
                }
            }

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let ready = d.target.is_some() && !d.paths.is_empty();
                    if ui
                        .add_enabled(ready, theme::accent_button(format!("{}  Send", ic::PAPER_PLANE_TILT)))
                        .clicked()
                    {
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
            ui.set_width(460.0);
            let code_ui = |ui: &mut egui::Ui, code: &str| {
                ui.vertical_centered(|ui| {
                    ui.add_space(6.0);
                    ui.label(RichText::new(code).size(34.0).strong().monospace().color(ACCENT));
                    ui.add_space(6.0);
                });
            };
            match &prompt.kind {
                PromptKind::IncomingPair { peer_name, peer_id, code } => {
                    ui.heading(format!("{}  Pair with {peer_name}?", ic::LINK));
                    ui.label(format!(
                        "{peer_name} ({}) wants to pair. Paired devices can send you files without asking, \
                         and browse and copy from your shared folders.",
                        short_id(peer_id)
                    ));
                    ui.label("Check that the other device shows the same code:");
                    code_ui(ui, code);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.add(theme::accent_button("Codes match: Pair")).clicked() {
                                answer = Some(Answer::Accept(None));
                            }
                            if ui.button("Decline").clicked() {
                                answer = Some(Answer::Reject);
                            }
                        });
                    });
                }
                PromptKind::OutgoingPair { peer_name, peer_id, code } => {
                    ui.heading(format!("{}  Pairing with {peer_name}", ic::LINK));
                    ui.label(format!(
                        "Confirm that {peer_name} ({}) shows this code, and accept there too:",
                        short_id(peer_id)
                    ));
                    code_ui(ui, code);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.add(theme::accent_button("Codes match")).clicked() {
                                answer = Some(Answer::Accept(None));
                            }
                            if ui.button("Cancel").clicked() {
                                answer = Some(Answer::Reject);
                            }
                        });
                    });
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
                    ui.heading(format!("{}  {peer_name} wants to send you files", ic::DOWNLOAD_SIMPLE));
                    ui.label(
                        RichText::new(format!(
                            "Not a paired device · ID {} · code {code}",
                            short_id(peer_id)
                        ))
                        .weak(),
                    );
                    theme::card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        egui::ScrollArea::vertical().max_height(120.0).show(ui, |ui| {
                            for it in items {
                                ui.label(format!("{}  {it}", ic::FILE));
                            }
                        });
                        ui.label(
                            RichText::new(format!(
                                "{total_files} file{} · {}",
                                if *total_files == 1 { "" } else { "s" },
                                human_bytes(*total_bytes)
                            ))
                            .weak(),
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.label("Save to");
                        ui.label(RichText::new(dest.display().to_string()).monospace());
                        if ui.button(format!("{}  Change…", ic::FOLDER_OPEN)).clicked()
                            && let Some(d) = rfd::FileDialog::new().set_directory(&*dest).pick_folder()
                        {
                            *dest = d;
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.add(theme::accent_button("Accept")).clicked() {
                                answer = Some(Answer::Accept(Some(dest.clone())));
                            }
                            if ui.button("Decline").clicked() {
                                answer = Some(Answer::Reject);
                            }
                        });
                    });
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
            ui.set_width(380.0);
            ui.heading(format!("Address for {name}"));
            ui.label(
                RichText::new("Used when the device isn't visible on the local network.").weak(),
            );
            ui.add(egui::TextEdit::singleline(&mut text).hint_text("host[:port]"));
            ui.horizontal(|ui| {
                if ui.add(theme::accent_button("Save")).clicked() {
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
        if resp.should_close() {
            keep = false;
        }
        if keep {
            self.edit_addr = Some((id, text));
        }
    }

    fn toasts_ui(&mut self, ctx: &egui::Context) {
        self.toasts
            .retain(|t| t.at.elapsed() < Duration::from_secs(6));
        if self.toasts.is_empty() {
            return;
        }
        egui::Area::new(Id::unique("toasts"))
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-24.0, -28.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                for t in &self.toasts {
                    egui::Frame::NONE
                        .fill(theme::CARD_BG)
                        .stroke(egui::Stroke::new(1.0, if t.ok { OK } else { DANGER }))
                        .corner_radius(egui::CornerRadius::same(8))
                        .inner_margin(egui::Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_max_width(380.0);
                            ui.label(&t.text);
                        });
                    ui.add_space(6.0);
                }
            });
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
            self.open_send(dropped, None);
        }
        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        if hovering {
            let rect = ctx.content_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                Id::unique("dnd"),
            ));
            painter.rect_filled(rect, 0.0, Color32::from_black_alpha(170));
            painter.rect_stroke(
                rect.shrink(16.0),
                egui::CornerRadius::same(16),
                egui::Stroke::new(2.0, ACCENT),
                egui::StrokeKind::Inside,
            );
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                format!("{}\nDrop to send", ic::PAPER_PLANE_TILT),
                egui::FontId::proportional(28.0),
                Color32::WHITE,
            );
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_events(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        egui::Panel::top("title_bar")
            .exact_size(window_chrome::BAR_HEIGHT)
            .frame(egui::Frame::NONE.fill(TITLE_BAR_BG))
            .show_separator_line(false)
            .show(ui, |ui| window_chrome::title_bar(ui, "FileSync"));

        egui::Panel::left("sidebar")
            .exact_size(200.0)
            .resizable(false)
            .frame(
                egui::Frame::NONE
                    .fill(SIDEBAR_BG)
                    .inner_margin(egui::Margin::symmetric(10, 0)),
            )
            .show_separator_line(false)
            .show(ui, |ui| self.sidebar(ui));

        let frame =
            egui::Frame::central_panel(ui.style()).inner_margin(egui::Margin::symmetric(20, 16));
        egui::CentralPanel::default()
            .frame(frame)
            .show(ui, |ui| match self.tab {
                Tab::Devices => {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| self.devices_tab(ui));
                }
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
        window_chrome::resize_grip(&ctx, "main");
    }

    fn on_exit(&mut self) {
        discovery::shutdown(&self.node);
    }
}
