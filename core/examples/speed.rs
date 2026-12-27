//! Sends 2 GB between two copies over loopback: `cargo run --release --example speed`
use foomp_core::{Node, Options};
use std::time::{Duration, Instant};

#[tokio::main]
async fn main() {
    let home = std::env::temp_dir().join(format!("foomp-speed-{}", std::process::id()));
    let start = async |name: &str| {
        let mut options = Options::new(home.join(name), name.into(), home.join(name).join("in"));
        (options.multicast_port, options.http_port) = (40901, 0);
        Node::start(options, |_| {}).await.unwrap()
    };
    let (a, b) = (start("a").await, start("b").await);
    let file = home.join("big.bin");
    std::fs::File::create(&file).unwrap().set_len(2_000_000_000).unwrap();
    let pause = || tokio::time::sleep(Duration::from_millis(5));
    while a.snapshot().devices.is_empty() {
        pause().await;
    }
    // By then it knows every way there.
    tokio::time::sleep(Duration::from_secs(1)).await;
    a.add_files(vec![file]);
    a.send(&a.snapshot().devices[0].id).unwrap();
    while b.snapshot().incoming.is_none() {
        pause().await;
    }
    b.answer(&b.snapshot().incoming.unwrap().id, true, false);
    let begun = Instant::now();
    while a.snapshot().recent.is_empty() {
        pause().await;
    }
    println!("{:.0} MB/s", 2000.0 / begun.elapsed().as_secs_f64());
    std::fs::remove_dir_all(home).unwrap();
}
