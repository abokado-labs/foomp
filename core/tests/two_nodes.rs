//! Two copies of the app exchanging files over loopback. Each test uses its
//! own multicast port, so no real device on the network sees any of it.

use localsend::crypto::cert::generate_self_signed;
use localsend::http::client::{ClientError, LsHttpClientV2};
use localsend::http::dto_v2::{PrepareUploadRequestDtoV2, PrepareUploadResponseDtoV2, RegisterDtoV2};
use localsend::model::discovery::ProtocolType;
use localsend::model::transfer::FileDto;
use localsend::reqwest;
use foomp_core::{Node, Options, Snapshot};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Duration;
use tempfile::TempDir;

struct Side {
    node: Node,
    home: TempDir,
}

impl Side {
    async fn new(name: &str, port: u16) -> Self {
        let home = tempfile::tempdir().unwrap();
        let node = start(name, home.path(), port).await;
        Self { node, home }
    }
    fn inbox(&self) -> PathBuf {
        self.home.path().join("in")
    }
    fn file(&self, name: &str, content: &[u8]) -> PathBuf {
        let path = self.home.path().join("out").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        path
    }
    fn phase(&self) -> String {
        json(self.node.snapshot())["send"]["phase"].as_str().unwrap_or("none").into()
    }
    fn incoming(&self) -> String {
        json(self.node.snapshot())["incoming"]["phase"].as_str().unwrap_or("none").into()
    }
    fn answer(&self, accept: bool, always: bool) {
        self.node.answer(&self.node.snapshot().incoming.unwrap().id, accept, always);
    }
    fn close(&self) {
        self.node.close_incoming(&self.node.snapshot().incoming.unwrap().id);
    }
    fn send_error(&self) -> String {
        self.node.snapshot().send.unwrap().error.unwrap()
    }
}

fn json(s: Snapshot) -> serde_json::Value {
    serde_json::to_value(s).unwrap()
}

async fn start(name: &str, home: &Path, port: u16) -> Node {
    let mut options = Options::new(home.join("data"), name.into(), home.join("in"));
    options.multicast_port = port;
    options.http_port = 0;
    options.check_every = Duration::from_millis(600);
    Node::start(options, |_| {}).await.unwrap()
}

async fn until(what: &str, check: impl Fn() -> bool) {
    for _ in 0..1500 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out: {what}");
}

/// A sender and a receiver that have found each other.
async fn pair() -> (Side, Side, String) {
    static PORT: AtomicU16 = AtomicU16::new(0);
    let port = 41000 + (std::process::id() % 2000) as u16 * 10 + PORT.fetch_add(1, Ordering::Relaxed);
    let (a, b) = (Side::new("Sender", port).await, Side::new("Receiver", port).await);
    until("devices find each other", || !a.node.snapshot().devices.is_empty() && !b.node.snapshot().devices.is_empty()).await;
    let found = a.node.snapshot().devices[0].clone();
    assert_eq!(found.name, "Receiver");
    (a, b, found.id)
}

#[tokio::test(flavor = "multi_thread")]
async fn files_and_folders_arrive_identical() {
    let (a, b, id) = pair().await;
    let big: Vec<u8> = (0..20_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
    let paths = vec![a.file("big.nef", &big), a.file("empty.txt", b""), a.file("Noël 写真.txt", b"hi"), a.home.path().join("out/Trip")];
    a.file("Trip/day 1/x.txt", b"one");
    a.file("Trip/y.txt", b"two");
    std::fs::create_dir_all(b.inbox()).unwrap();
    std::fs::write(b.inbox().join("empty.txt"), "already here").unwrap();
    a.node.add_files(paths);
    a.node.send(&id).unwrap();
    until("request", || b.incoming() == "asking").await;
    assert_eq!(b.node.snapshot().incoming.unwrap().what, "5 files");
    assert!(std::fs::read_dir(b.inbox()).unwrap().count() == 1, "nothing is saved before the answer");
    b.answer(true, false);
    until("sent", || a.phase() == "sent").await;
    until("done", || b.incoming() == "done").await;
    let read = |name: &str| std::fs::read(b.inbox().join(name)).unwrap();
    assert!(read("big.nef") == big);
    assert_eq!(read("empty.txt"), b"already here");
    assert_eq!(read("empty (2).txt"), b"");
    assert_eq!(read("Noël 写真.txt"), b"hi");
    assert_eq!(read("Trip/day 1/x.txt"), b"one");
    assert_eq!(read("Trip/y.txt"), b"two");
    let (sent, got) = (a.node.snapshot(), b.node.snapshot());
    assert!(sent.recent[0].sent && !got.recent[0].sent);
    assert_eq!(got.recent[0].path.as_deref(), Some(b.inbox().canonicalize().unwrap().as_path()));
    let send = sent.send.unwrap();
    assert_eq!(send.sent, send.total);
}

#[tokio::test(flavor = "multi_thread")]
async fn declining_and_trusting() {
    let (a, b, id) = pair().await;
    a.node.add_files(vec![a.file("a.txt", b"a")]);
    a.node.send(&id).unwrap();
    until("request", || b.incoming() == "asking").await;
    b.answer(false, true);
    until("failed", || a.phase() == "failed").await;
    assert_eq!(a.send_error(), "Receiver declined.");
    assert!(!b.inbox().exists());
    assert!(b.node.snapshot().settings.trusted.is_empty(), "declining never trusts");

    a.node.send(&id).unwrap();
    until("request", || b.incoming() == "asking").await;
    b.answer(true, true);
    until("sent", || a.phase() == "sent").await;
    until("done", || b.incoming() == "done").await;
    a.node.send(&id).unwrap();
    until("sent without asking", || b.inbox().join("a (2).txt").exists() && a.phase() == "sent").await;

    let sender = b.node.snapshot().settings.trusted[0].id.clone();
    until("done", || b.incoming() == "done").await;
    b.node.stop_trusting(&sender);
    a.node.send(&id).unwrap();
    until("asks again", || b.incoming() == "asking").await;
    // The sender giving up withdraws the question.
    a.node.cancel_send();
    until("withdrawn", || b.incoming() == "none").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pin_is_required() {
    let (a, b, id) = pair().await;
    b.node.change_settings("Receiver".into(), Some("4821".into())).await.unwrap();
    // The server is on a new port now.
    until("found again", || a.node.snapshot().devices.len() == 1).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    a.node.add_files(vec![a.file("a.txt", b"a")]);
    a.node.send(&id).unwrap();
    until("pin", || a.phase() == "pin").await;
    assert!(!a.node.snapshot().send.unwrap().wrong_pin);
    a.node.enter_pin("0000".into());
    until("wrong pin", || a.phase() == "pin" && a.node.snapshot().send.unwrap().wrong_pin).await;
    assert_eq!(b.incoming(), "none");
    a.node.enter_pin("4821".into());
    until("request", || b.incoming() == "asking").await;
    b.answer(true, false);
    until("sent", || a.phase() == "sent").await;
}

/// Large but empty, so it takes a moment to send without filling the disk
/// beforehand.
fn slow_file(side: &Side) -> PathBuf {
    let path = side.file("slow.bin", b"");
    std::fs::File::options().write(true).open(&path).unwrap().set_len(3_000_000_000).unwrap();
    path
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_from_either_side_leaves_no_half_file() {
    let (a, b, id) = pair().await;
    a.node.add_files(vec![slow_file(&a)]);
    a.node.send(&id).unwrap();
    until("request", || b.incoming() == "asking").await;
    b.answer(true, false);
    until("moving", || a.node.snapshot().send.is_some_and(|s| s.sent > 0)).await;
    a.node.cancel_send();
    until("receiver told", || b.incoming() == "failed").await;
    let error = b.node.snapshot().incoming.unwrap().error.unwrap();
    assert!(error.contains("Sender stopped"), "{error}");
    until("half file removed", || std::fs::read_dir(b.inbox()).unwrap().count() == 0).await;

    b.close();
    a.node.send(&id).unwrap();
    until("request", || b.incoming() == "asking").await;
    b.answer(true, false);
    until("moving", || b.node.snapshot().incoming.is_some_and(|i| i.got > 0)).await;
    b.close();
    until("sender told", || a.phase() == "failed").await;
    assert!(a.send_error().contains("Receiver stopped"), "{}", a.send_error());
    until("half file removed", || std::fs::read_dir(b.inbox()).unwrap().count() == 0).await;
    assert!(a.node.snapshot().recent.is_empty() && b.node.snapshot().recent.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn devices_come_and_go_and_settings_last() {
    let (a, b, id) = pair().await;
    b.node.change_settings("  Renamed\n ".into(), None).await.unwrap();
    until("new name", || a.node.snapshot().devices.iter().any(|d| d.name == "Renamed" && d.id == id)).await;
    assert!(b.node.change_settings("  ".into(), None).await.is_err());
    b.node.shutdown().await;
    until("gone", || a.node.snapshot().devices.is_empty()).await;
    assert!(a.node.send(&id).is_err());

    let again = start("ignored", b.home.path(), 40999).await;
    assert_eq!(again.snapshot().settings.name, "Renamed");
}

/// Name, size, checksum and message text of an offered file.
type Offer<'a> = (&'a str, u64, Option<&'a str>, Option<&'a str>);

/// A sender that breaks the rules: the app's own never would.
struct Rogue {
    client: LsHttpClientV2,
    port: u16,
    info: RegisterDtoV2,
}

impl Rogue {
    fn new(target: &Side) -> Self {
        let cert = generate_self_signed().unwrap();
        let client = LsHttpClientV2::try_new(&cert.private_key_pem, &cert.certificate_pem, None, None).unwrap();
        let info = RegisterDtoV2 {
            alias: "Rogue".into(),
            version: "2.1".into(),
            device_model: None,
            device_type: None,
            fingerprint: cert.fingerprint,
            port: 1,
            protocol: ProtocolType::Https,
            download: false,
        };
        Self { client, port: target.node.port().unwrap(), info }
    }
    async fn offer(&self, files: &[Offer<'_>]) -> Result<Option<PrepareUploadResponseDtoV2>, ClientError> {
        let file = |(i, (name, size, sha256, text)): (usize, &Offer<'_>)| {
            let id = i.to_string();
            let file = FileDto {
                id: id.clone(),
                file_name: (*name).into(),
                size: *size,
                file_type: "text/plain".into(),
                sha256: sha256.map(Into::into),
                preview: text.map(Into::into),
                metadata: None,
            };
            (id, file)
        };
        let request = PrepareUploadRequestDtoV2 { info: self.info.clone(), files: files.iter().enumerate().map(file).collect() };
        let result = self.client.prepare_upload(ProtocolType::Https, "127.0.0.1", self.port, None, request, None, Default::default()).await;
        result.map(|r| r.response)
    }
    async fn upload(&self, accepted: &PrepareUploadResponseDtoV2, id: &str, body: reqwest::Body) -> Result<(), ClientError> {
        let token = &accepted.files[id];
        self.client.upload(ProtocolType::Https, "127.0.0.1", self.port, None, &accepted.session_id, id, token, body, Default::default()).await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sender_cannot_hide_the_size() {
    let (_a, b, _) = pair().await;
    let rogue = Rogue::new(&b);
    assert!(rogue.offer(&[("a", u64::MAX, None, None), ("b", 5_000_001, None, None)]).await.is_err());
    assert_eq!(b.incoming(), "none");
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_stops_a_sender_that_ignores_it() {
    let (_a, b, _) = pair().await;
    let rogue = Rogue::new(&b);
    let (accepted, _) = tokio::join!(rogue.offer(&[("Trip/big.bin", 1 << 40, None, None)]), async {
        until("request", || b.incoming() == "asking").await;
        assert_eq!(b.node.snapshot().incoming.unwrap().what, "Trip/big.bin", "the folder is shown");
        b.answer(true, false);
    });
    let accepted = accepted.unwrap().unwrap();
    // Slow and endless.
    let body = futures_util::stream::unfold((), |()| async {
        tokio::time::sleep(Duration::from_millis(5)).await;
        Some((Ok::<_, std::io::Error>(vec![7u8; 100_000]), ()))
    });
    let (result, _) = tokio::join!(tokio::time::timeout(Duration::from_secs(10), rogue.upload(&accepted, "0", reqwest::Body::wrap_stream(body))), async {
        until("moving", || b.node.snapshot().incoming.is_some_and(|i| i.got > 0)).await;
        b.close();
    });
    assert!(result.expect("the upload is cut off").is_err());
    until("nothing left", || std::fs::read_dir(b.inbox()).unwrap().count() == 0).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_damaged_file_is_sent_again() {
    let (_a, b, _) = pair().await;
    let rogue = Rogue::new(&b);
    let sum = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
    let files = [("a.txt", 5, Some(sum), None)];
    let (accepted, _) = tokio::join!(rogue.offer(&files), async {
        until("request", || b.incoming() == "asking").await;
        b.answer(true, false);
    });
    let accepted = accepted.unwrap().unwrap();
    let Err(ClientError::StatusCode(e)) = rogue.upload(&accepted, "0", "hellO".into()).await else { panic!("damage went unnoticed") };
    assert_eq!(e.status, 422);
    assert_eq!(std::fs::read_dir(b.inbox()).unwrap().count(), 0);
    rogue.upload(&accepted, "0", "hello".into()).await.unwrap();
    until("done", || b.incoming() == "done").await;
    assert_eq!(std::fs::read(b.inbox().join("a.txt")).unwrap(), b"hello");
}

#[tokio::test(flavor = "multi_thread")]
async fn messages_wait_for_each_other() {
    let (_a, b, _) = pair().await;
    let rogue = Rogue::new(&b);
    let text = || b.node.snapshot().incoming.and_then(|i| i.text);
    for message in ["one", "two"] {
        assert!(rogue.offer(&[("m.txt", 3, None, Some(message))]).await.unwrap().is_none());
    }
    assert_eq!(text().as_deref(), Some("one"));
    let first = b.node.snapshot().incoming.unwrap().id;
    // A request for files comes first, and gives way to the message again.
    let (declined, _) = tokio::join!(rogue.offer(&[("a.txt", 5, None, None)]), async {
        until("request", || b.incoming() == "asking").await;
        b.node.close_incoming(&first);
        assert_eq!(b.incoming(), "asking", "closing something older does nothing");
        b.answer(false, false);
    });
    assert!(declined.is_err());
    assert_eq!(text().as_deref(), Some("one"));
    b.close();
    assert_eq!(text().as_deref(), Some("two"));
    b.close();
    assert_eq!(b.incoming(), "none");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn folders_do_not_merge_and_skipped_links_are_mentioned() {
    let (a, b, id) = pair().await;
    a.file("Trip/x.txt", b"new");
    std::os::unix::fs::symlink("/etc", a.home.path().join("out/Trip/link")).unwrap();
    std::fs::create_dir_all(b.inbox().join("Trip")).unwrap();
    a.node.add_files(vec![a.home.path().join("out/Trip")]);
    a.node.send(&id).unwrap();
    until("request", || b.incoming() == "asking").await;
    b.answer(true, false);
    b.node.change_save_dir(b.home.path().join("elsewhere"));
    until("sent", || a.phase() == "sent").await;
    assert_eq!(a.node.snapshot().send.unwrap().note.as_deref(), Some("1 link was skipped."));
    assert_eq!(a.node.snapshot().recent[0].what, "Trip");
    assert_eq!(std::fs::read(b.inbox().join("Trip (2)/x.txt")).unwrap(), b"new");
    assert_eq!(std::fs::read_dir(b.inbox().join("Trip")).unwrap().count(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_save_stays_visible() {
    let (a, b, id) = pair().await;
    // A folder in its place keeps the settings from being saved.
    let settings = b.home.path().join("data/settings.json");
    std::fs::create_dir(&settings).unwrap();
    b.node.change_save_dir(b.inbox());
    assert!(b.node.snapshot().problem.is_some_and(|p| p.contains("could not be saved")));
    // Saving something else, here the recent transfers, changes nothing.
    a.node.add_files(vec![a.file("a.txt", b"a")]);
    a.node.send(&id).unwrap();
    until("request", || b.incoming() == "asking").await;
    b.answer(true, false);
    until("listed", || b.home.path().join("data/recent.json").exists() && b.incoming() == "done").await;
    assert!(b.node.snapshot().problem.is_some());
    std::fs::remove_dir(&settings).unwrap();
    b.node.change_save_dir(b.inbox());
    assert_eq!(b.node.snapshot().problem, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_is_added_only_once() {
    let (a, _b, _) = pair().await;
    let (one, two) = (a.file("1.txt", b"1"), a.file("2.txt", b"2"));
    a.node.add_files(vec![one.clone(), two.clone(), one.clone()]);
    a.node.add_files(vec![two, one]);
    let names: Vec<_> = a.node.snapshot().tray.into_iter().map(|item| item.name).collect();
    assert_eq!(names, ["1.txt", "2.txt"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn texts_arrive_as_messages_or_files() {
    let (a, b, id) = pair().await;
    a.node.add_text("  https://foomp.app/hello ").unwrap();
    a.node.send(&id).unwrap();
    until("message", || b.incoming() == "text").await;
    until("sent", || a.phase() == "sent").await;
    let shown = b.node.snapshot().incoming.unwrap();
    assert_eq!((shown.text.as_deref(), shown.link.as_deref()), (Some("https://foomp.app/hello"), Some("https://foomp.app/hello")));
    assert!(a.node.snapshot().send.unwrap().message);
    // The history does not repeat what was written.
    assert_eq!(a.node.snapshot().recent[0].what, "Message");
    b.close();

    // With a file, or too long to show, it is saved like any other file.
    let long = "é".repeat(20_000);
    for (texts, file) in [(vec!["short"], true), (vec![long.as_str()], false)] {
        a.node.finish_send(false);
        for text in &texts {
            a.node.add_text(text).unwrap();
        }
        if file {
            a.node.add_files(vec![a.file("with.txt", b"x")]);
        }
        a.node.send(&id).unwrap();
        until("request", || b.incoming() == "asking").await;
        b.answer(true, false);
        until("sent", || a.phase() == "sent").await;
        until("done", || b.incoming() == "done").await;
        b.close();
    }
    assert_eq!(std::fs::read_to_string(b.inbox().join("Message.txt")).unwrap(), "short");
    assert_eq!(std::fs::read_to_string(b.inbox().join("Message (2).txt")).unwrap(), long);
    assert!(a.node.add_text("  \n").is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_can_be_added_by_address() {
    // On different multicast ports, so they cannot find each other.
    let port = 61000 + (std::process::id() % 1000) as u16 * 2;
    let (a, b) = (Side::new("A", port).await, Side::new("B", port + 1).await);
    let address = format!("127.0.0.1:{}", b.node.port().unwrap());
    a.node.add_address(&address).await.unwrap();
    until("device", || a.node.snapshot().devices.iter().any(|d| d.name == "B")).await;
    assert_eq!(a.node.snapshot().settings.addresses, [address.clone()]);

    let id = a.node.snapshot().devices.iter().find(|d| d.name == "B").unwrap().id.clone();
    a.node.add_files(vec![a.file("a.txt", b"a")]);
    a.node.send(&id).unwrap();
    until("request", || b.incoming() == "asking").await;
    b.answer(true, false);
    until("sent", || a.phase() == "sent").await;

    let own = format!("127.0.0.1:{}", a.node.port().unwrap());
    assert!(a.node.add_address(&own).await.unwrap_err().contains("own address"));
    assert!(a.node.add_address("127.0.0.1:1").await.unwrap_err().contains("Nothing answered"));
    assert!(!a.node.snapshot().devices.iter().any(|d| d.name == "A"));
    a.node.remove_address(&address);
    assert!(a.node.snapshot().settings.addresses.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_needs_the_code_to_fetch_files() {
    let (a, _b, _) = pair().await;
    a.node.add_files(vec![a.file("Trip/Noël.txt", b"hello phone")]);
    a.node.add_text("a note").unwrap();
    a.node.share().await.unwrap();
    let share = a.node.snapshot().share.unwrap();
    assert_eq!(share.count, 2);
    let (base, code) = share.url.split_once("/#").unwrap();
    // The certificate is this computer's own, so a browser warns about it.
    let browser = reqwest::Client::builder().danger_accept_invalid_certs(true).build().unwrap();
    let page = browser.get(base).send().await.unwrap().text().await.unwrap();
    assert!(page.contains("prepare-download") && !page.contains("Trip") && !page.contains(code));

    let ask = |pin: &str| browser.post(format!("{base}/api/localsend/v2/prepare-download?pin={pin}")).send();
    assert_eq!(ask("wrong").await.unwrap().status(), 401);
    assert_eq!(browser.get(format!("{base}/api/localsend/v2/download?sessionId=x&fileId=y")).send().await.unwrap().status(), 403);
    assert_eq!(a.node.snapshot().share.unwrap().fetched, 0);

    let list: serde_json::Value = serde_json::from_str(&ask(code).await.unwrap().text().await.unwrap()).unwrap();
    let files = list["files"].as_object().unwrap();
    let get = |name: &str| {
        let id = files.values().find(|f| f["fileName"] == name).unwrap()["id"].as_str().unwrap().to_owned();
        browser.get(format!("{base}/api/localsend/v2/download?sessionId={}&fileId={id}", list["sessionId"].as_str().unwrap())).send()
    };
    assert_eq!(get("Noël.txt").await.unwrap().bytes().await.unwrap().as_ref(), b"hello phone");
    assert_eq!(get("Message.txt").await.unwrap().bytes().await.unwrap().as_ref(), b"a note");
    assert_eq!(a.node.snapshot().share.unwrap().fetched, 2);
    // Files cannot be sent in through it.
    let upload = browser.post(format!("{base}/api/localsend/v2/prepare-upload")).body("{}").send().await.unwrap();
    assert!(!upload.status().is_success(), "{}", upload.status());

    a.node.stop_share();
    assert!(a.node.snapshot().share.is_none());
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(reqwest::Client::builder().danger_accept_invalid_certs(true).build().unwrap().get(base).send().await.is_err());
}
