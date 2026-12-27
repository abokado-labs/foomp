//! Offering the tray to a phone without an app: a QR code leads its browser to
//! a page with the files.
//!
//! This has its own server and port, so the one for devices stays as strict as
//! it is. The address holds a random code, which only the QR code shows, and
//! nobody gets in without it. After that, the engine knows a phone by its
//! network address: a device that takes over that address gets in, too. It is
//! encrypted, but with this computer's own certificate, so the browser warns.

use crate::send::{Source, collect};
use crate::{Inner, Node, describe};
use localsend::http::server::web::{WebConfig, WebDownloadConfig, WebDownloadEvent, WebMode, WebPages};
use localsend::http::server::{TlsConfig, start_with_port};
use localsend::http::state::ClientInfo;
use localsend::model::transfer::FileDto;
use qrcodegen::{QrCode, QrCodeEcc};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

/// Sharing ends by itself when nothing was fetched for this long.
const IDLE: Duration = Duration::from_secs(2 * 60 * 60);
const PAGE: &str = include_str!("share.html");

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareView {
    pub what: String,
    pub url: String,
    /// The QR code as an SVG path, one unit per module.
    pub qr: String,
    pub qr_size: i32,
    pub count: usize,
    /// How many of the files a phone has started to fetch.
    pub fetched: usize,
}

pub(crate) struct Share {
    number: u64,
    view: ShareView,
    fetched: HashSet<String>,
    _stop: oneshot::Sender<()>,
}

impl Share {
    pub fn view(&self) -> ShareView {
        ShareView { fetched: self.fetched.len(), ..self.view.clone() }
    }
}

impl Node {
    /// Offers a copy of the tray's list; later changes to the tray do not
    /// change what is shared.
    pub async fn share(&self) -> Result<(), String> {
        let tray = self.0.state().tray.clone();
        if tray.is_empty() {
            return Err("Add files first.".into());
        }
        let folder = match tray.as_slice() {
            [item] if item.folder => Some(crate::clean_name(&item.name)),
            _ => None,
        };
        let (sources, _) = tokio::task::spawn_blocking(move || collect(&tray)).await.map_err(|e| e.to_string())??;
        if sources.is_empty() {
            return Err("There are no files in that folder.".into());
        }
        let what = folder.unwrap_or_else(|| describe(sources.iter().map(|s| s.name.as_str())));
        // A network change waits until the address is stored, and then clears it.
        let _change = self.0.net_change.lock().await;
        let address = self.0.net().and_then(|net| best_address(&net.addresses)).ok_or("This computer is offline.")?;
        let mut files: HashMap<String, FileDto> = HashMap::new();
        let mut by_id: HashMap<String, Source> = HashMap::new();
        for source in sources {
            let id = uuid::Uuid::new_v4().to_string();
            files.insert(id.clone(), source.dto(&id, true));
            by_id.insert(id, source);
        }

        let code = uuid::Uuid::new_v4().simple().to_string();
        let me = self.0.register_dto(0);
        let (event_tx, events) = mpsc::channel(16);
        let (stop, stopped) = oneshot::channel();
        let count = files.len();
        let server = start_with_port(
            0,
            Some(TlsConfig { cert: self.0.identity.cert_pem.clone(), private_key: self.0.identity.key_pem.clone() }),
            ClientInfo { alias: me.alias, version: me.version, device_model: me.device_model, device_type: me.device_type, token: me.fingerprint },
            None,
            None,
            WebConfig {
                mode: WebMode::Download(WebDownloadConfig { files, pin: Some(code.clone()), event_tx }),
                pages: WebPages { download_html: Some(PAGE.into()), ..Default::default() },
                ..Default::default()
            },
            stopped,
        )
        .await
        .map_err(|e| format!("Couldn't share the files: {e:#}"))?;

        // The part after # is not sent when the page is opened; the page adds
        // it to its own, encrypted request.
        let url = format!("https://{address}:{}/#{code}", server.port());
        let code = QrCode::encode_text(&url, QrCodeEcc::Medium).map_err(|e| e.to_string())?;
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let number = NEXT.fetch_add(1, Relaxed);
        let view = ShareView { what, url, qr: path_of(&code), qr_size: code.size(), count, fetched: 0 };
        self.0.state().share = Some(Share { number, view, fetched: HashSet::new(), _stop: stop });
        self.0.changed();
        let inner = self.0.clone();
        tokio::spawn(async move {
            // Kept: the server runs for as long as sharing does.
            let _server = server;
            inner.serve_share(number, events, by_id).await;
        });
        Ok(())
    }

    pub fn stop_share(&self) {
        self.0.state().share = None;
        self.0.changed();
    }
}

impl Inner {
    async fn serve_share(self: Arc<Self>, number: u64, mut events: mpsc::Receiver<WebDownloadEvent>, files: HashMap<String, Source>) {
        // Ends when the server has stopped, too: that closes the channel.
        while let Ok(Some(event)) = tokio::time::timeout(IDLE, events.recv()).await {
            match event {
                // Whoever gets this far knows the code.
                WebDownloadEvent::PrepareDownload { decision_tx, .. } => {
                    let _ = decision_tx.send(true);
                }
                WebDownloadEvent::FileDownload { file_id, content_tx, .. } => {
                    let Some(source) = files.get(&file_id) else { continue };
                    let _ = content_tx.send(source.content());
                    if let Some(share) = self.state().share.as_mut().filter(|s| s.number == number) {
                        share.fetched.insert(file_id);
                    }
                    self.changed();
                }
            }
        }
        self.state().share.take_if(|s| s.number == number);
        self.changed();
    }
}

/// The address a phone on the same network most likely reaches: the one this
/// computer uses to go out, or else the first.
fn best_address(addresses: &[Ipv4Addr]) -> Option<Ipv4Addr> {
    // Connecting a UDP socket sends nothing; it only picks a route.
    let route = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).and_then(|s| s.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).and_then(|_| s.local_addr()));
    let out = match route.map(|a| a.ip()) {
        Ok(IpAddr::V4(ip)) => Some(ip),
        _ => None,
    };
    out.filter(|ip| addresses.contains(ip) && ip.is_private())
        .or_else(|| addresses.iter().find(|ip| ip.is_private()).copied())
        .or_else(|| addresses.first().copied())
}

fn path_of(code: &QrCode) -> String {
    let mut path = String::new();
    for y in 0..code.size() {
        for x in 0..code.size() {
            if code.get_module(x, y) {
                path += &format!("M{x} {y}h1v1h-1z");
            }
        }
    }
    path
}
