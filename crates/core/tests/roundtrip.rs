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

/// 受け取りの申し込みに「受け取る」と答え、その番号を返す。
async fn accept_next(node: &mut Node) -> u64 {
    let id = until(node, |e| match e {
        Event::Incoming { id, .. } => Some(*id),
        _ => None,
    })
    .await;
    node.engine.respond(id, true);
    id
}

/// 転送が終わるのを待ち、保存先の直下にできたものの数を返す。
async fn finished(node: &mut Node, want: u64) -> usize {
    until(node, |e| match e {
        Event::Done { id, items, .. } if *id == want => Some(items.len()),
        Event::Failed { reason, detail, .. } => panic!("転送に失敗: {reason:?} {detail:?}"),
        _ => None,
    })
    .await
}

fn write(path: std::path::PathBuf, body: &str) -> std::path::PathBuf {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, body).unwrap();
    path
}

/// 保存先の中の、指定したファイルの中身を並べ替えて返す。
fn contents(dir: &Path, names: [&str; 2]) -> Vec<String> {
    let mut all: Vec<_> = names
        .iter()
        .map(|n| std::fs::read_to_string(dir.join(n)).unwrap_or_else(|e| panic!("{n}: {e}")))
        .collect();
    all.sort();
    all
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_two_senders_with_the_same_names_are_both_kept() {
    let mut a = node("A").await;
    let mut c = node("C").await;
    let mut b = node("B").await;
    let src = tempfile::tempdir().unwrap();
    // 先頭に大きいファイルを置き、2件の受け取りが必ず重なるようにする
    let mut lists = Vec::new();
    for who in ["a", "c"] {
        let dir = src.path().join(who);
        let report = write(dir.join("report.txt"), who);
        write(dir.join("写真/x.txt"), who);
        let big = dir.join(format!("0-{who}.bin"));
        std::fs::File::create(&big).unwrap().set_len(128 * 1024 * 1024).unwrap();
        lists.push(vec![big, report, dir.join("写真")]);
    }
    let from_c = lists.pop().unwrap();
    let from_a = lists.pop().unwrap();

    let peer = find_peer(&mut a, &b).await;
    find_peer(&mut c, &b).await;
    let sent_a = a.engine.send(Target::Nearby(peer.clone()), from_a);
    let sent_c = c.engine.send(Target::Nearby(peer), from_c);
    let mut ids = Vec::new();
    for _ in 0..2 {
        ids.push(
            until(&mut b, |e| match e {
                Event::Incoming { id, .. } => Some(*id),
                _ => None,
            })
            .await,
        );
    }
    for id in ids {
        b.engine.respond(id, true);
    }
    finished(&mut a, sent_a).await;
    finished(&mut c, sent_c).await;

    assert_eq!(contents(&b.downloads, ["report.txt", "report (2).txt"]), ["a", "c"]);
    assert_eq!(contents(&b.downloads, ["写真/x.txt", "写真 (2)/x.txt"]), ["a", "c"]);

    a.engine.shutdown().await;
    c.engine.shutdown().await;
    b.engine.shutdown().await;
}

/// 一覧から漏れたものは、Android で「ダウンロード」へ移されず見えなくなる。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_same_name_files_are_all_listed() {
    let mut a = node("A").await;
    let mut b = node("B").await;
    let src = tempfile::tempdir().unwrap();
    let one = write(src.path().join("1/IMG_0001.jpg"), "one");
    let two = write(src.path().join("2/IMG_0001.jpg"), "two");
    let peer = find_peer(&mut a, &b).await;

    a.engine.send(Target::Nearby(peer), vec![one, two]);
    let id = accept_next(&mut b).await;
    assert_eq!(finished(&mut b, id).await, 2);
    assert_eq!(
        contents(&b.downloads, ["IMG_0001.jpg", "IMG_0001 (2).jpg"]),
        ["one", "two"]
    );

    a.engine.shutdown().await;
    b.engine.shutdown().await;
}

/// 大文字と小文字を区別しない保存先（macOS・Windows）でも、片方が消えないこと。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_names_differing_only_in_case_are_both_kept() {
    let mut a = node("A").await;
    let mut b = node("B").await;
    let src = tempfile::tempdir().unwrap();
    let one = write(src.path().join("1/Memo.txt"), "one");
    let two = write(src.path().join("2/memo.txt"), "two");
    let peer = find_peer(&mut a, &b).await;

    a.engine.send(Target::Nearby(peer), vec![one, two]);
    let id = accept_next(&mut b).await;
    assert_eq!(finished(&mut b, id).await, 2);
    let mut saved: Vec<_> = std::fs::read_dir(&b.downloads)
        .unwrap()
        .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
        .collect();
    saved.sort();
    assert_eq!(saved, ["one", "two"]);

    a.engine.shutdown().await;
    b.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_unanswered_requests_are_limited() {
    let mut a = node("A").await;
    let mut b = node("B").await;
    let src = tempfile::tempdir().unwrap();
    let file = write(src.path().join("a.txt"), "a");
    let peer = find_peer(&mut a, &b).await;

    for _ in 0..8 {
        a.engine.send(Target::Nearby(peer.clone()), vec![file.clone()]);
    }
    let mut asked = Vec::new();
    for _ in 0..5 {
        asked.push(
            until(&mut b, |e| match e {
                Event::Incoming { id, .. } => Some(*id),
                _ => None,
            })
            .await,
        );
    }
    for _ in 0..3 {
        let reason = until(&mut a, |e| match e {
            Event::Failed { reason, .. } => Some(*reason),
            _ => None,
        })
        .await;
        assert_eq!(reason, FailReason::Busy);
    }
    assert_eq!(b.engine.active_transfers(), 5);

    // 1件に答えると、次の申し込みがまた届く
    b.engine.respond(asked[0], false);
    until(&mut a, |e| match e {
        Event::Failed { reason: FailReason::Declined, .. } => Some(()),
        _ => None,
    })
    .await;
    let again = a.engine.send(Target::Nearby(peer), vec![file]);
    let id = accept_next(&mut b).await;
    finished(&mut a, again).await;
    finished(&mut b, id).await;

    a.engine.shutdown().await;
    b.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_stopping_midway_reports_what_was_kept() {
    let mut a = node("A").await;
    let mut b = node("B").await;
    let src = tempfile::tempdir().unwrap();
    let small = write(src.path().join("1.txt"), "one");
    let huge = src.path().join("2.bin");
    std::fs::File::create(&huge).unwrap().set_len(8 * 1024 * 1024 * 1024).unwrap();
    let peer = find_peer(&mut a, &b).await;

    a.engine.send(Target::Nearby(peer), vec![small, huge]);
    let id = accept_next(&mut b).await;
    until(&mut b, |e| match e {
        Event::Progress { done, .. } if *done > 3 => Some(()),
        _ => None,
    })
    .await;
    b.engine.cancel(id);
    let kept = until(&mut b, |e| match e {
        Event::Failed { id: f, kept, .. } if *f == id => Some(*kept),
        _ => None,
    })
    .await;
    let left = std::fs::read_dir(&b.downloads).unwrap().count();
    assert_eq!((kept, left), (1, 1));

    a.engine.shutdown().await;
    b.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_folders_keep_their_shape() {
    let mut a = node("A").await;
    let mut b = node("B").await;
    let src = tempfile::tempdir().unwrap();
    write(src.path().join("1/写真/a.txt"), "a");
    write(src.path().join("2/写真/b.txt"), "b");
    std::fs::create_dir_all(src.path().join("1/写真/空")).unwrap();
    let peer = find_peer(&mut a, &b).await;

    let folders = vec![src.path().join("1/写真"), src.path().join("2/写真")];
    a.engine.send(Target::Nearby(peer), folders);
    let id = accept_next(&mut b).await;
    assert_eq!(finished(&mut b, id).await, 2);
    assert_eq!(contents(&b.downloads, ["写真/a.txt", "写真 (2)/b.txt"]), ["a", "b"]);
    assert!(b.downloads.join("写真/空").is_dir());

    a.engine.shutdown().await;
    b.engine.shutdown().await;
}
