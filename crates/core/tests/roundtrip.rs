//! 2台分のエンジンを同じマシンで動かし、実際に送って受け取る。
//!
//! 近くの端末の発見（mDNS）と中継サーバーを使うので、ネットワークが要る。

use std::{path::Path, time::Duration};

use nifuda_core::{Config, Engine, Event, FailReason, Target};
use tokio::{sync::mpsc::UnboundedReceiver, time::timeout};

const WAIT: Duration = Duration::from_secs(40);

struct Node {
    engine: Engine,
    events: UnboundedReceiver<Event>,
    _home: tempfile::TempDir,
    downloads: std::path::PathBuf,
}

async fn node(name: &str) -> Node {
    let home = tempfile::tempdir().unwrap();
    let downloads = home.path().join("downloads");
    let (engine, events) = Engine::start(Config {
        device_name: name.to_string(),
        key_path: home.path().join("key"),
        download_dir: downloads.clone(),
    })
    .await
    .unwrap();
    Node {
        engine,
        events,
        _home: home,
        downloads,
    }
}

/// 条件に合う出来事が来るまで読み進める。
async fn until<T>(node: &mut Node, mut pick: impl FnMut(&Event) -> Option<T>) -> T {
    timeout(WAIT, async {
        loop {
            let event = node.events.recv().await.expect("エンジンが止まった");
            if let Some(v) = pick(&event) {
                return v;
            }
        }
    })
    .await
    .expect("待っていた出来事が来なかった")
}

async fn find_peer(a: &mut Node, b: &Node) -> String {
    let want = b.engine.id();
    if a.engine.nearby().iter().any(|d| d.id == want) {
        return want;
    }
    until(a, |e| match e {
        Event::Nearby { devices } => devices.iter().find(|d| d.id == want).map(|d| d.id.clone()),
        _ => None,
    })
    .await
}

fn make_payload(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf, Vec<u8>) {
    let big: Vec<u8> = (0..5_000_000u32).map(|i| (i.wrapping_mul(31) >> 3) as u8).collect();
    let file = dir.join("大きいファイル.bin");
    std::fs::write(&file, &big).unwrap();
    let folder = dir.join("写真");
    std::fs::create_dir_all(folder.join("旅行")).unwrap();
    std::fs::write(folder.join("a.txt"), b"hello").unwrap();
    std::fs::write(folder.join("旅行/b.txt"), b"").unwrap();
    std::fs::write(folder.join("旅行/c.txt"), b"world").unwrap();
    (file, folder, big)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_send_accept_and_save() {
    let mut a = node("送る端末").await;
    let mut b = node("受ける端末").await;
    let src = tempfile::tempdir().unwrap();
    let (file, folder, big) = make_payload(src.path());

    let peer = find_peer(&mut a, &b).await;
    assert_eq!(
        a.engine.nearby().iter().find(|d| d.id == peer).unwrap().name,
        "受ける端末"
    );

    // 同じ名前が既にあっても上書きしないこと
    std::fs::create_dir_all(&b.downloads).unwrap();
    std::fs::write(b.downloads.join("大きいファイル.bin"), b"old").unwrap();

    let id = a.engine.send(Target::Nearby(peer), vec![file, folder]);

    let (rid, from, count, total) = until(&mut b, |e| match e {
        Event::Incoming {
            id,
            peer_name,
            file_count,
            total,
            ..
        } => Some((*id, peer_name.clone(), *file_count, *total)),
        _ => None,
    })
    .await;
    assert_eq!(from, "送る端末");
    assert_eq!(count, 4);
    assert_eq!(total, big.len() as u64 + 10);
    b.engine.respond(rid, true);

    let saved = until(&mut b, |e| match e {
        Event::Done { id, saved_to, items } if *id == rid => Some((saved_to.clone(), items.len())),
        Event::Failed { reason, detail, .. } => panic!("受信に失敗: {reason:?} {detail:?}"),
        _ => None,
    })
    .await;
    until(&mut a, |e| match e {
        Event::Done { id: done, .. } if *done == id => Some(()),
        Event::Failed { reason, detail, .. } => panic!("送信に失敗: {reason:?} {detail:?}"),
        _ => None,
    })
    .await;

    assert_eq!(saved.0.as_deref(), Some(b.downloads.to_str().unwrap()));
    assert_eq!(saved.1, 2);
    assert_eq!(std::fs::read(b.downloads.join("大きいファイル.bin")).unwrap(), b"old");
    assert_eq!(std::fs::read(b.downloads.join("大きいファイル (2).bin")).unwrap(), big);
    assert_eq!(std::fs::read(b.downloads.join("写真/a.txt")).unwrap(), b"hello");
    assert_eq!(std::fs::read(b.downloads.join("写真/旅行/b.txt")).unwrap(), b"");
    assert_eq!(std::fs::read(b.downloads.join("写真/旅行/c.txt")).unwrap(), b"world");
    assert_eq!(a.engine.active_transfers(), 0);
    assert_eq!(b.engine.active_transfers(), 0);

    a.engine.shutdown().await;
    b.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn decline_is_reported_to_sender() {
    let mut a = node("A").await;
    let mut b = node("B").await;
    let src = tempfile::tempdir().unwrap();
    let (file, _, _) = make_payload(src.path());
    let peer = find_peer(&mut a, &b).await;

    let id = a.engine.send(Target::Nearby(peer), vec![file]);
    let rid = until(&mut b, |e| match e {
        Event::Incoming { id, .. } => Some(*id),
        _ => None,
    })
    .await;
    b.engine.respond(rid, false);

    let reason = until(&mut a, |e| match e {
        Event::Failed { id: f, reason, .. } if *f == id => Some(*reason),
        _ => None,
    })
    .await;
    assert_eq!(reason, FailReason::Declined);
    assert!(!b.downloads.exists() || std::fs::read_dir(&b.downloads).unwrap().next().is_none());

    a.engine.shutdown().await;
    b.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closing_the_sender_stops_the_receiver_and_leaves_no_partial_file() {
    let mut a = node("A").await;
    let mut b = node("B").await;
    let src = tempfile::tempdir().unwrap();
    // 途中で止められるよう、十分に大きいファイルにする
    let file = src.path().join("huge.bin");
    {
        let f = std::fs::File::create(&file).unwrap();
        f.set_len(8 * 1024 * 1024 * 1024).unwrap();
    }
    let peer = find_peer(&mut a, &b).await;

    a.engine.send(Target::Nearby(peer), vec![file]);
    let rid = until(&mut b, |e| match e {
        Event::Incoming { id, .. } => Some(*id),
        _ => None,
    })
    .await;
    b.engine.respond(rid, true);
    until(&mut b, |e| match e {
        Event::Progress { done, .. } if *done > 0 => Some(()),
        _ => None,
    })
    .await;

    // 送る側のアプリを閉じる
    a.engine.shutdown().await;

    let reason = until(&mut b, |e| match e {
        Event::Failed { id, reason, .. } if *id == rid => Some(*reason),
        _ => None,
    })
    .await;
    assert_eq!(reason, FailReason::PeerCancelled);
    let left: Vec<_> = std::fs::read_dir(&b.downloads)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(left.is_empty(), "書きかけが残っている: {left:?}");
    assert_eq!(b.engine.active_transfers(), 0);
    b.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn send_by_code_over_relay() {
    let mut a = node("A").await;
    let mut b = node("B").await;
    let src = tempfile::tempdir().unwrap();
    let (file, _, big) = make_payload(src.path());

    let code = match b.engine.code() {
        Some(c) => c,
        None => {
            until(&mut b, |e| match e {
                Event::Code { code: Some(c) } => Some(c.clone()),
                _ => None,
            })
            .await
        }
    };
    println!("共有コード（{}文字）: {code}", code.len());

    // 人が写すときに入りがちな空白や改行があっても通ること
    let typed = format!("  {}\n{} ", &code[..10], &code[10..]);
    let id = a.engine.send(Target::Code(typed), vec![file]);
    let rid = until(&mut b, |e| match e {
        Event::Incoming { id, .. } => Some(*id),
        _ => None,
    })
    .await;
    b.engine.respond(rid, true);
    until(&mut a, |e| match e {
        Event::Done { id: d, .. } if *d == id => Some(()),
        Event::Failed { reason, detail, .. } => panic!("送信に失敗: {reason:?} {detail:?}"),
        _ => None,
    })
    .await;
    assert_eq!(std::fs::read(b.downloads.join("大きいファイル.bin")).unwrap(), big);

    // でたらめなコードはすぐ断る
    let bad = a.engine.send(Target::Code("abc".into()), vec![src.path().join("写真")]);
    let reason = until(&mut a, |e| match e {
        Event::Failed { id, reason, .. } if *id == bad => Some(*reason),
        _ => None,
    })
    .await;
    assert_eq!(reason, FailReason::BadCode);

    a.engine.shutdown().await;
    b.engine.shutdown().await;
}
