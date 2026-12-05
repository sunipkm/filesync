//! The running device: listener, outbound operations, pairing, prompts,
//! and transfer bookkeeping. Shared by the GUI, the headless daemon and
//! the one-shot CLI commands.
//!
//! Prompts (pair requests, incoming offers from unpaired devices, and the
//! local "do the codes match?" check) are kept in a list that whichever
//! front end is running answers: the GUI shows dialogs, the CLI asks on
//! stdin, and the daemon waits for `filesync accept <id>`.

use std::collections::{BTreeMap, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio_rustls::{TlsAcceptor, TlsConnector};

use crate::config::{Config, DEFAULT_PORT, Peer};
use crate::fsutil;
use crate::identity::{self, Identity};
use crate::protocol::{
    DirEntry, Msg, PROTOCOL_VERSION, PushOffer, Request, Summary, expect_msg, read_msg, write_msg,
};
use crate::sync::{self, Progress, ReceiveOptions};

const PROMPT_TIMEOUT: Duration = Duration::from_secs(120);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_LOG: usize = 200;

/// Where to connect: a known device (paired, or seen over mDNS) by ID, or
/// a raw `host[:port]`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Target {
    Device(String),
    Addr(String),
}

#[derive(Debug, Clone)]
pub struct Discovered {
    pub id: String,
    pub name: String,
    pub addrs: Vec<SocketAddr>,
    pub fullname: String,
}

#[derive(Debug, Clone)]
pub enum PromptKind {
    /// Another device wants to pair with us.
    IncomingPair {
        peer_name: String,
        peer_id: String,
        code: String,
    },
    /// We asked to pair: does the code match the other screen?
    OutgoingPair {
        peer_name: String,
        peer_id: String,
        code: String,
    },
    /// An unpaired device offers files; the user decides where they go.
    IncomingOffer {
        peer_name: String,
        peer_id: String,
        code: String,
        items: Vec<String>,
        total_files: u64,
        total_bytes: u64,
        default_dest: PathBuf,
    },
}

#[derive(Debug, Clone)]
pub enum Answer {
    /// Accept; for offers, optionally into a chosen folder.
    Accept(Option<PathBuf>),
    Reject,
}

pub struct Prompt {
    pub id: u64,
    pub kind: PromptKind,
    tx: Mutex<Option<oneshot::Sender<Answer>>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Outgoing,
    Incoming,
}

#[derive(Debug, Clone)]
pub enum TransferState {
    Waiting(String),
    Running,
    Done(Summary),
    Failed(String),
}

pub struct Transfer {
    pub direction: Direction,
    pub peer: String,
    pub label: String,
    pub progress: Arc<Progress>,
    pub state: Mutex<TransferState>,
    pub started: Instant,
}

impl Transfer {
    pub fn state(&self) -> TransferState {
        self.state.lock().unwrap().clone()
    }
    pub fn is_finished(&self) -> bool {
        matches!(
            self.state(),
            TransferState::Done(_) | TransferState::Failed(_)
        )
    }
    fn set(&self, s: TransferState) {
        *self.state.lock().unwrap() = s;
    }
}

/// Requests from outside the GUI's own event loop (second instance
/// launches, context-menu "Send with FileSync", tray menu).
#[derive(Debug, Clone)]
pub enum UiEvent {
    Show,
    Send(Vec<PathBuf>),
}

type Hook<T> = Mutex<Option<Arc<dyn Fn(T) + Send + Sync>>>;

pub struct Node {
    pub home: PathBuf,
    pub identity: Identity,
    pub config: Mutex<Config>,
    pub discovered: Mutex<BTreeMap<String, Discovered>>,
    pub transfers: Mutex<Vec<Arc<Transfer>>>,
    pub prompts: Mutex<Vec<Arc<Prompt>>>,
    pub log: Mutex<VecDeque<String>>,
    pub ui_events: Mutex<Vec<UiEvent>>,
    pub listen_port: Mutex<Option<u16>>,
    pub rt: tokio::runtime::Handle,
    pub mdns: Mutex<Option<mdns_sd::ServiceDaemon>>,
    notifier: Hook<()>,
    prompt_hook: Hook<Arc<Prompt>>,
    server_tls: Arc<rustls::ServerConfig>,
    client_tls: Arc<rustls::ClientConfig>,
    next_id: AtomicU64,
}

impl Node {
    pub fn new(home: PathBuf, rt: tokio::runtime::Handle) -> Result<Arc<Node>> {
        let identity = Identity::load_or_create(&home)?;
        let config = Config::load(&home)?;
        Ok(Arc::new(Node {
            server_tls: identity.server_config()?,
            client_tls: identity.client_config()?,
            home,
            identity,
            config: Mutex::new(config),
            discovered: Default::default(),
            transfers: Default::default(),
            prompts: Default::default(),
            log: Default::default(),
            ui_events: Default::default(),
            listen_port: Default::default(),
            rt,
            mdns: Default::default(),
            notifier: Default::default(),
            prompt_hook: Default::default(),
            next_id: AtomicU64::new(1),
        }))
    }

    pub fn id(&self) -> &str {
        &self.identity.id
    }

    pub fn name(&self) -> String {
        self.config.lock().unwrap().name.clone()
    }

    pub fn set_notifier(&self, f: impl Fn(()) + Send + Sync + 'static) {
        *self.notifier.lock().unwrap() = Some(Arc::new(f));
    }

    pub fn set_prompt_hook(&self, f: impl Fn(Arc<Prompt>) + Send + Sync + 'static) {
        *self.prompt_hook.lock().unwrap() = Some(Arc::new(f));
    }

    pub fn notify(&self) {
        let f = self.notifier.lock().unwrap().clone();
        if let Some(f) = f {
            f(());
        }
    }

    pub fn log(&self, msg: impl Into<String>) {
        let msg = msg.into();
        log::info!("{msg}");
        let mut log = self.log.lock().unwrap();
        log.push_back(msg);
        while log.len() > MAX_LOG {
            log.pop_front();
        }
        drop(log);
        self.notify();
    }

    pub fn push_ui_event(&self, ev: UiEvent) {
        self.ui_events.lock().unwrap().push(ev);
        self.notify();
    }

    /// Re-reads config.toml after another process (a CLI command) changed it.
    pub fn reload_config(&self) -> Result<()> {
        let cfg = Config::load(&self.home)?;
        *self.config.lock().unwrap() = cfg;
        self.notify();
        Ok(())
    }

    pub fn save_config(&self) -> Result<()> {
        self.config.lock().unwrap().save(&self.home)
    }

    fn next_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// A display name for a device ID: paired name, else mDNS name.
    pub fn device_name(&self, id: &str) -> Option<String> {
        if let Some(p) = self.config.lock().unwrap().peer(id) {
            return Some(p.name.clone());
        }
        self.discovered
            .lock()
            .unwrap()
            .get(id)
            .map(|d| d.name.clone())
    }

    pub fn target_label(&self, t: &Target) -> String {
        match t {
            Target::Device(id) => self
                .device_name(id)
                .unwrap_or_else(|| identity::short_id(id)),
            Target::Addr(a) => a.clone(),
        }
    }

    pub fn unpair(&self, id: &str) -> Result<()> {
        let name = {
            let mut cfg = self.config.lock().unwrap();
            let name = cfg.peer(id).map(|p| p.name.clone());
            cfg.peers.retain(|p| p.id != id);
            name
        };
        self.save_config()?;
        self.log(format!(
            "Unpaired {}",
            name.unwrap_or_else(|| identity::short_id(id))
        ));
        Ok(())
    }

    // ───────────────────────────── prompts ─────────────────────────────

    /// Asks the user (via whichever front end is running) and waits for
    /// the answer, rejecting after [`PROMPT_TIMEOUT`].
    pub async fn ask(&self, kind: PromptKind) -> Answer {
        let (tx, rx) = oneshot::channel();
        let prompt = Arc::new(Prompt {
            id: self.next_id(),
            kind,
            tx: Mutex::new(Some(tx)),
        });
        self.prompts.lock().unwrap().push(prompt.clone());
        struct Remove<'a>(&'a Node, u64);
        impl Drop for Remove<'_> {
            fn drop(&mut self) {
                self.0.prompts.lock().unwrap().retain(|p| p.id != self.1);
                self.0.notify();
            }
        }
        let _guard = Remove(self, prompt.id);
        self.notify();
        let hook = self.prompt_hook.lock().unwrap().clone();
        if let Some(hook) = hook {
            hook(prompt);
        }
        match tokio::time::timeout(PROMPT_TIMEOUT, rx).await {
            Ok(Ok(a)) => a,
            _ => Answer::Reject,
        }
    }

    pub fn answer(&self, prompt_id: u64, answer: Answer) -> bool {
        let prompt = self
            .prompts
            .lock()
            .unwrap()
            .iter()
            .find(|p| p.id == prompt_id)
            .cloned();
        match prompt.and_then(|p| p.tx.lock().unwrap().take()) {
            Some(tx) => tx.send(answer).is_ok(),
            None => false,
        }
    }

    // ───────────────────────────── server ─────────────────────────────

    /// Binds the listener (falling back to an OS-assigned port if the
    /// configured one is taken) and serves forever on the runtime.
    pub async fn start_server(self: &Arc<Self>) -> Result<u16> {
        let port = self.config.lock().unwrap().port;
        let listener = match TcpListener::bind(("0.0.0.0", port)).await {
            Ok(l) => l,
            Err(e) => {
                log::warn!("port {port} unavailable ({e}); using an ephemeral port");
                TcpListener::bind(("0.0.0.0", 0)).await?
            }
        };
        let port = listener.local_addr()?.port();
        *self.listen_port.lock().unwrap() = Some(port);
        let acceptor = TlsAcceptor::from(self.server_tls.clone());
        let node = self.clone();
        self.rt.spawn(async move {
            loop {
                let (tcp, addr) = match listener.accept().await {
                    Ok(c) => c,
                    Err(e) => {
                        log::warn!("accept: {e}");
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        continue;
                    }
                };
                let node = node.clone();
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    if let Err(e) = node.handle_conn(acceptor, tcp, addr).await {
                        log::debug!("connection from {addr}: {e:#}");
                    }
                });
            }
        });
        Ok(port)
    }

    async fn handle_conn(
        self: Arc<Self>,
        acceptor: TlsAcceptor,
        tcp: TcpStream,
        addr: SocketAddr,
    ) -> Result<()> {
        let _ = tcp.set_nodelay(true);
        let mut tls = tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(tcp)).await??;
        let peer_id = {
            let (_, conn) = tls.get_ref();
            let cert = conn
                .peer_certificates()
                .and_then(|c| c.first())
                .ok_or_else(|| anyhow!("peer presented no certificate"))?;
            identity::fingerprint(cert)
        };
        let req = match tokio::time::timeout(Duration::from_secs(30), read_msg(&mut tls)).await?? {
            Msg::Request(r) => r,
            other => bail!("expected a request, got {other:?}"),
        };
        let paired = self.config.lock().unwrap().is_paired(&peer_id);

        match req {
            Request::Hello { .. } => {
                let name = self.name();
                write_msg(
                    &mut tls,
                    &Msg::Hello {
                        name,
                        version: PROTOCOL_VERSION,
                    },
                )
                .await?;
            }
            Request::Pair { name, port } => {
                self.serve_pair(tls, peer_id, name, SocketAddr::new(addr.ip(), port))
                    .await?
            }
            Request::List { path } => {
                if !paired {
                    return reject(&mut tls, "not paired").await;
                }
                let listing = {
                    let cfg = self.config.lock().unwrap().clone();
                    if path.trim_matches('/').is_empty() {
                        Ok(fsutil::list_shares(&cfg))
                    } else {
                        fsutil::resolve_share_path(&cfg, &path, false)
                            .and_then(|p| fsutil::list_dir(&p))
                    }
                };
                match listing {
                    Ok(l) => write_msg(&mut tls, &Msg::Listing(l)).await?,
                    Err(e) => write_msg(&mut tls, &Msg::Error(format!("{e:#}"))).await?,
                }
            }
            Request::Pull { paths, delete: _ } => {
                if !paired {
                    return reject(&mut tls, "not paired").await;
                }
                let cfg = self.config.lock().unwrap().clone();
                let resolved: Result<Vec<PathBuf>> = paths
                    .iter()
                    .map(|p| {
                        if p.trim_matches('/').is_empty() {
                            bail!("pick something inside a share");
                        }
                        fsutil::resolve_share_path(&cfg, p, false)
                    })
                    .collect();
                let manifest = match resolved {
                    Ok(r) => {
                        tokio::task::spawn_blocking(move || fsutil::build_manifest(&r)).await?
                    }
                    Err(e) => Err(e),
                };
                let manifest = match manifest {
                    Ok(m) => m,
                    Err(e) => {
                        write_msg(&mut tls, &Msg::Error(format!("{e:#}"))).await?;
                        return Ok(());
                    }
                };
                write_msg(&mut tls, &Msg::Accepted).await?;
                let peer = self.device_name(&peer_id).unwrap_or_default();
                let t = self.new_transfer(Direction::Outgoing, &peer, label(&manifest.roots));
                t.set(TransferState::Running);
                let res =
                    cancellable(&t.progress, sync::send(tls, manifest, t.progress.clone())).await;
                self.finish(&t, res);
            }
            Request::Push(offer) => self.serve_push(tls, peer_id, paired, offer).await?,
        }
        Ok(())
    }

    async fn serve_pair(
        self: &Arc<Self>,
        mut tls: tokio_rustls::server::TlsStream<TcpStream>,
        peer_id: String,
        peer_name: String,
        addr: SocketAddr,
    ) -> Result<()> {
        if peer_id == self.id() {
            return reject(&mut tls, "can't pair a device with itself").await;
        }
        let code = identity::pairing_code(self.id(), &peer_id);
        let answer = self
            .ask_unless_hangup(
                &mut tls,
                PromptKind::IncomingPair {
                    peer_name: peer_name.clone(),
                    peer_id: peer_id.clone(),
                    code,
                },
            )
            .await;
        if !matches!(answer, Answer::Accept(_)) {
            write_msg(
                &mut tls,
                &Msg::PairAnswer {
                    accepted: false,
                    name: self.name(),
                },
            )
            .await?;
            return Ok(());
        }
        write_msg(
            &mut tls,
            &Msg::PairAnswer {
                accepted: true,
                name: self.name(),
            },
        )
        .await?;
        // The initiator's user has to confirm the code too before either
        // side stores anything.
        match tokio::time::timeout(PROMPT_TIMEOUT, read_msg(&mut tls)).await {
            Ok(Ok(Msg::PairConfirm)) => {}
            _ => {
                self.log(format!(
                    "Pairing with {peer_name} was cancelled on their side"
                ));
                return Ok(());
            }
        }
        self.add_peer(&peer_id, &peer_name, Some(addr));
        write_msg(&mut tls, &Msg::Accepted).await?;
        self.log(format!("Paired with {peer_name}"));
        Ok(())
    }

    async fn serve_push(
        self: &Arc<Self>,
        mut tls: tokio_rustls::server::TlsStream<TcpStream>,
        peer_id: String,
        paired: bool,
        offer: PushOffer,
    ) -> Result<()> {
        let cfg = self.config.lock().unwrap().clone();
        let peer_name = if paired {
            self.device_name(&peer_id)
                .unwrap_or(offer.sender_name.clone())
        } else {
            offer.sender_name.clone()
        };
        let (dest, rename_roots) = if paired {
            match &offer.dest {
                Some(d) => match fsutil::resolve_share_path(&cfg, d, true) {
                    Ok(p) => (p, false),
                    Err(e) => return reject(&mut tls, &format!("{e:#}")).await,
                },
                None => (cfg.download_dir.clone(), true),
            }
        } else {
            if !cfg.accept_unpaired {
                return reject(
                    &mut tls,
                    "this device doesn't accept files from unpaired devices",
                )
                .await;
            }
            write_msg(&mut tls, &Msg::AwaitingApproval).await?;
            let answer = self
                .ask_unless_hangup(
                    &mut tls,
                    PromptKind::IncomingOffer {
                        peer_name: peer_name.clone(),
                        peer_id: peer_id.clone(),
                        code: identity::pairing_code(self.id(), &peer_id),
                        items: offer.items.clone(),
                        total_files: offer.total_files,
                        total_bytes: offer.total_bytes,
                        default_dest: cfg.download_dir.clone(),
                    },
                )
                .await;
            match answer {
                Answer::Accept(Some(dir)) => (dir, true),
                Answer::Accept(None) => (cfg.download_dir.clone(), true),
                Answer::Reject => return reject(&mut tls, "declined").await,
            }
        };
        // An unpaired sender never gets to delete anything.
        let delete = paired && offer.delete && !rename_roots;
        write_msg(&mut tls, &Msg::Accepted).await?;
        let t = self.new_transfer(Direction::Incoming, &peer_name, label(&offer.items));
        t.set(TransferState::Running);
        self.log(format!(
            "Receiving {} from {peer_name} into {}",
            t.label,
            dest.display()
        ));
        let res = cancellable(
            &t.progress,
            sync::receive(
                tls,
                ReceiveOptions {
                    dest,
                    delete,
                    rename_existing_roots: rename_roots,
                },
                t.progress.clone(),
            ),
        )
        .await;
        self.finish(&t, res);
        Ok(())
    }

    /// Prompts the user, but gives up as soon as the remote side hangs up
    /// (the client sends nothing while waiting, so any read completing
    /// means the connection closed).
    async fn ask_unless_hangup<S: tokio::io::AsyncRead + Unpin>(
        &self,
        stream: &mut S,
        kind: PromptKind,
    ) -> Answer {
        let mut probe = [0u8; 1];
        tokio::select! {
            a = self.ask(kind) => a,
            _ = stream.read(&mut probe) => Answer::Reject,
        }
    }

    fn add_peer(&self, id: &str, name: &str, addr: Option<SocketAddr>) {
        {
            let mut cfg = self.config.lock().unwrap();
            match cfg.peer_mut(id) {
                Some(p) => p.name = name.to_string(),
                None => cfg.peers.push(Peer {
                    id: id.to_string(),
                    name: name.to_string(),
                    manual_addr: None,
                    last_addrs: addr.into_iter().collect(),
                }),
            }
        }
        if let Err(e) = self.save_config() {
            self.log(format!("Couldn't save config: {e:#}"));
        }
    }

    // ───────────────────────────── client ─────────────────────────────

    async fn candidates(&self, target: &Target) -> Result<Vec<SocketAddr>> {
        let mut out: Vec<SocketAddr> = Vec::new();
        let mut manual: Vec<String> = Vec::new();
        match target {
            Target::Device(id) => {
                if let Some(d) = self.discovered.lock().unwrap().get(id) {
                    out.extend(d.addrs.iter().copied());
                }
                if let Some(p) = self.config.lock().unwrap().peer(id) {
                    manual.extend(p.manual_addr.clone());
                    out.extend(p.last_addrs.iter().copied());
                }
            }
            Target::Addr(a) => manual.push(a.clone()),
        }
        for m in manual {
            match resolve_addr(&m).await {
                Ok(addrs) => out.extend(addrs),
                Err(e) => log::warn!("{m}: {e:#}"),
            }
        }
        // IPv4 first: link-local IPv6 from mDNS often lacks a usable scope.
        out.sort_by_key(|a| a.is_ipv6());
        out.dedup();
        if out.is_empty() {
            bail!(
                "{} isn't reachable: not seen on the local network and no address known",
                self.target_label(target)
            );
        }
        Ok(out)
    }

    /// Connects and authenticates. For a `Target::Device` the peer must
    /// present exactly that certificate fingerprint.
    pub async fn connect(
        &self,
        target: &Target,
    ) -> Result<(tokio_rustls::client::TlsStream<TcpStream>, String)> {
        let connector = TlsConnector::from(self.client_tls.clone());
        let mut last_err = anyhow!("no addresses");
        for addr in self.candidates(target).await? {
            let attempt = async {
                let tcp = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(addr))
                    .await
                    .map_err(|_| anyhow!("timed out"))??;
                let _ = tcp.set_nodelay(true);
                let tls = tokio::time::timeout(
                    HANDSHAKE_TIMEOUT,
                    connector.connect(identity::server_name(), tcp),
                )
                .await
                .map_err(|_| anyhow!("TLS handshake timed out"))??;
                let id = {
                    let (_, conn) = tls.get_ref();
                    let cert = conn
                        .peer_certificates()
                        .and_then(|c| c.first())
                        .ok_or_else(|| anyhow!("no certificate"))?;
                    identity::fingerprint(cert)
                };
                anyhow::Ok((tls, id))
            };
            match attempt.await {
                Ok((tls, id)) => {
                    if let Target::Device(want) = target
                        && *want != id
                    {
                        bail!(
                            "{addr} answered with a different identity ({}) than expected ({}). \
                             If that device was reinstalled, unpair and pair again.",
                            identity::short_id(&id),
                            identity::short_id(want)
                        );
                    }
                    self.remember_addr(&id, addr);
                    return Ok((tls, id));
                }
                Err(e) => last_err = e.context(format!("connecting to {addr}")),
            }
        }
        Err(last_err)
    }

    fn remember_addr(&self, id: &str, addr: SocketAddr) {
        let changed = {
            let mut cfg = self.config.lock().unwrap();
            match cfg.peer_mut(id) {
                Some(p) if p.last_addrs.first() != Some(&addr) => {
                    p.last_addrs.retain(|a| *a != addr);
                    p.last_addrs.insert(0, addr);
                    p.last_addrs.truncate(4);
                    true
                }
                _ => false,
            }
        };
        if changed {
            let _ = self.save_config();
        }
    }

    pub async fn hello(&self, target: &Target) -> Result<(String, String)> {
        let (mut tls, id) = self.connect(target).await?;
        write_msg(
            &mut tls,
            &Msg::Request(Request::Hello { name: self.name() }),
        )
        .await?;
        match expect_msg(&mut tls).await? {
            Msg::Hello { name, .. } => Ok((id, name)),
            other => bail!("unexpected reply {other:?}"),
        }
    }

    /// Pairs with `target`. Both users must confirm the same code: the
    /// remote one in their incoming prompt, the local one in an
    /// `OutgoingPair` prompt raised here.
    pub async fn pair(self: &Arc<Self>, target: &Target) -> Result<String> {
        let (peer_id, peer_name) = self.hello(target).await?;
        if peer_id == self.id() {
            bail!("that's this device");
        }
        let (mut tls, id) = self.connect(target).await?;
        if id != peer_id {
            bail!("device identity changed between connections");
        }
        let port = self
            .listen_port
            .lock()
            .unwrap()
            .unwrap_or(self.config.lock().unwrap().port);
        write_msg(
            &mut tls,
            &Msg::Request(Request::Pair {
                name: self.name(),
                port,
            }),
        )
        .await?;
        let code = identity::pairing_code(self.id(), &peer_id);
        let (local_ok, remote) = {
            let local = self.ask(PromptKind::OutgoingPair {
                peer_name: peer_name.clone(),
                peer_id: peer_id.clone(),
                code,
            });
            let remote = expect_msg(&mut tls);
            tokio::pin!(local, remote);
            let mut l: Option<bool> = None;
            let mut r: Option<(bool, String)> = None;
            loop {
                tokio::select! {
                    a = &mut local, if l.is_none() => {
                        l = Some(matches!(a, Answer::Accept(_)));
                        if l == Some(false) { break; }
                    }
                    m = &mut remote, if r.is_none() => {
                        match m? {
                            Msg::PairAnswer { accepted, name } => {
                                r = Some((accepted, name));
                                if !accepted { break; }
                            }
                            other => bail!("unexpected reply {other:?}"),
                        }
                    }
                }
                if l.is_some() && r.is_some() {
                    break;
                }
            }
            (l, r)
        };
        match (local_ok, remote) {
            (Some(false), _) => bail!("pairing cancelled"),
            (_, Some((false, _))) => bail!("{peer_name} declined pairing"),
            (Some(true), Some((true, name))) => {
                write_msg(&mut tls, &Msg::PairConfirm).await?;
                match expect_msg(&mut tls).await? {
                    Msg::Accepted => {}
                    other => bail!("unexpected reply {other:?}"),
                }
                let addr = tls.get_ref().0.peer_addr().ok();
                self.add_peer(&peer_id, &name, addr);
                if let Target::Addr(a) = target
                    && let Some(p) = self.config.lock().unwrap().peer_mut(&peer_id)
                {
                    p.manual_addr = Some(a.clone());
                }
                let _ = self.save_config();
                self.log(format!("Paired with {name}"));
                Ok(name)
            }
            _ => bail!("pairing interrupted"),
        }
    }

    pub async fn list(&self, peer_id: &str, path: &str) -> Result<Vec<DirEntry>> {
        let (mut tls, _) = self.connect(&Target::Device(peer_id.to_string())).await?;
        write_msg(
            &mut tls,
            &Msg::Request(Request::List {
                path: path.to_string(),
            }),
        )
        .await?;
        match expect_msg(&mut tls).await? {
            Msg::Listing(l) => Ok(l),
            other => bail!("unexpected reply {other:?}"),
        }
    }

    fn new_transfer(&self, direction: Direction, peer: &str, label: String) -> Arc<Transfer> {
        let t = Arc::new(Transfer {
            direction,
            peer: peer.to_string(),
            label,
            progress: Arc::new(Progress::default()),
            state: Mutex::new(TransferState::Waiting("Preparing…".into())),
            started: Instant::now(),
        });
        self.transfers.lock().unwrap().push(t.clone());
        self.notify();
        t
    }

    fn finish(&self, t: &Transfer, res: Result<Summary>) {
        match res {
            Ok(s) => {
                let verb = match t.direction {
                    Direction::Outgoing => "Sent",
                    Direction::Incoming => "Received",
                };
                let mut msg = format!(
                    "{verb} {} ({} of {} files updated, {} on the wire",
                    t.label,
                    s.files_transferred,
                    s.files_total,
                    fsutil::human_bytes(s.bytes_sent)
                );
                if s.deleted > 0 {
                    msg += &format!(", {} deleted", s.deleted);
                }
                if s.files_failed > 0 {
                    msg += &format!(", {} FAILED", s.files_failed);
                }
                msg += ")";
                self.log(msg);
                t.set(TransferState::Done(s));
            }
            Err(e) => {
                let msg = format!("{e:#}");
                self.log(format!(
                    "Transfer of {} with {} failed: {msg}",
                    t.label, t.peer
                ));
                t.set(TransferState::Failed(msg));
            }
        }
        self.notify();
    }

    /// Sends local `sources` to `target`. `dest` is a remote directory
    /// (paired targets only); `None` lets the receiver choose. Returns
    /// immediately; follow progress through the returned handle.
    pub fn start_push(
        self: &Arc<Self>,
        target: Target,
        sources: Vec<PathBuf>,
        dest: Option<String>,
        delete: bool,
    ) -> Arc<Transfer> {
        let label = label(
            &sources
                .iter()
                .map(|s| {
                    s.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect::<Vec<_>>(),
        );
        let t = self.new_transfer(Direction::Outgoing, &self.target_label(&target), label);
        let node = self.clone();
        let t2 = t.clone();
        self.rt.spawn(async move {
            let res =
                cancellable(&t2.progress, node.push(&target, sources, dest, delete, &t2)).await;
            node.finish(&t2, res);
        });
        t
    }

    async fn push(
        &self,
        target: &Target,
        sources: Vec<PathBuf>,
        dest: Option<String>,
        delete: bool,
        t: &Transfer,
    ) -> Result<Summary> {
        let manifest =
            tokio::task::spawn_blocking(move || fsutil::build_manifest(&sources)).await??;
        if !manifest.skipped.is_empty() {
            self.log(format!(
                "Skipping {} symlinks/special files (e.g. {})",
                manifest.skipped.len(),
                manifest.skipped[0]
            ));
        }
        t.set(TransferState::Waiting("Connecting…".into()));
        let (mut tls, peer_id) = self.connect(target).await?;
        let paired = self.config.lock().unwrap().is_paired(&peer_id);
        t.set(TransferState::Waiting("Waiting for the receiver…".into()));
        let offer = PushOffer {
            sender_name: self.name(),
            dest: if paired { dest } else { None },
            items: manifest.roots.clone(),
            total_files: manifest.total_files(),
            total_bytes: manifest.total_bytes(),
            delete,
        };
        write_msg(&mut tls, &Msg::Request(Request::Push(offer))).await?;
        loop {
            match expect_msg(&mut tls).await? {
                Msg::Accepted => break,
                // Unpaired (or no longer paired on their side): their user
                // decides, and picks where the files go.
                Msg::AwaitingApproval => t.set(TransferState::Waiting(format!(
                    "Waiting for {} to accept · code {}",
                    self.target_label(target),
                    identity::pairing_code(self.id(), &peer_id)
                ))),
                other => bail!("unexpected reply {other:?}"),
            }
        }
        t.set(TransferState::Running);
        sync::send(tls, manifest, t.progress.clone()).await
    }

    /// Fetches remote `paths` from a paired device into `local_dest`.
    pub fn start_pull(
        self: &Arc<Self>,
        peer_id: String,
        paths: Vec<String>,
        local_dest: PathBuf,
        delete: bool,
    ) -> Arc<Transfer> {
        let names: Vec<String> = paths
            .iter()
            .map(|p| {
                p.trim_end_matches('/')
                    .rsplit('/')
                    .next()
                    .unwrap_or(p)
                    .to_string()
            })
            .collect();
        let target = Target::Device(peer_id);
        let t = self.new_transfer(
            Direction::Incoming,
            &self.target_label(&target),
            label(&names),
        );
        let node = self.clone();
        let t2 = t.clone();
        self.rt.spawn(async move {
            let prog = t2.progress.clone();
            let res = cancellable(&prog, async {
                t2.set(TransferState::Waiting("Connecting…".into()));
                let (mut tls, _) = node.connect(&target).await?;
                write_msg(&mut tls, &Msg::Request(Request::Pull { paths, delete })).await?;
                match expect_msg(&mut tls).await? {
                    Msg::Accepted => {}
                    other => bail!("unexpected reply {other:?}"),
                }
                t2.set(TransferState::Running);
                sync::receive(
                    tls,
                    ReceiveOptions {
                        dest: local_dest,
                        delete,
                        rename_existing_roots: false,
                    },
                    t2.progress.clone(),
                )
                .await
            })
            .await;
            node.finish(&t2, res);
        });
        t
    }

    /// Resolves a device by (case-insensitive) name or ID prefix among
    /// paired and discovered devices.
    pub fn find_device(&self, query: &str) -> Option<String> {
        let q = query.to_lowercase().replace('-', "");
        let cfg = self.config.lock().unwrap();
        let disc = self.discovered.lock().unwrap();
        let candidates = cfg
            .peers
            .iter()
            .map(|p| (p.id.clone(), p.name.clone()))
            .chain(disc.values().map(|d| (d.id.clone(), d.name.clone())));
        let mut found = None;
        for (id, name) in candidates {
            if name.to_lowercase() == q || (q.len() >= 4 && id.starts_with(&q)) {
                found = Some(id);
                break;
            }
        }
        found
    }
}

/// Runs `fut` until it finishes or the transfer's Cancel button is hit.
/// Dropping the future closes the connection, which the other side sees
/// as an aborted transfer.
async fn cancellable<T>(
    prog: &Progress,
    fut: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    let watch = async {
        while !prog.cancelled.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    };
    tokio::select! {
        r = fut => r,
        _ = watch => bail!("cancelled"),
    }
}

fn label(items: &[String]) -> String {
    match items {
        [] => "nothing".into(),
        [one] => one.clone(),
        [first, rest @ ..] => format!("{first} + {} more", rest.len()),
    }
}

async fn reject<S: tokio::io::AsyncWrite + Unpin>(s: &mut S, why: &str) -> Result<()> {
    write_msg(s, &Msg::Rejected(why.to_string())).await
}

/// Parses `host`, `host:port`, `ip`, `ip:port` or `[v6]:port`.
pub async fn resolve_addr(s: &str) -> Result<Vec<SocketAddr>> {
    let s = s.trim();
    if let Ok(sa) = s.parse::<SocketAddr>() {
        return Ok(vec![sa]);
    }
    if let Ok(ip) = s.trim_matches(['[', ']']).parse::<std::net::IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, DEFAULT_PORT)]);
    }
    let (host, port) = match s.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => (
            h,
            p.parse::<u16>()
                .with_context(|| format!("bad port in {s:?}"))?,
        ),
        _ => (s, DEFAULT_PORT),
    };
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .with_context(|| format!("resolving {host}"))?
        .collect();
    if addrs.is_empty() {
        bail!("{host} has no addresses");
    }
    Ok(addrs)
}
