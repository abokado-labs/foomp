//! Receiving files, after the user has said yes.

use crate::{Inner, Node, clean_name, describe, kind, store};
use localsend::http::client::LsHttpClientV2;
use localsend::http::server::common::save::FileUploadTarget;
use localsend::http::server::v2::{PrepareUploadDecisionV2, ServerEventV2, SessionEndReasonV2};
use localsend::model::discovery::ProtocolType;
use localsend::model::transfer::FileDto;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, oneshot};
use tokio_util::bytes::Bytes;
use tokio_util::sync::CancellationToken;

/// A transfer with no new data for this long has lost its sender.
const STALLED: Duration = Duration::from_secs(60);
/// Longer texts are offered as a file. The same limit as LocalSend's own.
pub(crate) const MAX_TEXT: usize = 16 * 1024;
/// Messages kept while others are still unread.
const MAX_UNREAD: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    Asking,
    Receiving,
    Done,
    Failed,
    /// A text message, shown rather than saved.
    Text,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IncomingView {
    /// Changes with every request, so an answer cannot go to a newer one.
    pub id: String,
    pub name: String,
    pub kind: &'static str,
    pub what: String,
    pub phase: Phase,
    pub got: u64,
    pub total: u64,
    pub text: Option<String>,
    /// The message, when it is nothing but one web address.
    pub link: Option<String>,
    /// Accepted without asking.
    pub trusted: bool,
    pub error: Option<String>,
    pub path: Option<PathBuf>,
    /// Where the files go, once accepted.
    pub save_dir: Option<PathBuf>,
}

#[derive(PartialEq)]
enum Status {
    Waiting,
    Writing,
    Saved(PathBuf),
    Failed,
}

struct File {
    name: String,
    size: u64,
    got: u64,
    status: Status,
}

pub(crate) struct Incoming {
    session: String,
    sender: String,
    name: String,
    kind: &'static str,
    host: String,
    port: u16,
    phase: Phase,
    files: HashMap<String, File>,
    decision: Option<oneshot::Sender<PrepareUploadDecisionV2>>,
    ended: Option<SessionEndReasonV2>,
    last_data: Instant,
    text: Option<String>,
    trusted: bool,
    error: Option<String>,
    /// Fixed when accepted: changing the setting must not split a transfer.
    save_dir: Option<PathBuf>,
    /// What this transfer's folders are called here. See [`store::reserve`].
    folders: Arc<Mutex<HashMap<String, String>>>,
    /// Ends all writing. The engine itself lets running uploads finish.
    stop: CancellationToken,
}

impl Incoming {
    pub fn is_active(&self) -> bool {
        matches!(self.phase, Phase::Asking | Phase::Receiving)
    }

    /// Just dropping the question would look like a fault to the sender.
    fn decline(&mut self) {
        if let Some(decision) = self.decision.take() {
            let _ = decision.send(PrepareUploadDecisionV2::Decline);
        }
    }

    pub fn is_unread(&self) -> bool {
        self.phase == Phase::Text
    }

    fn saved(&self) -> Vec<&PathBuf> {
        self.files.values().filter_map(|f| if let Status::Saved(path) = &f.status { Some(path) } else { None }).collect()
    }

    /// The saved file, or the folder that holds all of them.
    fn path(&self) -> Option<PathBuf> {
        let saved = self.saved();
        let mut common = (*saved.first()?).clone();
        while !saved.iter().all(|path| path.starts_with(&common)) {
            common.pop();
        }
        Some(common)
    }

    pub fn view(&self) -> IncomingView {
        IncomingView {
            id: self.session.clone(),
            name: self.name.clone(),
            kind: self.kind,
            what: describe(self.files.values().map(|f| f.name.as_str())),
            phase: self.phase,
            got: self.files.values().map(|f| f.got.min(f.size)).sum(),
            total: self.files.values().map(|f| f.size).sum(),
            text: self.text.clone(),
            link: self.text.as_deref().and_then(link_of),
            trusted: self.trusted,
            error: self.error.clone(),
            path: self.path(),
            save_dir: self.save_dir.clone(),
        }
    }
}

impl Node {
    /// The user's answer to a request. `always` also accepts this device's
    /// later requests.
    pub fn answer(&self, id: &str, accept: bool, always: bool) {
        let trust = {
            let mut state = self.0.state();
            let Some(incoming) = state.incoming.as_ref().filter(|i| i.session == id && i.phase == Phase::Asking) else { return };
            let trust = (accept && always).then(|| (incoming.sender.clone(), incoming.name.clone()));
            if !accept {
                state.incoming.take().unwrap().decline();
                state.show_unread();
            }
            trust
        };
        if accept {
            self.0.accept(id);
        }
        if let Some((sender, name)) = trust {
            self.0.trust(sender, name);
        }
        self.0.changed();
    }

    /// Closes the panel. A transfer that is still running is stopped.
    /// Does nothing when `id` has already made way for something newer.
    pub fn close_incoming(&self, id: &str) {
        let closed = {
            let mut state = self.0.state();
            let closed = state.incoming.take_if(|i| i.session == id);
            state.show_unread();
            closed
        };
        if let Some(mut incoming) = closed {
            incoming.decline();
            if incoming.phase == Phase::Receiving {
                self.0.clone().stop_receiving(incoming);
            }
        }
        self.0.changed();
    }
}

impl Inner {
    fn accept(self: &Arc<Self>, id: &str) {
        let mut state = self.state();
        let save_dir = state.settings().save_dir.clone();
        let Some(incoming) = state.incoming.as_mut().filter(|i| i.session == id) else { return };
        if let Err(e) = std::fs::create_dir_all(&save_dir) {
            incoming.decline();
            incoming.phase = Phase::Failed;
            incoming.error = Some(format!("{} isn't available: {e}. Choose another folder in Settings.", save_dir.display()));
            return;
        }
        let all: HashSet<String> = incoming.files.keys().cloned().collect();
        incoming.save_dir = Some(save_dir);
        incoming.phase = Phase::Receiving;
        incoming.last_data = Instant::now();
        let answered = incoming.decision.take().is_some_and(|d| d.send(PrepareUploadDecisionV2::Accept(all)).is_ok());
        if !answered {
            incoming.phase = Phase::Failed;
            incoming.error = Some(format!("{} is no longer waiting.", incoming.name));
        }
    }

    pub(crate) fn receive_event(self: &Arc<Self>, event: ServerEventV2) {
        match event {
            ServerEventV2::PrepareUpload { session_id, ip, info, sender_fingerprint, files, decision_tx } => {
                // Without a certificate there is no telling who is asking.
                let Some(sender) = sender_fingerprint else {
                    let _ = decision_tx.send(PrepareUploadDecisionV2::Decline);
                    return;
                };
                // The sizes come from the sender; a sum that wraps around would
                // show the user a small number.
                if files.values().try_fold(0u64, |sum, f| sum.checked_add(f.size)).is_none() {
                    let _ = decision_tx.send(PrepareUploadDecisionV2::Decline);
                    return;
                }
                let text = text_of(&files);
                let mut incoming = Incoming {
                    session: session_id.clone(),
                    sender: sender.clone(),
                    name: match clean_name(&info.alias) {
                        name if name.is_empty() => "A device without a name".into(),
                        name => name,
                    },
                    kind: kind(info.device_model.as_deref(), info.device_type.as_ref()),
                    host: ip.to_string(),
                    port: info.port,
                    phase: Phase::Asking,
                    files: files.into_iter().map(|(id, f)| (id, File { name: f.file_name, size: f.size, got: 0, status: Status::Waiting })).collect(),
                    decision: Some(decision_tx),
                    ended: None,
                    last_data: Instant::now(),
                    text: None,
                    trusted: false,
                    error: None,
                    save_dir: None,
                    folders: Arc::default(),
                    stop: CancellationToken::new(),
                };
                if text.is_some() {
                    let mut state = self.state();
                    if state.unread.len() >= MAX_UNREAD {
                        incoming.decline();
                        return;
                    }
                    // The message came with the request: nothing to upload.
                    let _ = incoming.decision.take().unwrap().send(PrepareUploadDecisionV2::Accept(HashSet::new()));
                    incoming.phase = Phase::Text;
                    incoming.text = text;
                    state.unread.push_back(incoming);
                    if !state.incoming.as_ref().is_some_and(|i| i.is_active() || i.is_unread()) {
                        state.incoming = None;
                        state.show_unread();
                    }
                    return;
                }
                let trusted = {
                    let mut state = self.state();
                    incoming.trusted = state.settings().trusted.iter().any(|t| t.id == sender);
                    let trusted = incoming.trusted;
                    if let Some(unread) = state.incoming.replace(incoming).filter(Incoming::is_unread) {
                        state.unread.push_front(unread);
                    }
                    trusted
                };
                if trusted {
                    self.accept(&session_id);
                }
            }
            ServerEventV2::PrepareUploadAborted { session_id } => {
                let mut state = self.state();
                if state.incoming.as_ref().is_some_and(|i| i.session == session_id && i.is_active()) {
                    state.incoming = None;
                    state.show_unread();
                }
            }
            ServerEventV2::FileUpload { session_id, file_id, file, target_tx } => self.receive_file(session_id, file_id, file, target_tx),
            ServerEventV2::SessionEnd { session_id, reason } => {
                self.with_session(&session_id, |incoming| {
                    incoming.ended = Some(reason);
                    if matches!(reason, SessionEndReasonV2::Cancelled) {
                        incoming.stop.cancel();
                    }
                });
                self.finish_receive(&session_id);
            }
            _ => {}
        }
    }

    fn with_session(&self, session: &str, change: impl FnOnce(&mut Incoming)) -> bool {
        let mut state = self.state();
        let incoming = state.incoming.as_mut().filter(|i| i.session == session && i.phase == Phase::Receiving);
        let found = incoming.is_some();
        incoming.map(change);
        found
    }

    fn receive_file(self: &Arc<Self>, session: String, id: String, file: FileDto, target_tx: oneshot::Sender<FileUploadTarget>) {
        let mut place = None;
        self.with_session(&session, |i| {
            i.last_data = Instant::now();
            // Also when the sender tries again after a damaged upload.
            if let Some(f) = i.files.get_mut(&id) {
                f.got = 0;
                f.status = Status::Writing;
            }
            place = i.save_dir.clone().map(|dir| (dir, i.folders.clone(), i.stop.clone()));
        });
        // Dropping `target_tx` tells the sender that saving failed.
        let Some((save_dir, folders, stop)) = place else { return };
        let path = match store::reserve(&save_dir, &file.file_name, &mut folders.lock().unwrap()) {
            Ok(path) => path,
            Err(e) => {
                self.with_session(&session, |i| {
                    i.error = Some(format!("{e:#}"));
                    if let Some(f) = i.files.get_mut(&id) {
                        f.status = Status::Failed;
                    }
                });
                return;
            }
        };
        let (binary_tx, chunks) = mpsc::channel(16);
        let (result_tx, result_rx) = oneshot::channel();
        let _ = target_tx.send(FileUploadTarget::Stream { binary_tx, result_rx });
        let inner = self.clone();
        tokio::spawn(async move {
            let progress = |got| {
                inner.with_session(&session, |i| {
                    i.last_data = Instant::now();
                    if let Some(f) = i.files.get_mut(&id) {
                        f.got = got;
                    }
                });
                inner.changed();
            };
            // First, because on Windows marking a file changes its date.
            store::mark_downloaded(&path);
            // Leaving `write` drops `chunks`, which makes the engine hang up.
            let result = tokio::select! {
                biased;
                _ = stop.cancelled() => Err(Some("The transfer was stopped".to_owned())),
                result = write(&path, &file, chunks, progress) => result,
            };
            let saved = matches!(result, Ok(true));
            let wanted = inner.with_session(&session, |i| {
                i.last_data = Instant::now();
                if let Some(f) = i.files.get_mut(&id) {
                    f.got = if saved { f.size } else { 0 };
                    f.status = if saved { Status::Saved(path.clone()) } else { Status::Failed };
                }
                if !saved {
                    i.error = match &result {
                        Err(why) => why.clone(),
                        Ok(_) => Some("A file was damaged on the way".into()),
                    };
                }
            });
            // Half a file is worse than none.
            if !saved || !wanted {
                // No other file can be placed in these folders meanwhile.
                let _placing = folders.lock().unwrap();
                let _ = std::fs::remove_file(&path);
                // All of them were made for this transfer. This fails, as it
                // should, for one that still holds something.
                let root = save_dir.canonicalize().unwrap_or_default();
                for folder in path.ancestors().skip(1).take_while(|folder| *folder != root && folder.starts_with(&root)) {
                    if std::fs::remove_dir(folder).is_err() {
                        break;
                    }
                }
            }
            // Only now may the sender hear that it arrived. A damaged file is
            // reported as fine: the engine then finds the damage itself and
            // answers so that the sender tries again.
            let _ = result_tx.send(match result {
                Ok(_) if wanted => Ok(()),
                Ok(_) => Err("The transfer was stopped".into()),
                Err(why) => Err(why.unwrap_or_default()),
            });
            inner.finish_receive(&session);
            inner.changed();
        });
    }

    /// Shows the result once the session has ended and every file that was
    /// being written has reported back; the two can arrive in either order.
    fn finish_receive(&self, session: &str) {
        let recent = {
            let mut state = self.state();
            let Some(incoming) = state.incoming.as_mut().filter(|i| i.session == session && i.phase == Phase::Receiving) else { return };
            let Some(reason) = incoming.ended else { return };
            if incoming.files.values().any(|f| f.status == Status::Writing) {
                return;
            }
            let (saved, count) = (incoming.saved().len(), incoming.files.len());
            if saved == count {
                incoming.phase = Phase::Done;
                incoming.error = None;
            } else {
                let why = match (reason, incoming.error.take()) {
                    (SessionEndReasonV2::Cancelled, _) => format!("{} stopped the transfer.", incoming.name),
                    (_, Some(error)) => format!("{error}."),
                    _ => format!("{} stopped sending.", incoming.name),
                };
                incoming.phase = Phase::Failed;
                incoming.error = Some(format!("{why} {saved} of {count} files were saved."));
            }
            let what = describe(incoming.files.values().filter(|f| matches!(f.status, Status::Saved(_))).map(|f| f.name.as_str()));
            (saved > 0).then(|| (what, incoming.name.clone(), incoming.path()))
        };
        if let Some((what, name, path)) = recent {
            self.add_recent(what, name, false, path);
        }
    }

    pub(crate) fn give_up_stalled_receive(self: &Arc<Self>) {
        let stalled = |i: &Incoming| i.phase == Phase::Receiving && i.last_data.elapsed() > STALLED;
        let session = self.state().incoming.as_ref().filter(|i| stalled(i)).map(|i| i.session.clone());
        let Some(session) = session else { return };
        self.with_session(&session, |i| {
            for f in i.files.values_mut().filter(|f| f.status == Status::Writing) {
                f.status = Status::Failed;
            }
            i.stop.cancel();
            i.error = Some("The connection was lost".into());
            i.ended = Some(SessionEndReasonV2::Finished);
        });
        self.finish_receive(&session);
        if let Some(net) = self.net() {
            tokio::spawn(async move { net.server.cancel_v2_session(&session).await });
        }
        self.changed();
    }

    fn stop_receiving(self: Arc<Self>, incoming: Incoming) {
        tokio::spawn(async move {
            // The sender hears it first: cut off without a word, it could only
            // report a fault. One that doesn't listen is cut off all the same.
            let identity = &self.identity;
            let timeout = Some(Duration::from_secs(2));
            if let Ok(client) = LsHttpClientV2::try_new(&identity.key_pem, &identity.cert_pem, Some(incoming.sender), timeout) {
                let _ = client.cancel(ProtocolType::Https, &incoming.host, incoming.port, &incoming.session).await;
            }
            incoming.stop.cancel();
            if let Some(net) = self.net() {
                net.server.cancel_v2_session(&incoming.session).await;
            }
        });
    }
}

/// Writes an upload to `path`. False when it does not match its checksum, an
/// error without a text when the sender stopped halfway.
async fn write(path: &Path, file: &FileDto, mut chunks: mpsc::Receiver<Bytes>, progress: impl Fn(u64)) -> Result<bool, Option<String>> {
    let failed = |e: std::io::Error| Some(format!("{} can't be written: {e}", path.display()));
    let out = tokio::fs::File::options().write(true).open(path).await.map_err(failed)?;
    let mut out = tokio::io::BufWriter::with_capacity(1 << 20, out);
    let mut hasher = file.sha256.is_some().then(Sha256::new);
    let mut got = 0;
    while let Some(chunk) = chunks.recv().await {
        got += chunk.len() as u64;
        if got > file.size {
            return Err(Some("More data came than was announced".into()));
        }
        if let Some(hasher) = &mut hasher {
            hasher.update(&chunk);
        }
        out.write_all(&chunk).await.map_err(failed)?;
        progress(got);
    }
    out.flush().await.map_err(failed)?;
    if got != file.size {
        return Err(None);
    }
    if let Some(metadata) = &file.metadata {
        let mut times = std::fs::FileTimes::new();
        if let Some(modified) = metadata.modified_time() {
            times = times.set_modified(modified);
        }
        if let Some(accessed) = metadata.accessed_time() {
            times = times.set_accessed(accessed);
        }
        // Not every disk can store them.
        let _ = out.into_inner().into_std().await.set_times(times);
    }
    let sum = hasher.map(|h| h.finalize().iter().map(|byte| format!("{byte:02x}")).collect::<String>());
    Ok(sum.is_none_or(|sum| file.sha256.as_ref().is_some_and(|wanted| wanted.eq_ignore_ascii_case(&sum))))
}

/// LocalSend sends a message as one text file whose content is already in the
/// request.
fn text_of(files: &HashMap<String, FileDto>) -> Option<String> {
    let mut all = files.values();
    let (Some(file), None) = (all.next(), all.next()) else { return None };
    let is_text = file.file_type == "text" || file.file_type.starts_with("text/");
    file.preview.clone().filter(|text| is_text && file.size <= MAX_TEXT as u64 && text.len() <= MAX_TEXT)
}

/// Only a plain web address, in characters that cannot pass for others: what
/// is shown is what opens.
fn link_of(text: &str) -> Option<String> {
    let text = text.trim();
    let rest = text.strip_prefix("https://").or_else(|| text.strip_prefix("http://"))?;
    let host = rest.split(['/', '?', '#']).next()?.to_ascii_lowercase();
    // "https://bank.com@evil.com" leads to evil.com, and "xn--" and "%" can
    // stand for letters that look like others.
    let plain = |c: char| c.is_ascii_alphanumeric() || ".-:[]".contains(c);
    let honest = !host.is_empty() && host.chars().all(plain) && !host.contains("xn--");
    (honest && text.len() <= 2000 && text.chars().all(|c| c.is_ascii_graphic() && c != '\\')).then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::link_of;

    #[test]
    fn only_a_plain_web_address_can_be_opened() {
        assert_eq!(link_of(" https://foomp.app/a?b=1#c\n").as_deref(), Some("https://foomp.app/a?b=1#c"));
        for text in ["look: https://a.b", "file:///etc/passwd", "javascript:alert(1)", "https://bank.com@evil.com", "https://", "https://аpple.com", "https://xn--pple-43d.com", "https://XN--PPLE-43D.com", "https://%D0%B0pple.com", "https:\\\\a.b", "https://a.b/\u{202e}gpj"] {
            assert_eq!(link_of(text), None, "{text:?}");
        }
    }
}
