//! Everything the app does except its windows. The interface gets the whole
//! [`Snapshot`] whenever something changes and calls methods on [`Node`].

mod receive;
mod send;
mod share;
pub mod store;

pub use receive::Phase as ReceivePhase;
pub use send::Phase as SendPhase;

use anyhow::Result;
use localsend::discovery::*;
use localsend::http::dto_v2::RegisterDtoV2;
use localsend::http::server::v2::ServerEventV2;
use localsend::http::server::web::WebConfig;
use localsend::http::server::{ServerConfigV2, ServerHandle, TlsConfig, start_with_port};
use localsend::http::state::ClientInfo;
use localsend::model::discovery::{DeviceType, PROTOCOL_VERSION_V2, ProtocolType};
use localsend::multicast::*;
use localsend::util::interface::{InterfaceFilter, local_interface_addresses};
use serde::Serialize;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use store::{Identity, Recent, Settings, Trusted};
use tokio::sync::{Notify, mpsc, oneshot};

const MAX_RECENT: usize = 20;
const MAX_ADDRESSES: usize = 20;
/// Longer texts belong in a file.
const MAX_MESSAGE: usize = 1_000_000;

pub struct Options {
    /// Where identity, settings and recent transfers are kept.
    pub dir: PathBuf,
    pub default_name: String,
    pub default_save_dir: PathBuf,
    /// The port LocalSend devices announce themselves on.
    pub multicast_port: u16,
    /// Tried first, then the next ten, then any free port.
    pub http_port: u16,
    /// How often devices are checked. One is dropped after missing three.
    pub check_every: Duration,
}

impl Options {
    pub fn new(dir: PathBuf, default_name: String, default_save_dir: PathBuf) -> Self {
        Self { dir, default_name, default_save_dir, multicast_port: DEFAULT_PORT, http_port: DEFAULT_PORT, check_every: Duration::from_secs(10) }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub settings: Settings,
    pub devices: Vec<Device>,
    pub searching: bool,
    pub tray: Vec<TrayItem>,
    pub send: Option<send::SendView>,
    pub share: Option<share::ShareView>,
    pub incoming: Option<receive::IncomingView>,
    pub recent: Vec<Recent>,
    /// Where this computer can be reached, to type in on another one.
    pub addresses: Vec<String>,
    /// Something that stops the app from working, in words for the user.
    pub problem: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    /// Which drawing to use: phone, pixel, tablet, laptop or pc.
    pub kind: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub struct TrayItem {
    #[serde(skip)]
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub folder: bool,
    /// A text to send instead of a file. `path` is empty then.
    #[serde(skip)]
    pub text: Option<String>,
    pub message: bool,
}

#[derive(Default)]
struct State {
    settings: Option<Settings>,
    recent: Vec<Recent>,
    tray: Vec<TrayItem>,
    send: Option<send::Job>,
    share: Option<share::Share>,
    incoming: Option<receive::Incoming>,
    /// Messages waiting for `incoming` to be closed.
    unread: VecDeque<receive::Incoming>,
    searching: bool,
    /// What is wrong with the network.
    problem: Option<String>,
    /// Files that could not be saved, and why. Each stays until that same file
    /// is saved.
    unsaved: BTreeMap<&'static str, String>,
}

impl State {
    fn show_unread(&mut self) {
        if self.incoming.is_none() {
            self.incoming = self.unread.pop_front();
        }
    }

    fn settings(&self) -> &Settings {
        self.settings.as_ref().expect("set before the node is shared")
    }
}

/// The running server and discovery. Replaced when the name, PIN or network
/// changes.
struct Net {
    server: Arc<ServerHandle>,
    discovery: Arc<DiscoveryHandle>,
    addresses: Vec<Ipv4Addr>,
    stop_server: Mutex<Option<oneshot::Sender<()>>>,
    stop_discovery: Mutex<Option<oneshot::Sender<()>>>,
}

pub(crate) struct Inner {
    options: Options,
    identity: Identity,
    state: Mutex<State>,
    net: Mutex<Option<Arc<Net>>>,
    /// Held from copying the state to having it on disk, so that an older copy
    /// never replaces a newer one.
    saving: Mutex<()>,
    /// Held while the network is being replaced.
    net_change: tokio::sync::Mutex<()>,
    dirty: Notify,
    closed: AtomicBool,
}

#[derive(Clone)]
pub struct Node(Arc<Inner>);

impl Node {
    /// Never fails because of the network: that shows up as
    /// [`Snapshot::problem`] and is retried.
    pub async fn start(options: Options, on_change: impl Fn(Snapshot) + Send + 'static) -> Result<Self> {
        std::fs::create_dir_all(&options.dir)?;
        let settings = store::load(&options.dir.join("settings.json")).unwrap_or_else(|| Settings {
            name: clean_name(&options.default_name),
            save_dir: options.default_save_dir.clone(),
            pin: None,
            trusted: Vec::new(),
            addresses: Vec::new(),
            check_updates: true,
        });
        let recent = store::load(&options.dir.join("recent.json")).unwrap_or_default();
        let dir = options.dir.clone();
        let identity = tokio::task::spawn_blocking(move || store::load_identity(&dir)).await??;
        let node = Self(Arc::new(Inner {
            options,
            identity,
            state: Mutex::new(State { settings: Some(settings), recent, searching: true, ..Default::default() }),
            net: Mutex::new(None),
            saving: Mutex::new(()),
            net_change: tokio::sync::Mutex::new(()),
            dirty: Notify::new(),
            closed: AtomicBool::new(false),
        }));

        let inner = node.0.clone();
        tokio::spawn(async move {
            loop {
                on_change(inner.snapshot());
                inner.dirty.notified().await;
                // Progress arrives far faster than a screen can show it.
                tokio::time::sleep(Duration::from_millis(60)).await;
            }
        });
        node.0.restart_net().await;
        tokio::spawn(node.0.clone().watch());
        node.search();
        Ok(node)
    }

    /// Where other devices reach this one. None while offline.
    pub fn port(&self) -> Option<u16> {
        self.0.net().map(|net| net.server.port())
    }

    pub fn snapshot(&self) -> Snapshot {
        self.0.snapshot()
    }

    /// Whether a transfer is running or waiting for an answer.
    pub fn is_busy(&self) -> bool {
        self.0.state().busy()
    }

    pub fn add_files(&self, paths: Vec<PathBuf>) {
        let mut state = self.0.state();
        if !state.start_adding() {
            return;
        }
        let mut known: HashSet<PathBuf> = state.tray.iter().map(|item| item.path.clone()).collect();
        for path in paths {
            let Ok(meta) = std::fs::metadata(&path) else { continue };
            if !known.insert(path.clone()) {
                continue;
            }
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
            state.tray.push(TrayItem { name, size: if meta.is_dir() { 0 } else { meta.len() }, folder: meta.is_dir(), path, text: None, message: false });
        }
        drop(state);
        self.0.changed();
    }

    /// Puts a text or link in the tray. It arrives as a message when it is sent
    /// on its own, and as a text file along with others.
    pub fn add_text(&self, text: &str) -> Result<(), String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("There is no text to send.".into());
        }
        if text.len() > MAX_MESSAGE {
            return Err("That text is too long. Save it as a file and send that.".into());
        }
        let mut state = self.0.state();
        if !state.start_adding() {
            return Err("Wait until the current transfer is finished.".into());
        }
        let name = clean_name(text.lines().next().unwrap_or_default());
        let name = if name.is_empty() { "Message".into() } else { name };
        state.tray.push(TrayItem { path: PathBuf::new(), name, size: text.len() as u64, folder: false, text: Some(text.to_owned()), message: true });
        drop(state);
        self.0.changed();
        Ok(())
    }

    pub fn remove_file(&self, index: usize) {
        let mut state = self.0.state();
        if !state.send.as_ref().is_some_and(|job| job.is_active()) && index < state.tray.len() {
            state.tray.remove(index);
            state.send = None;
        }
        drop(state);
        self.0.changed();
    }

    /// Closes the result of a transfer, and empties the tray unless
    /// `keep_files`.
    pub fn finish_send(&self, keep_files: bool) {
        let mut state = self.0.state();
        if !state.send.as_ref().is_some_and(|job| job.is_active()) {
            state.send = None;
            if !keep_files {
                state.tray.clear();
            }
        }
        drop(state);
        self.0.changed();
    }

    /// Announces this device, and tries every address of the local network
    /// when nobody answers.
    pub fn search(&self) {
        let inner = self.0.clone();
        tokio::spawn(async move {
            let Some(net) = inner.net() else {
                inner.state().searching = false;
                inner.changed();
                return;
            };
            inner.state().searching = true;
            inner.changed();
            inner.clone().try_addresses(&net);
            let _ = net
                .discovery
                .discover_staged(Vec::new(), net.addresses.clone(), DEFAULT_PORT, ProtocolType::Https, Duration::from_secs(3))
                .await;
            inner.state().searching = false;
            inner.changed();
        });
    }

    pub async fn change_settings(&self, name: String, pin: Option<String>) -> Result<(), String> {
        let name = clean_name(&name);
        if name.is_empty() {
            return Err("Enter a name for this computer.".into());
        }
        let pin = pin.map(|p| p.trim().to_owned()).filter(|p| !p.is_empty());
        {
            let mut state = self.0.state();
            if state.settings().name == name && state.settings().pin == pin {
                return Ok(());
            }
            if state.busy() {
                return Err("Wait until the current transfer is finished.".into());
            }
            let settings = state.settings.as_mut().unwrap();
            settings.name = name;
            settings.pin = pin;
        }
        self.0.save_settings();
        self.0.restart_net().await;
        self.search();
        Ok(())
    }

    /// Adds a device by its address, for networks where devices do not find
    /// each other. It has to answer now; later it is looked for by itself.
    pub async fn add_address(&self, text: &str) -> Result<(), String> {
        let (host, port) = parse_address(text).ok_or("Enter an address like 192.168.1.20, or a name.")?;
        let net = self.0.net().ok_or("This computer is offline.")?;
        let own = |ip: Ipv4Addr| ip.is_loopback() || net.addresses.contains(&ip);
        if port == net.server.port() && host.parse().is_ok_and(own) {
            return Err("That is this computer's own address.".into());
        }
        let channel = HttpChannel { host: host.clone(), port, protocol: ProtocolType::Https };
        let found = net.discovery.discover_known_http_channels(vec![channel]).await.map_err(|e| e.to_string())?;
        if found.is_empty() {
            return Err(format!("Nothing answered at {host}. Check that Foomp or LocalSend is open there, and that its firewall lets it receive."));
        }
        let address = join_address(&host, port);
        {
            let mut state = self.0.state();
            let known = &mut state.settings.as_mut().unwrap().addresses;
            known.retain(|a| *a != address);
            known.insert(0, address);
            known.truncate(MAX_ADDRESSES);
        }
        self.0.save_settings();
        Ok(())
    }

    pub fn remove_address(&self, address: &str) {
        self.0.state().settings.as_mut().unwrap().addresses.retain(|a| a != address);
        self.0.save_settings();
    }

    pub fn change_check_updates(&self, check: bool) {
        self.0.state().settings.as_mut().unwrap().check_updates = check;
        self.0.save_settings();
    }

    pub fn change_save_dir(&self, dir: PathBuf) {
        self.0.state().settings.as_mut().unwrap().save_dir = dir;
        self.0.save_settings();
    }

    pub fn stop_trusting(&self, id: &str) {
        self.0.state().settings.as_mut().unwrap().trusted.retain(|t| t.id != id);
        self.0.save_settings();
    }

    /// Stops networking, telling the other side about unfinished transfers.
    pub async fn shutdown(&self) {
        self.0.closed.store(true, Relaxed);
        self.cancel_send();
        self.stop_share();
        let incoming = self.snapshot().incoming;
        if let Some(incoming) = incoming {
            self.close_incoming(&incoming.id);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _guard = self.0.net_change.lock().await;
        let net = self.0.net.lock().unwrap().take();
        if let Some(net) = net {
            net.stop().await;
        }
    }
}

impl State {
    /// False while a transfer runs. What is added after a finished one starts a
    /// new one.
    fn start_adding(&mut self) -> bool {
        if self.send.as_ref().is_some_and(|job| job.is_active()) {
            return false;
        }
        if self.send.take().is_some_and(|job| job.is_sent()) {
            self.tray.clear();
        }
        true
    }

    fn busy(&self) -> bool {
        self.send.as_ref().is_some_and(|job| job.is_active()) || self.incoming.as_ref().is_some_and(|i| i.is_active())
    }
}

impl Net {
    async fn stop(&self) {
        for stop in [&self.stop_server, &self.stop_discovery] {
            if let Some(stop) = stop.lock().unwrap().take() {
                let _ = stop.send(());
            }
        }
        let _ = tokio::time::timeout(Duration::from_secs(3), async {
            self.server.wait_stopped().await;
            self.discovery.wait_stopped().await;
        })
        .await;
    }
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn net(&self) -> Option<Arc<Net>> {
        self.net.lock().unwrap().clone()
    }

    fn changed(&self) {
        self.dirty.notify_one();
    }

    fn save_settings(&self) {
        self.save("settings.json", |state| state.settings().clone());
    }

    fn save<T: Serialize>(&self, file: &'static str, value: impl FnOnce(&State) -> T) {
        let _saving = self.saving.lock().unwrap();
        let value = value(&self.state());
        let result = store::save(&self.options.dir.join(file), &value);
        {
            let unsaved = &mut self.state().unsaved;
            match result {
                Ok(()) => unsaved.remove(file),
                Err(e) => unsaved.insert(file, format!("Settings could not be saved: {e:#}")),
            };
        }
        self.changed();
    }

    fn add_recent(&self, what: String, device: String, sent: bool, path: Option<PathBuf>) {
        let at = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        {
            let mut state = self.state();
            state.recent.insert(0, Recent { what, device, sent, at, path });
            state.recent.truncate(MAX_RECENT);
        }
        self.save("recent.json", |state| state.recent.clone());
    }

    fn register_dto(&self, port: u16) -> RegisterDtoV2 {
        RegisterDtoV2 {
            alias: self.state().settings().name.clone(),
            version: PROTOCOL_VERSION_V2.into(),
            device_model: Some(model().into()),
            device_type: Some(DeviceType::Desktop),
            fingerprint: self.identity.fingerprint.clone(),
            port,
            protocol: ProtocolType::Https,
            download: false,
        }
    }

    async fn start_net(self: &Arc<Self>) -> Result<Net> {
        let me = self.register_dto(0);
        let pin = self.state().settings().pin.clone();
        let (event_tx, events) = mpsc::channel(32);
        let first = self.options.http_port;
        let mut started = None;
        for port in (first..first.saturating_add(11)).chain([0]) {
            let (stop, stopped) = oneshot::channel();
            let result = start_with_port(
                port,
                Some(TlsConfig { cert: self.identity.cert_pem.clone(), private_key: self.identity.key_pem.clone() }),
                ClientInfo {
                    alias: me.alias.clone(),
                    version: me.version.clone(),
                    device_model: me.device_model.clone(),
                    device_type: me.device_type.clone(),
                    token: me.fingerprint.clone(),
                },
                None,
                Some(ServerConfigV2 { pin: pin.clone(), verify_checksums: true, event_tx: event_tx.clone() }),
                WebConfig::default(),
                stopped,
            )
            .await;
            match result {
                Ok(server) => {
                    started = Some((server, stop));
                    break;
                }
                // Another app, such as LocalSend, may be using the port.
                Err(e) if port == 0 => return Err(e),
                Err(_) => {}
            }
        }
        let (server, stop_server) = started.expect("the last port returns");
        let port = server.port();
        let (found_tx, mut found) = mpsc::channel(64);
        let (stop_discovery, discovery_stopped) = oneshot::channel();
        let addresses = addresses();
        let discovery = localsend::discovery::start(
            DiscoveryConfig {
                group: DEFAULT_MULTICAST_GROUP,
                group_v6: Some(DEFAULT_MULTICAST_GROUP_V6),
                port: self.options.multicast_port,
                interface_filter: InterfaceFilter::default(),
                device: MulticastDevice {
                    alias: me.alias,
                    version: me.version,
                    device_model: me.device_model,
                    device_type: me.device_type,
                    fingerprint: me.fingerprint,
                    port,
                    protocol: me.protocol,
                    download: false,
                },
                identity: DeviceIdentity { cert_pem: self.identity.cert_pem.clone(), private_key_pem: self.identity.key_pem.clone() },
                timeout: DEFAULT_DISCOVERY_TIMEOUT,
                event_tx: Some(found_tx),
            },
            discovery_stopped,
        )
        .await;
        let discovery = Arc::new(discovery);
        let inner = Arc::downgrade(self);
        tokio::spawn(async move {
            while found.recv().await.is_some() {
                let Some(inner) = inner.upgrade() else { break };
                inner.changed();
            }
        });
        tokio::spawn(self.clone().serve(events, discovery.clone()));
        Ok(Net {
            server: Arc::new(server),
            discovery,
            addresses,
            stop_server: Mutex::new(Some(stop_server)),
            stop_discovery: Mutex::new(Some(stop_discovery)),
        })
    }

    async fn restart_net(self: &Arc<Self>) {
        let _guard = self.net_change.lock().await;
        if self.closed.load(Relaxed) {
            return;
        }
        // The address in the QR code may no longer be right.
        self.state().share = None;
        let old = self.net.lock().unwrap().take();
        if let Some(old) = old {
            old.stop().await;
        }
        let problem = match self.start_net().await {
            Ok(net) => {
                let problem = net.discovery.multicast_error().map(|_| "Other devices may not find this computer on this network.".to_owned());
                *self.net.lock().unwrap() = Some(Arc::new(net));
                problem
            }
            Err(e) => Some(format!("Files can't be received: {e:#}")),
        };
        self.state().problem = problem;
        self.changed();
    }

    async fn serve(self: Arc<Self>, mut events: mpsc::Receiver<ServerEventV2>, discovery: Arc<DiscoveryHandle>) {
        while let Some(event) = events.recv().await {
            match event {
                // With two connections to one network, a search also finds this
                // computer.
                ServerEventV2::Register { info, .. } if info.fingerprint.eq_ignore_ascii_case(&self.identity.fingerprint) => {}
                // Devices answer an announcement by registering here.
                ServerEventV2::Register { ip, info } => {
                    let device = DiscoveredDevice {
                        alias: info.alias,
                        version: info.version,
                        device_model: info.device_model,
                        device_type: info.device_type,
                        fingerprint: info.fingerprint,
                        channel: DeviceChannel::Http(HttpChannel { host: ip.to_string(), port: info.port, protocol: info.protocol }),
                        download: info.download,
                    };
                    discovery.observe_inbound(device).await;
                }
                ServerEventV2::ListenerFailed { error } => {
                    self.state().problem = Some(format!("Files can't be received: {error}"));
                    // Lets the next check start the server again.
                    self.net.lock().unwrap().take();
                }
                ServerEventV2::CancelReceived { ip, session_id } => self.send_cancelled_by_peer(&ip.to_string(), &session_id),
                event => self.receive_event(event),
            }
            self.changed();
        }
    }

    /// Keeps the shelf honest: checks that devices are still there, announces
    /// this one, and follows the computer from network to network.
    async fn watch(self: Arc<Self>) {
        let every = self.options.check_every;
        for round in 1u64.. {
            tokio::time::sleep(every).await;
            if self.closed.load(Relaxed) {
                return;
            }
            self.give_up_stalled_receive();
            let busy = self.state().busy();
            let net = match self.net() {
                Some(net) if net.addresses == addresses() || busy => net,
                _ => {
                    self.restart_net().await;
                    Node(self.clone()).search();
                    continue;
                }
            };
            if round % 3 == 0 {
                let discovery = net.discovery.clone();
                tokio::spawn(async move { discovery.announce().await });
                self.clone().try_addresses(&net);
            }
            let mut quiet: Vec<_> = net
                .discovery
                .devices()
                .iter()
                .filter(|d| age(d) > every)
                .filter_map(|d| best_channel(d).cloned())
                .collect();
            if round % 3 == 0 {
                // With both a tunnel and a direct way there, only trying tells
                // whether the direct one works now.
                let devices = net.discovery.devices();
                let tunnelled = |d: &&StatefulDevice| d.channels.keys().filter_map(DeviceChannel::http).any(|c| is_tunnel(&c.host));
                quiet.extend(devices.iter().filter(tunnelled).flat_map(direct_channels));
            }
            if !quiet.is_empty() {
                let _ = net.discovery.discover_known_http_channels(quiet).await;
            }
            self.changed();
        }
    }

    /// Looks for the devices that were added by address.
    fn try_addresses(self: Arc<Self>, net: &Arc<Net>) {
        let channels: Vec<_> = self
            .state()
            .settings()
            .addresses
            .iter()
            .filter_map(|a| parse_address(a))
            .map(|(host, port)| HttpChannel { host, port, protocol: ProtocolType::Https })
            .collect();
        if channels.is_empty() {
            return;
        }
        let net = net.clone();
        tokio::spawn(async move {
            let _ = net.discovery.discover_known_http_channels(channels).await;
            self.changed();
        });
    }

    fn online_devices(&self) -> Vec<StatefulDevice> {
        let Some(net) = self.net() else { return Vec::new() };
        let limit = self.options.check_every * 7 / 2;
        let target = self.state().send.as_ref().map(|job| job.target_id().to_owned());
        let me = &self.identity.fingerprint;
        net.discovery
            .devices()
            .into_iter()
            .filter(|d| !d.device.fingerprint.eq_ignore_ascii_case(me))
            .filter(|d| age(d) < limit || target.as_ref() == Some(&d.device.fingerprint))
            .collect()
    }

    fn snapshot(&self) -> Snapshot {
        let devices = self
            .online_devices()
            .into_iter()
            .map(|d| Device { kind: kind(d.device.device_model.as_deref(), d.device.device_type.as_ref()), name: clean_name(&d.device.alias), id: d.device.fingerprint })
            .collect();
        let addresses = self.net().map(|net| net.addresses.iter().map(|a| join_address(&a.to_string(), net.server.port())).collect()).unwrap_or_default();
        let state = self.state();
        Snapshot {
            addresses,
            settings: state.settings().clone(),
            devices,
            searching: state.searching,
            tray: state.tray.clone(),
            send: state.send.as_ref().map(|job| job.view()),
            share: state.share.as_ref().map(|share| share.view()),
            incoming: state.incoming.as_ref().map(|i| i.view()),
            recent: state.recent.clone(),
            problem: state.problem.clone().or_else(|| state.unsaved.values().next().cloned()),
        }
    }

    fn trust(&self, id: String, name: String) {
        {
            let mut state = self.state();
            let trusted = &mut state.settings.as_mut().unwrap().trusted;
            trusted.retain(|t| t.id != id);
            trusted.push(Trusted { id, name });
        }
        self.save_settings();
    }
}

/// Where to reach a device. The library takes the address that answered last,
/// also when that one goes through a VPN and a direct one works as well.
fn best_channel(device: &StatefulDevice) -> Option<&HttpChannel> {
    let ranked = device.get_ranked_channels();
    let reachable = |channel: &DeviceChannel| device.channels.get(channel).is_some_and(|c| matches!(c.outbound, Outbound::Reachable(_)));
    let direct = ranked.iter().copied().filter(|c| reachable(c)).filter_map(DeviceChannel::http).find(|c| !is_tunnel(&c.host));
    direct.or_else(|| ranked.first()?.http())
}

fn direct_channels(device: &StatefulDevice) -> Vec<HttpChannel> {
    device.channels.keys().filter_map(DeviceChannel::http).filter(|c| !is_tunnel(&c.host)).cloned().collect()
}

/// Whether the address belongs to Tailscale or a similar network laid over the
/// internet: slower than the network both devices are on.
fn is_tunnel(host: &str) -> bool {
    match host.parse::<IpAddr>().map(|ip| ip.to_canonical()) {
        Ok(IpAddr::V4(ip)) => ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64,
        Ok(IpAddr::V6(ip)) => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
        Err(_) => false,
    }
}

/// How long ago the device was last heard from, in either direction.
fn age(device: &StatefulDevice) -> Duration {
    device
        .channels
        .values()
        .flat_map(|c| [c.inbound, if let Outbound::Reachable(at) = c.outbound { Some(at) } else { None }])
        .flatten()
        .max()
        .map_or(Duration::MAX, |at| SystemTime::now().duration_since(at).unwrap_or_default())
}

fn addresses() -> Vec<Ipv4Addr> {
    let mut addresses = local_interface_addresses(&InterfaceFilter::default()).unwrap_or_default();
    addresses.sort();
    addresses
}

/// An address as someone would type it: an IP address or a name, with or
/// without a port.
fn parse_address(text: &str) -> Option<(String, u16)> {
    let text = text.trim();
    let text = text.strip_prefix("https://").unwrap_or(text).trim_end_matches('/');
    if let Ok(ip) = text.parse::<Ipv6Addr>() {
        return Some((ip.to_string(), DEFAULT_PORT));
    }
    if let Some((ip, port)) = text.strip_prefix('[').and_then(|t| t.split_once(']')) {
        let port = if port.is_empty() { DEFAULT_PORT } else { port.strip_prefix(':')?.parse().ok()? };
        return Some((ip.parse::<Ipv6Addr>().ok()?.to_string(), port)).filter(|_| port != 0);
    }
    let (host, port) = match text.split_once(':') {
        Some((host, port)) => (host, port.parse().ok().filter(|p| *p != 0)?),
        None => (text, DEFAULT_PORT),
    };
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '.';
    (!host.is_empty() && host.len() <= 253 && host.chars().all(plain) && !host.starts_with(['-', '.'])).then(|| (host.to_owned(), port))
}

/// Leaves out the usual port.
fn join_address(host: &str, port: u16) -> String {
    match (port == DEFAULT_PORT, host.contains(':')) {
        (true, _) => host.to_owned(),
        (false, true) => format!("[{host}]:{port}"),
        (false, false) => format!("{host}:{port}"),
    }
}

fn model() -> &'static str {
    match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        _ => "Linux",
    }
}

fn kind(model: Option<&str>, device_type: Option<&DeviceType>) -> &'static str {
    let model = model.unwrap_or("").to_lowercase();
    match device_type {
        _ if model.contains("ipad") || model.contains("tab") => "tablet",
        Some(DeviceType::Mobile) if model.contains("iphone") => "phone",
        Some(DeviceType::Mobile) => "pixel",
        _ if model.contains("mac") => "laptop",
        _ => "pc",
    }
}

fn visible(c: &char) -> bool {
    !c.is_control() && !matches!(c, '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
}

/// Names come from other devices: one line, no invisible characters that could
/// reorder or hide text, and short enough to show.
fn clean_name(name: &str) -> String {
    name.chars().filter(visible).take(60).collect::<String>().trim().to_owned()
}

/// Like [`clean_name`], but the end stays visible: a long name or a row of
/// spaces must not hide what kind of file it is.
fn clean_file_name(name: &str) -> String {
    const START: usize = 36;
    const END: usize = 23;
    let spaced: String = name.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).filter(visible).collect();
    let name: Vec<char> = spaced.split_whitespace().collect::<Vec<_>>().join(" ").chars().collect();
    if name.len() <= START + END + 1 {
        return name.into_iter().collect();
    }
    name[..START].iter().chain(&['…']).chain(&name[name.len() - END..]).collect()
}

/// "Contract.pdf", "Trip/a.NEF", "14 photos" or "3 files".
fn describe<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let names: Vec<&str> = names.collect();
    let photo = |name: &&str| {
        let extension = Path::new(name).extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
        ["jpg", "jpeg", "png", "heic", "heif", "gif", "webp", "tif", "tiff", "dng", "nef", "cr2", "cr3", "arw", "raf", "orf", "rw2"].contains(&extension.as_str())
    };
    match names.as_slice() {
        [name] => clean_file_name(name),
        names if !names.is_empty() && names.iter().all(photo) => format!("{} photos", names.len()),
        names => format!("{} files", names.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_descriptions() {
        assert_eq!(clean_name("  My\n iPhone\u{202e} "), "My iPhone");
        assert_eq!(clean_name(&"x".repeat(500)).len(), 60);
        assert_eq!(describe(["Trip/a.NEF", "b.jpg"].into_iter()), "2 photos");
        assert_eq!(describe(["a.nef", "b.pdf"].into_iter()), "2 files");
        assert_eq!(describe(["Trip/a.NEF"].into_iter()), "Trip/a.NEF");
    }

    #[test]
    fn tunnels_are_recognised() {
        for host in ["100.64.0.1", "100.127.255.1", "::ffff:100.74.188.28", "fd7a:115c:a1e0::1"] {
            assert!(is_tunnel(host), "{host}");
        }
        for host in ["100.63.0.1", "100.128.0.1", "192.168.1.5", "10.0.0.2", "fe80::1%3", "fd00::1", "my-pc.local"] {
            assert!(!is_tunnel(host), "{host}");
        }
    }

    #[test]
    fn addresses_as_people_type_them() {
        let ok = |text: &str| parse_address(text).map(|(host, port)| join_address(&host, port));
        assert_eq!(ok(" 192.168.1.20 ").as_deref(), Some("192.168.1.20"));
        assert_eq!(ok("192.168.1.20:53317").as_deref(), Some("192.168.1.20"));
        assert_eq!(ok("https://bobs-pc.tail1234.ts.net:53318/").as_deref(), Some("bobs-pc.tail1234.ts.net:53318"));
        assert_eq!(ok("fd7a::1").as_deref(), Some("fd7a::1"));
        assert_eq!(ok("[fd7a::1]:4000").as_deref(), Some("[fd7a::1]:4000"));
        for bad in ["", "a b", "user@host", "host/path", "host:0", "host:99999", "[fd7a::1", "-x", "a?b"] {
            assert_eq!(ok(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_kind_of_file_cannot_be_hidden() {
        let hidden = [
            format!("Invoice.pdf{}.exe", " ".repeat(60)),
            format!("Invoice.pdf{}.exe", "\u{3000}".repeat(30)),
            format!("{}.pdf.exe", "Quarterly report for the board ".repeat(5)),
            format!("Invoice.pdf{}.exe", "\u{2800}".repeat(90)),
            format!("{}/Invoice.exe", "Trip".repeat(50)),
        ];
        for name in &hidden {
            let shown = describe([name.as_str()].into_iter());
            assert!(shown.ends_with(".exe"), "{name:?} is shown as {shown:?}");
            assert!(shown.chars().count() <= 60, "{shown:?}");
        }
        assert_eq!(describe([hidden[0].as_str()].into_iter()), "Invoice.pdf .exe");
        assert_eq!(describe(["写真".repeat(40).as_str()].into_iter()).chars().count(), 60);
    }
}
