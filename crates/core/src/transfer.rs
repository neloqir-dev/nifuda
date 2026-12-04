//! 送信と受信の本体。
//!
//! 1本の接続の上で、次の順にやり取りする。
//!
//! 1. 送る側 → 受ける側: 自分の名前とファイルの一覧
//! 2. 受ける側 → 送る側: 自分の名前
//! 3. 受ける側 → 送る側: 受け取るか断るか（1バイト）
//! 4. 送る側 → 受ける側: 各ファイルの中身と、その照合用ハッシュ（32バイト）
//! 5. 受ける側 → 送る側: すべて保存できたという合図（1バイト）

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use iroh::{
    endpoint::{Connection, ConnectionError, RecvStream, SendStream},
    EndpointAddr,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, BufWriter},
    sync::oneshot,
    time::timeout,
};
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::{
    names::{part_path, sanitize_relative, unique_name},
    Event, FailReason, FileInfo, Inner, SendItem, Target, ALPN,
};

const VERSION: u32 = 1;
const CHUNK: usize = 1024 * 1024;
const MAX_HELLO: usize = 32 * 1024 * 1024;
const MAX_FILES: usize = 200_000;
const PREVIEW_FILES: usize = 50;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const HELLO_TIMEOUT: Duration = Duration::from_secs(20);
const DECISION_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const ACK_TIMEOUT: Duration = Duration::from_secs(60);
const PROGRESS_EVERY: Duration = Duration::from_millis(200);

const CLOSE_DONE: u32 = 0;
const CLOSE_CANCEL: u32 = 1;
const CLOSE_ERROR: u32 = 2;

#[derive(Serialize, Deserialize)]
struct SenderHello {
    v: u32,
    name: String,
    files: Vec<FileInfo>,
}

#[derive(Serialize, Deserialize)]
struct ReceiverHello {
    v: u32,
    name: String,
}

pub(crate) struct Fail {
    reason: FailReason,
    detail: Option<String>,
}

impl Fail {
    fn new(reason: FailReason) -> Self {
        Fail {
            reason,
            detail: None,
        }
    }
    fn with(reason: FailReason, detail: impl std::fmt::Display) -> Self {
        Fail {
            reason,
            detail: Some(detail.to_string()),
        }
    }
    fn io(e: impl std::fmt::Display) -> Self {
        Fail::with(FailReason::Io, e)
    }
}

type Res<T> = Result<T, Fail>;

/// 通信の失敗を、相手が止めたのか、切れたのかに分ける。
fn net(conn: &Connection, e: impl std::fmt::Display) -> Fail {
    match conn.close_reason() {
        Some(ConnectionError::ApplicationClosed(close))
            if close.error_code == CLOSE_ERROR.into() =>
        {
            Fail::with(FailReason::ConnectionLost, "相手側で保存に失敗しました")
        }
        Some(ConnectionError::ApplicationClosed(_)) => Fail::new(FailReason::PeerCancelled),
        _ => Fail::with(FailReason::ConnectionLost, e),
    }
}

async fn write_frame<T: Serialize>(conn: &Connection, send: &mut SendStream, v: &T) -> Res<()> {
    let body = serde_json::to_vec(v).map_err(|e| Fail::with(FailReason::Protocol, e))?;
    let len = u32::try_from(body.len()).map_err(|_| Fail::new(FailReason::Protocol))?;
    send.write_all(&len.to_be_bytes())
        .await
        .map_err(|e| net(conn, e))?;
    send.write_all(&body).await.map_err(|e| net(conn, e))
}

async fn read_frame<T: DeserializeOwned>(conn: &Connection, recv: &mut RecvStream) -> Res<T> {
    let mut len = [0u8; 4];
    recv.read_exact(&mut len).await.map_err(|e| net(conn, e))?;
    let len = u32::from_be_bytes(len) as usize;
    if len > MAX_HELLO {
        return Err(Fail::new(FailReason::Protocol));
    }
    let mut body = vec![0u8; len];
    recv.read_exact(&mut body).await.map_err(|e| net(conn, e))?;
    serde_json::from_slice(&body).map_err(|e| Fail::with(FailReason::Protocol, e))
}

/// 進み具合を一定間隔で知らせる。戻り値を捨てると止まる。
fn spawn_progress(
    inner: Arc<Inner>,
    id: u64,
    done: Arc<AtomicU64>,
    total: u64,
    conn: Connection,
) -> DropGuard {
    let stop = CancellationToken::new();
    let guard = stop.clone().drop_guard();
    tokio::spawn(async move {
        let mut last = u64::MAX;
        let mut tick = tokio::time::interval(PROGRESS_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = stop.cancelled() => break,
                _ = tick.tick() => {}
            }
            let now = done.load(Ordering::Relaxed);
            if now == last {
                continue;
            }
            last = now;
            inner.emit(Event::Progress {
                id,
                done: now,
                total,
                relayed: is_relayed(&conn),
            });
        }
    });
    guard
}

fn is_relayed(conn: &Connection) -> Option<bool> {
    let paths = conn.paths();
    let selected = paths.iter().find(|p| p.is_selected())?;
    Some(selected.is_relay())
}

fn close(conn: Option<Connection>, result: &Res<impl Sized>) {
    let Some(conn) = conn else { return };
    match result {
        Ok(_) => conn.close(CLOSE_DONE.into(), b"done"),
        Err(f) if matches!(f.reason, FailReason::Cancelled | FailReason::Declined) => {
            conn.close(CLOSE_CANCEL.into(), b"cancelled")
        }
        Err(_) => conn.close(CLOSE_ERROR.into(), b"error"),
    }
}

// ───────────────────────── 送信 ─────────────────────────

struct Entry {
    source: Source,
    name: String,
    size: u64,
}

enum Source {
    Path(PathBuf),
    /// 既に開いてあるファイル（Android の content:// など、パスで開けないもの）
    Open(std::fs::File),
}

fn collect(items: Vec<SendItem>) -> std::io::Result<Vec<Entry>> {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<Entry>) -> std::io::Result<()> {
        let mut children: Vec<_> = std::fs::read_dir(dir)?.collect::<Result<_, _>>()?;
        children.sort_by_key(|e| e.file_name());
        for child in children {
            let kind = child.file_type()?;
            let name = format!("{rel}/{}", child.file_name().to_string_lossy());
            if kind.is_dir() {
                walk(&child.path(), &name, out)?;
            } else if kind.is_file() {
                out.push(Entry {
                    source: Source::Path(child.path()),
                    name,
                    size: child.metadata()?.len(),
                });
            }
            // シンボリックリンクは辿らない（フォルダの外を送ってしまわないため）
        }
        Ok(())
    }

    let mut out = Vec::new();
    for item in items {
        let path = match item {
            SendItem::Path(path) => path,
            SendItem::File { name, size, file } => {
                out.push(Entry {
                    source: Source::Open(file),
                    name,
                    size,
                });
                continue;
            }
        };
        let meta = std::fs::metadata(&path)?;
        let base = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "folder".to_string());
        if meta.is_dir() {
            walk(&path, &base, &mut out)?;
        } else if meta.is_file() {
            out.push(Entry {
                source: Source::Path(path),
                name: base,
                size: meta.len(),
            });
        }
    }
    Ok(out)
}

pub(crate) async fn run_send(
    inner: Arc<Inner>,
    id: u64,
    cancel: CancellationToken,
    target: Target,
    items: Vec<SendItem>,
) {
    let slot: Mutex<Option<Connection>> = Mutex::new(None);
    let result = tokio::select! {
        r = send_inner(&inner, id, target, items, &slot) => r,
        _ = cancel.cancelled() => Err(Fail::new(FailReason::Cancelled)),
    };
    close(slot.lock().unwrap().take(), &result);
    inner.finish_transfer(id);
    match result {
        Ok(()) => inner.emit(Event::Done {
            id,
            saved_to: None,
            items: Vec::new(),
        }),
        Err(f) => inner.emit(Event::Failed {
            id,
            reason: f.reason,
            detail: f.detail,
        }),
    }
}

async fn send_inner(
    inner: &Arc<Inner>,
    id: u64,
    target: Target,
    items: Vec<SendItem>,
    slot: &Mutex<Option<Connection>>,
) -> Res<()> {
    let entries = tokio::task::spawn_blocking(move || collect(items))
        .await
        .map_err(Fail::io)?
        .map_err(Fail::io)?;
    if entries.is_empty() {
        return Err(Fail::new(FailReason::NothingToSend));
    }
    if entries.len() > MAX_FILES {
        return Err(Fail::with(
            FailReason::NothingToSend,
            "一度に送れるのは20万ファイルまでです",
        ));
    }
    let total: u64 = entries.iter().map(|e| e.size).sum();

    let (addr, known_name): (EndpointAddr, Option<String>) = match &target {
        Target::Nearby(peer) => {
            let pid = crate::parse_id(peer).ok_or(Fail::new(FailReason::BadCode))?;
            (EndpointAddr::new(pid), inner.nearby_name(peer))
        }
        Target::Code(code) => (
            crate::parse_code(code).ok_or(Fail::new(FailReason::BadCode))?,
            None,
        ),
    };
    if addr.id == inner.endpoint.id() {
        return Err(Fail::with(FailReason::BadCode, "この端末自身のコードです"));
    }

    inner.emit(Event::Sending {
        id,
        peer_name: known_name,
        file_count: entries.len(),
        total,
        first_name: entries[0].name.clone(),
    });

    let conn = timeout(CONNECT_TIMEOUT, inner.endpoint.connect(addr, ALPN))
        .await
        .map_err(|_| Fail::new(FailReason::Unreachable))?
        .map_err(|e| Fail::with(FailReason::Unreachable, e))?;
    *slot.lock().unwrap() = Some(conn.clone());

    let (mut send, mut recv) = conn.open_bi().await.map_err(|e| net(&conn, e))?;
    let hello = SenderHello {
        v: VERSION,
        name: inner.device_name.lock().unwrap().clone(),
        files: entries
            .iter()
            .map(|e| FileInfo {
                name: e.name.clone(),
                size: e.size,
            })
            .collect(),
    };
    write_frame(&conn, &mut send, &hello).await?;

    let peer: ReceiverHello = timeout(HELLO_TIMEOUT, read_frame(&conn, &mut recv))
        .await
        .map_err(|_| Fail::new(FailReason::Timeout))??;
    if peer.v != VERSION {
        return Err(Fail::new(FailReason::Protocol));
    }
    inner.emit(Event::Waiting {
        id,
        peer_name: crate::clean_device_name(&peer.name),
    });

    let mut answer = [0u8; 1];
    timeout(DECISION_TIMEOUT, recv.read_exact(&mut answer))
        .await
        .map_err(|_| Fail::new(FailReason::Timeout))?
        .map_err(|e| net(&conn, e))?;
    if answer[0] != 1 {
        return Err(Fail::new(FailReason::Declined));
    }
    inner.emit(Event::Started { id });

    let done = Arc::new(AtomicU64::new(0));
    let progress = spawn_progress(inner.clone(), id, done.clone(), total, conn.clone());

    let mut buf = vec![0u8; CHUNK];
    for entry in entries {
        let mut file = match entry.source {
            Source::Path(path) => tokio::fs::File::open(&path)
                .await
                .map_err(|e| Fail::io(format!("{}: {e}", entry.name)))?,
            Source::Open(file) => tokio::fs::File::from_std(file),
        };
        let mut hasher = blake3::Hasher::new();
        let mut left = entry.size;
        while left > 0 {
            let want = left.min(CHUNK as u64) as usize;
            let n = file.read(&mut buf[..want]).await.map_err(Fail::io)?;
            if n == 0 {
                return Err(Fail::io(format!(
                    "{}: 送信中にファイルが短くなりました",
                    entry.name
                )));
            }
            hasher.update(&buf[..n]);
            send.write_all(&buf[..n]).await.map_err(|e| net(&conn, e))?;
            left -= n as u64;
            done.fetch_add(n as u64, Ordering::Relaxed);
        }
        send.write_all(hasher.finalize().as_bytes())
            .await
            .map_err(|e| net(&conn, e))?;
    }
    send.finish().map_err(|e| net(&conn, e))?;

    let mut ack = [0u8; 1];
    timeout(ACK_TIMEOUT, recv.read_exact(&mut ack))
        .await
        .map_err(|_| Fail::new(FailReason::Timeout))?
        .map_err(|e| net(&conn, e))?;
    if ack[0] != 1 {
        return Err(Fail::new(FailReason::ConnectionLost));
    }

    drop(progress);
    inner.emit(Event::Progress {
        id,
        done: total,
        total,
        relayed: is_relayed(&conn),
    });
    Ok(())
}

// ───────────────────────── 受信 ─────────────────────────

pub(crate) async fn accept_loop(inner: Arc<Inner>) {
    loop {
        let incoming = tokio::select! {
            _ = inner.shutdown.cancelled() => break,
            i = inner.endpoint.accept() => match i { Some(i) => i, None => break },
        };
        let inner = inner.clone();
        tokio::spawn(async move {
            if let Ok(conn) = incoming.await {
                handle_incoming(inner, conn).await;
            }
        });
    }
}

async fn handle_incoming(inner: Arc<Inner>, conn: Connection) {
    // 申し込みの中身が読めるまでは、画面には何も出さない。
    let opened = async {
        let (mut send, mut recv) = conn.accept_bi().await.map_err(|e| net(&conn, e))?;
        let hello: SenderHello = read_frame(&conn, &mut recv).await?;
        if hello.v != VERSION || hello.files.is_empty() || hello.files.len() > MAX_FILES {
            return Err(Fail::new(FailReason::Protocol));
        }
        let mine = ReceiverHello {
            v: VERSION,
            name: inner.device_name.lock().unwrap().clone(),
        };
        write_frame(&conn, &mut send, &mine).await?;
        Ok((send, recv, hello))
    };
    let (send, recv, hello) = match timeout(HELLO_TIMEOUT, opened).await {
        Ok(Ok(v)) => v,
        _ => {
            conn.close(CLOSE_ERROR.into(), b"bad hello");
            return;
        }
    };

    let (decision_tx, decision_rx) = oneshot::channel();
    let (id, cancel) = inner.new_transfer(Some(decision_tx));
    let total = hello
        .files
        .iter()
        .fold(0u64, |sum, f| sum.saturating_add(f.size));
    inner.emit(Event::Incoming {
        id,
        peer_name: crate::clean_device_name(&hello.name),
        peer_id: conn.remote_id().to_string(),
        file_count: hello.files.len(),
        total,
        files: hello.files.iter().take(PREVIEW_FILES).cloned().collect(),
    });

    let part: Mutex<Option<PathBuf>> = Mutex::new(None);
    let result = tokio::select! {
        r = recv_inner(&inner, id, &conn, send, recv, hello.files, total, decision_rx, &part) => r,
        _ = cancel.cancelled() => Err(Fail::new(FailReason::Cancelled)),
    };
    // 書きかけのファイルは残さない
    if result.is_err() {
        if let Some(p) = part.lock().unwrap().take() {
            let _ = std::fs::remove_file(p);
        }
    }
    close(Some(conn), &result);
    inner.finish_transfer(id);
    match result {
        Ok((saved, items)) => inner.emit(Event::Done {
            id,
            saved_to: Some(saved.to_string_lossy().into_owned()),
            items: items
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
        }),
        Err(f) => inner.emit(Event::Failed {
            id,
            reason: f.reason,
            detail: f.detail,
        }),
    }
}

/// 保存先を決める。既にある名前は上書きせず、番号を付けて避ける。
fn plan_destinations(dir: &Path, files: &[FileInfo]) -> (Vec<PathBuf>, PathBuf, Vec<PathBuf>) {
    let mut tops: HashMap<String, String> = HashMap::new();
    let mut used: HashSet<PathBuf> = HashSet::new();
    let mut out = Vec::with_capacity(files.len());
    for file in files {
        let mut parts = sanitize_relative(&file.name);
        let top = parts[0].clone();
        let mapped = match tops.get(&top) {
            Some(m) => m.clone(),
            None => {
                let taken: HashSet<&String> = tops.values().collect();
                let m = unique_name(dir, &top, &|n| taken.contains(&n.to_string()));
                tops.insert(top, m.clone());
                m
            }
        };
        parts[0] = mapped;
        let mut path = dir.to_path_buf();
        path.extend(&parts);
        if used.contains(&path) {
            let parent = path.parent().unwrap_or(dir).to_path_buf();
            let name = parts.last().cloned().unwrap_or_default();
            let fresh = unique_name(&parent, &name, &|n| used.contains(&parent.join(n)));
            path = parent.join(fresh);
        }
        used.insert(path.clone());
        out.push(path);
    }
    let shown = if tops.len() == 1 {
        dir.join(tops.values().next().unwrap())
    } else {
        dir.to_path_buf()
    };
    let mut items: Vec<PathBuf> = tops.values().map(|t| dir.join(t)).collect();
    items.sort();
    (out, shown, items)
}

#[allow(clippy::too_many_arguments)]
async fn recv_inner(
    inner: &Arc<Inner>,
    id: u64,
    conn: &Connection,
    mut send: SendStream,
    mut recv: RecvStream,
    files: Vec<FileInfo>,
    total: u64,
    decision: oneshot::Receiver<bool>,
    part: &Mutex<Option<PathBuf>>,
) -> Res<(PathBuf, Vec<PathBuf>)> {
    let accept = tokio::select! {
        d = decision => d.unwrap_or(false),
        e = conn.closed() => return Err(net(conn, e)),
        _ = tokio::time::sleep(DECISION_TIMEOUT) => return Err(Fail::new(FailReason::Timeout)),
    };
    if !accept {
        let _ = send.write_all(&[0]).await;
        let _ = send.finish();
        let _ = timeout(Duration::from_secs(3), conn.closed()).await;
        return Err(Fail::new(FailReason::Declined));
    }

    let dir = inner.download_dir.lock().unwrap().clone();
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| Fail::io(format!("{}: {e}", dir.display())))?;
    let (dests, shown, items) = {
        let dir = dir.clone();
        let files = files.clone();
        tokio::task::spawn_blocking(move || plan_destinations(&dir, &files))
            .await
            .map_err(Fail::io)?
    };

    send.write_all(&[1]).await.map_err(|e| net(conn, e))?;
    inner.emit(Event::Started { id });

    let done = Arc::new(AtomicU64::new(0));
    let progress = spawn_progress(inner.clone(), id, done.clone(), total, conn.clone());

    let mut buf = vec![0u8; CHUNK];
    for (info, dest) in files.iter().zip(&dests) {
        if let Some(parent) = dest.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(Fail::io)?;
        }
        let tmp = part_path(dest);
        *part.lock().unwrap() = Some(tmp.clone());
        let file = tokio::fs::File::create(&tmp)
            .await
            .map_err(|e| Fail::io(format!("{}: {e}", tmp.display())))?;
        let mut out = BufWriter::with_capacity(CHUNK, file);
        let mut hasher = blake3::Hasher::new();
        let mut left = info.size;
        while left > 0 {
            let want = left.min(CHUNK as u64) as usize;
            let n = recv
                .read(&mut buf[..want])
                .await
                .map_err(|e| net(conn, e))?
                .ok_or_else(|| net(conn, "途中で終わりました"))?;
            hasher.update(&buf[..n]);
            out.write_all(&buf[..n]).await.map_err(Fail::io)?;
            left -= n as u64;
            done.fetch_add(n as u64, Ordering::Relaxed);
        }
        out.flush().await.map_err(Fail::io)?;
        drop(out);

        let mut expected = [0u8; 32];
        recv.read_exact(&mut expected)
            .await
            .map_err(|e| net(conn, e))?;
        if hasher.finalize().as_bytes() != &expected {
            return Err(Fail::with(FailReason::Corrupted, &info.name));
        }
        tokio::fs::rename(&tmp, dest).await.map_err(Fail::io)?;
        *part.lock().unwrap() = None;
    }

    drop(progress);
    inner.emit(Event::Progress {
        id,
        done: total,
        total,
        relayed: is_relayed(conn),
    });

    send.write_all(&[1]).await.map_err(|e| net(conn, e))?;
    let _ = send.finish();
    // 合図が相手に届くまで少し待つ（相手が接続を閉じたら届いた証拠）
    let _ = timeout(Duration::from_secs(5), conn.closed()).await;
    Ok((shown, items))
}
