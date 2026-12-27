//! Sending the files in the tray to one device.

use crate::receive::MAX_TEXT;
use crate::{Inner, Node, TrayItem, best_channel, clean_name, describe};
use futures_util::{Stream, StreamExt};
use http_body::{Body, Frame, SizeHint};
use localsend::discovery::{DeviceChannel, HttpChannel, StatefulDevice};
use localsend::http::client::{ClientError, LsHttpClientV2};
use localsend::http::dto_v2::PrepareUploadRequestDtoV2;
use localsend::model::discovery::ProtocolType;
use localsend::model::transfer::{FileContent, FileDto, FileMetadata};
use localsend::reqwest;
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::task::{Context, Poll, ready};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio_util::bytes::Bytes;
use tokio_util::sync::CancellationToken;

/// LocalSend itself sends this many files at a time.
const AT_ONCE: usize = 2;
/// Tries per file when it arrives damaged.
const TRIES: usize = 3;
/// A file that has not moved for this long will not arrive any more. Longer
/// than the receiver's own limit, so that it can say what went wrong.
const STALLED: Duration = Duration::from_secs(90);

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    /// Waiting for the other person to accept.
    Asking,
    /// The other device wants a PIN.
    Pin,
    Sending,
    Sent,
    Failed,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SendView {
    pub target: String,
    pub name: String,
    pub phase: Phase,
    pub sent: u64,
    pub total: u64,
    pub wrong_pin: bool,
    pub error: Option<String>,
    /// What the user should know about a transfer that went well.
    pub note: Option<String>,
    /// A text on its own, not files.
    pub message: bool,
}

pub(crate) struct Job {
    number: u64,
    target: String,
    name: String,
    phase: Phase,
    sent: Arc<AtomicU64>,
    total: u64,
    error: Option<String>,
    note: Option<String>,
    message: bool,
    wrong_pin: bool,
    pin: Option<oneshot::Sender<String>>,
    cancel: CancellationToken,
    /// Session and address, once the other device accepted.
    session: Option<(String, String)>,
}

impl Job {
    pub fn is_active(&self) -> bool {
        matches!(self.phase, Phase::Asking | Phase::Pin | Phase::Sending)
    }
    pub fn is_sent(&self) -> bool {
        self.phase == Phase::Sent
    }
    pub fn target_id(&self) -> &str {
        &self.target
    }
    pub fn view(&self) -> SendView {
        SendView {
            target: self.target.clone(),
            name: self.name.clone(),
            phase: self.phase,
            sent: self.sent.load(Relaxed).min(self.total),
            total: self.total,
            wrong_pin: self.wrong_pin,
            error: self.error.clone(),
            note: self.note.clone(),
            message: self.message,
        }
    }
}

pub(crate) struct Source {
    path: PathBuf,
    pub name: String,
    size: u64,
    /// Sent instead of the file at `path`.
    text: Option<String>,
}

impl Source {
    pub fn content(&self) -> FileContent {
        let Some(text) = &self.text else { return FileContent::Path(self.path.clone()) };
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        let _ = tx.try_send(Bytes::copy_from_slice(text.as_bytes()));
        FileContent::Stream(rx)
    }

    /// `preview` puts a short text in the description itself: that is what
    /// makes it a message rather than a file.
    pub fn dto(&self, id: &str, preview: bool) -> FileDto {
        FileDto {
            id: id.into(),
            file_name: self.name.clone(),
            size: self.size,
            file_type: mime(&self.name).into(),
            sha256: None,
            preview: self.text.clone().filter(|text| preview && text.len() <= MAX_TEXT),
            metadata: if self.text.is_some() { None } else { FileMetadata::from_path(&self.path) },
        }
    }
}

impl Node {
    pub fn send(&self, id: &str) -> Result<(), String> {
        let device = self.0.online_devices().into_iter().find(|d| d.device.fingerprint == id).ok_or("That device is no longer nearby.")?;
        let http = best_channel(&device).cloned().ok_or("That device can't be reached.")?;
        let name = clean_name(&device.device.alias);
        if http.protocol != ProtocolType::Https {
            return Err(format!("{name} has encryption turned off. Turn it on in LocalSend's settings there, then try again."));
        }
        let (tray, sent, cancel, number) = {
            let mut state = self.0.state();
            if state.send.as_ref().is_some_and(Job::is_active) {
                return Err("Wait until the current transfer is finished.".into());
            }
            if state.tray.is_empty() {
                return Err("Add files first.".into());
            }
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let (number, sent, cancel) = (NEXT.fetch_add(1, Relaxed), Arc::new(AtomicU64::new(0)), CancellationToken::new());
            state.send = Some(Job {
                number,
                target: id.to_owned(),
                name: name.clone(),
                phase: Phase::Asking,
                sent: sent.clone(),
                total: state.tray.iter().map(|i| i.size).sum(),
                error: None,
                note: None,
                message: matches!(state.tray.as_slice(), [item] if item.message),
                wrong_pin: false,
                pin: None,
                cancel: cancel.clone(),
                session: None,
            });
            (state.tray.clone(), sent, cancel, number)
        };
        self.0.changed();
        let run = Run { inner: self.0.clone(), number, target: id.to_owned(), name, http, sent, cancel };
        tokio::spawn(async move {
            let result = run.run(tray).await;
            let failed = result.is_err();
            run.update(|job| {
                job.phase = if failed { Phase::Failed } else { Phase::Sent };
                job.error = result.as_ref().err().cloned();
                job.note = result.as_ref().ok().and_then(|(_, note)| note.clone());
            });
            if let Ok((what, _)) = result {
                run.inner.add_recent(what, run.name.clone(), true, None);
            }
        });
        Ok(())
    }

    pub fn enter_pin(&self, pin: String) {
        if let Some(waiting) = self.0.state().send.as_mut().and_then(|job| job.pin.take()) {
            let _ = waiting.send(pin);
        }
    }

    pub fn cancel_send(&self) {
        let mut state = self.0.state();
        if state.send.as_ref().is_some_and(Job::is_active) {
            // The task notices and tells the other device.
            state.send.take().unwrap().cancel.cancel();
        }
        drop(state);
        self.0.changed();
    }
}

impl Inner {
    pub(crate) fn send_cancelled_by_peer(&self, ip: &str, session: &str) {
        let mut state = self.state();
        let Some(job) = state.send.as_mut().filter(|job| job.is_active()) else { return };
        if job.session.as_ref().is_some_and(|(s, host)| s == session && host == ip) {
            job.phase = Phase::Failed;
            job.error = Some(format!("{} stopped the transfer.", job.name));
            // The other device already knows.
            job.session = None;
            job.cancel.cancel();
        }
    }
}

struct Run {
    inner: Arc<Inner>,
    number: u64,
    target: String,
    name: String,
    http: HttpChannel,
    sent: Arc<AtomicU64>,
    cancel: CancellationToken,
}

impl Run {
    /// Applies `change` unless the user has moved on or the job has ended.
    fn update(&self, change: impl FnOnce(&mut Job)) {
        if let Some(job) = self.inner.state().send.as_mut().filter(|job| job.number == self.number && job.is_active()) {
            change(job);
        }
        self.inner.changed();
    }

    /// Returns what was sent and anything left out, or what went wrong, in
    /// words for the user.
    async fn run(&self, tray: Vec<TrayItem>) -> Result<(String, Option<String>), String> {
        let name = &self.name;
        // A single folder goes by its own name.
        let folder = match tray.as_slice() {
            [item] if item.folder => Some(clean_name(&item.name)),
            _ => None,
        };
        let (sources, links) = tokio::task::spawn_blocking(move || collect(&tray)).await.map_err(|e| e.to_string())??;
        if sources.is_empty() {
            return Err("There are no files in that folder.".into());
        }
        let offered = sources.len();
        let message = matches!(sources.as_slice(), [source] if source.text.as_ref().is_some_and(|text| text.len() <= MAX_TEXT));
        let total = sources.iter().map(|s| s.size).sum();
        self.update(|job| job.total = total);

        let net = self.inner.net().ok_or("This computer is offline.")?;
        // Pinned: nothing is sent unless this really is the device on the shelf.
        let identity = &self.inner.identity;
        let client =
            LsHttpClientV2::try_new(&identity.key_pem, &identity.cert_pem, Some(self.target.clone()), None).map_err(|e| e.to_string())?;
        let mut by_id = HashMap::new();
        let mut files = HashMap::new();
        for source in sources {
            let id = uuid::Uuid::new_v4().to_string();
            files.insert(id.clone(), source.dto(&id, message));
            by_id.insert(id, source);
        }
        let request = PrepareUploadRequestDtoV2 { info: self.inner.register_dto(net.server.port()), files };

        let mut pin: Option<String> = None;
        let accepted = loop {
            let result = client
                .prepare_upload(self.http.protocol, &self.http.host, self.http.port, None, request.clone(), pin.as_deref(), self.cancel.clone())
                .await;
            match result {
                Ok(result) => match result.response {
                    // A message is part of the request: nothing is left to send.
                    None if message => return Ok(("Message".into(), None)),
                    Some(response) if message && response.files.is_empty() => return Ok(("Message".into(), None)),
                    Some(response) => break response,
                    None => return Err(format!("{name} took none of the files.")),
                },
                Err(ClientError::StatusCode(e)) if e.status == 401 => {
                    let (tx, entered) = oneshot::channel();
                    let wrong = pin.is_some();
                    self.update(|job| {
                        job.phase = Phase::Pin;
                        job.wrong_pin = wrong;
                        job.pin = Some(tx);
                    });
                    pin = tokio::select! {
                        entered = entered => Some(entered.map_err(|_| "Cancelled".to_owned())?),
                        _ = self.cancel.cancelled() => return Err("Cancelled".into()),
                    };
                    self.update(|job| job.phase = Phase::Asking);
                }
                Err(ClientError::StatusCode(e)) => {
                    return Err(match e.status {
                        403 => format!("{name} declined."),
                        409 => format!("{name} is busy with another transfer. Try again when it's finished."),
                        429 => format!("Too many wrong PINs. Restart LocalSend on {name}, then try again."),
                        status => format!("{name} couldn't take the files (error {status})."),
                    });
                }
                Err(e) if e.is_unreachable() => {
                    net.discovery.report_outbound(&self.target, DeviceChannel::Http(self.http.clone()), Err(e.to_string()));
                    return Err(self.why_unreachable(&net.discovery.devices()));
                }
                Err(ClientError::Cancelled) => return Err("Cancelled".into()),
                Err(e) => return Err(format!("Couldn't send to {name}: {e}")),
            }
        };

        let session = accepted.session_id;
        self.update(|job| {
            job.phase = Phase::Sending;
            job.session = Some((session.clone(), self.http.host.clone()));
        });
        // The other person may have picked only some of the files.
        let wanted: Vec<_> = accepted.files.iter().filter_map(|(id, token)| Some((id, token, by_id.get(id)?))).collect();
        let total = wanted.iter().map(|(_, _, s)| s.size).sum();
        self.update(|job| job.total = total);
        let count = wanted.len();
        if count == 0 {
            return Err(format!("{name} took none of the files."));
        }
        let what = match folder {
            Some(folder) if count == offered => folder,
            _ => describe(wanted.iter().map(|(_, _, s)| s.name.as_str())),
        };
        let mut notes = Vec::new();
        if count < offered {
            notes.push(format!("{name} took {count} of {offered} files."));
        }
        if links > 0 {
            notes.push(format!("{links} {} skipped.", if links == 1 { "link was" } else { "links were" }));
        }
        let uploads: Vec<_> = wanted.into_iter().map(|(id, token, source)| self.upload(&client, &session, id, token, source)).collect();
        let mut uploads = futures_util::stream::iter(uploads).buffer_unordered(AT_ONCE);
        let (mut done, mut problem) = (0, None);
        while let Some(result) = uploads.next().await {
            match result {
                Ok(()) => done += 1,
                Err(e) if matches!(e, ClientError::Cancelled) || e.is_unreachable() => {
                    problem = Some(format!("The connection to {name} was lost."));
                    break;
                }
                Err(ClientError::StatusCode(_)) => problem = Some(format!("{name} couldn't save everything.")),
                Err(e) => problem = Some(format!("{name} couldn't save everything: {e}")),
            }
        }
        drop(uploads);
        if done == count {
            return Ok((what, (!notes.is_empty()).then(|| notes.join(" "))));
        }
        // Best effort: without it the other device waits for the rest.
        let _ = tokio::time::timeout(Duration::from_secs(3), client.cancel(self.http.protocol, &self.http.host, self.http.port, &session)).await;
        Err(format!("{} {done} of {count} files arrived.", problem.unwrap_or_default()))
    }

    /// A device that is heard but cannot be reached is nearly always behind its
    /// own firewall. One that has gone quiet is asleep or elsewhere.
    fn why_unreachable(&self, devices: &[StatefulDevice]) -> String {
        let name = &self.name;
        let heard = devices
            .iter()
            .filter(|d| d.device.fingerprint == self.target)
            .flat_map(|d| d.channels.values().filter_map(|c| c.inbound))
            .any(|at| at.elapsed().unwrap_or_default() < self.inner.options.check_every * 4);
        if heard {
            format!("{name} is nearby, but its firewall seems to keep this computer out. On {name}, let Foomp or LocalSend through the firewall. If either computer uses a VPN, turn it off.")
        } else {
            format!("{name} isn't answering. Check that it's awake, on the same network and not using a VPN.")
        }
    }

    async fn upload(&self, client: &LsHttpClientV2, session: &str, id: &str, token: &str, source: &Source) -> Result<(), ClientError> {
        for attempt in 1.. {
            let counted = Arc::new(AtomicU64::new(0));
            let body = {
                let (inner, sent, counted) = (self.inner.clone(), self.sent.clone(), counted.clone());
                let stream = source.content().into_stream().map(move |chunk| {
                    let chunk = chunk?;
                    sent.fetch_add(chunk.len() as u64, Relaxed);
                    counted.fetch_add(chunk.len() as u64, Relaxed);
                    inner.changed();
                    Ok::<_, anyhow::Error>(chunk)
                });
                reqwest::Body::wrap(Exactly { stream, left: source.size })
            };
            let upload = client
                .upload(self.http.protocol, &self.http.host, self.http.port, None, session, id, token, body, self.cancel.clone());
            let result = tokio::select! {
                result = upload => result,
                _ = stalled(&counted, STALLED) => return Err(ClientError::Cancelled),
            };
            match result {
                // 422: the checksum did not match.
                Err(ClientError::StatusCode(e)) if e.status == 422 && attempt < TRIES => {
                    self.sent.fetch_sub(counted.load(Relaxed), Relaxed);
                }
                result => return result,
            }
        }
        unreachable!()
    }
}

/// A file's content with its length stated up front. Without it the end is a
/// separate marker, and roughly one upload in 90,000 never got that far: all of
/// the data had arrived, yet both sides kept waiting.
struct Exactly<S> {
    stream: S,
    left: u64,
}

impl<S: Stream<Item = anyhow::Result<Bytes>> + Unpin> Body for Exactly<S> {
    type Data = Bytes;
    type Error = anyhow::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<anyhow::Result<Frame<Bytes>>>> {
        // A file that grew meanwhile is sent as it was offered.
        if self.left == 0 {
            return Poll::Ready(None);
        }
        Poll::Ready(Some(match ready!(self.stream.poll_next_unpin(cx)) {
            Some(Ok(mut chunk)) => {
                chunk.truncate(self.left.try_into().unwrap_or(usize::MAX));
                self.left -= chunk.len() as u64;
                Ok(Frame::data(chunk))
            }
            Some(Err(e)) => Err(e),
            None => Err(anyhow::anyhow!("a file became shorter while it was being sent")),
        }))
    }

    fn is_end_stream(&self) -> bool {
        self.left == 0
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left)
    }
}

/// Returns once `counted` has not changed for `limit`.
async fn stalled(counted: &AtomicU64, limit: Duration) {
    let mut before = counted.load(Relaxed);
    loop {
        tokio::time::sleep(limit).await;
        let now = counted.load(Relaxed);
        if now == before {
            return;
        }
        before = now;
    }
}

/// Turns the tray into single files. A folder's files are named with the
/// folder in front, which LocalSend recreates on the other side. Also counts
/// the links that were left out.
pub(crate) fn collect(tray: &[TrayItem]) -> Result<(Vec<Source>, usize), String> {
    fn walk(path: &Path, name: String, out: &mut Vec<Source>, links: &mut usize) -> std::io::Result<()> {
        // Links inside a folder are skipped: they can loop or lead elsewhere.
        let mut entries = std::fs::read_dir(path)?.collect::<Result<Vec<_>, _>>()?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let kind = entry.file_type()?;
            let file = entry.file_name().to_string_lossy().into_owned();
            if file == ".DS_Store" || file == "Thumbs.db" {
                continue;
            }
            let name = format!("{name}/{file}");
            if kind.is_dir() {
                walk(&entry.path(), name, out, links)?;
            } else if kind.is_file() {
                out.push(Source { size: entry.metadata()?.len(), path: entry.path(), name, text: None });
            } else if kind.is_symlink() {
                *links += 1;
            }
        }
        Ok(())
    }
    let (mut out, mut links) = (Vec::new(), 0);
    for item in tray {
        let missing = |e| format!("{} can't be read: {e}", item.name);
        if let Some(text) = &item.text {
            out.push(Source { path: PathBuf::new(), name: "Message.txt".into(), size: text.len() as u64, text: Some(text.clone()) });
        } else if item.folder {
            walk(&item.path, item.name.clone(), &mut out, &mut links).map_err(missing)?;
        } else {
            std::fs::File::open(&item.path).map_err(missing)?;
            let size = std::fs::metadata(&item.path).map_err(missing)?.len();
            out.push(Source { path: item.path.clone(), name: item.name.clone(), size, text: None });
        }
    }
    Ok((out, links))
}

/// LocalSend picks an icon and, on phones, the photo library from this.
fn mime(name: &str) -> &'static str {
    let extension = Path::new(name).extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    match extension.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "apk" => "application/vnd.android.package-archive",
        "txt" | "md" => "text/plain",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn sent(chunks: &[&'static str], size: u64) -> Result<String, String> {
        let chunks: Vec<anyhow::Result<Bytes>> = chunks.iter().map(|c| Ok(Bytes::from_static(c.as_bytes()))).collect();
        let mut body = Exactly { stream: futures_util::stream::iter(chunks), left: size };
        assert_eq!(body.size_hint().exact(), Some(size));
        let mut out = String::new();
        while let Some(frame) = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {
            out += std::str::from_utf8(&frame.map_err(|e| e.to_string())?.into_data().unwrap()).unwrap();
        }
        assert!(body.is_end_stream());
        Ok(out)
    }

    #[tokio::test]
    async fn a_file_is_sent_at_the_size_offered() {
        assert_eq!(sent(&["hel", "lo"], 5).await.unwrap(), "hello");
        assert_eq!(sent(&[], 0).await.unwrap(), "");
        assert_eq!(sent(&["hel", "lo and more", "!"], 5).await.unwrap(), "hello", "it grew");
        assert!(sent(&["hel"], 5).await.unwrap_err().contains("shorter"));
    }

    #[tokio::test]
    async fn only_a_file_that_stops_moving_is_given_up() {
        let counted = AtomicU64::new(0);
        let limit = Duration::from_millis(400);
        let moving = async {
            for _ in 0..12 {
                tokio::time::sleep(Duration::from_millis(50)).await;
                counted.fetch_add(1, Relaxed);
            }
        };
        tokio::select! {
            _ = stalled(&counted, limit) => panic!("given up while moving"),
            _ = moving => {}
        }
        tokio::time::timeout(limit * 10, stalled(&counted, limit)).await.expect("given up once still");
    }
}
