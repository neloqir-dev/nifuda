//! Nifuda の転送エンジン。
//!
//! 画面を持たない。[`Engine`] を起動すると、同じネットワーク内の端末を探し、
//! 受信を待ち受け、[`Event`] で状況を知らせる。アプリを閉じるときは
//! [`Engine::shutdown`] を呼ぶ。これで通信と待ち受けがすべて止まり、
//! 裏で動き続けるものは残らない。

mod names;
mod transfer;

use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    str::FromStr,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use anyhow::Context;
use iroh::{
    endpoint::presets, endpoint_info::UserData, Endpoint, EndpointAddr, EndpointId, SecretKey,
    Watcher,
};
use iroh_mdns_address_lookup::{DiscoveryEvent, MdnsAddressLookup};
use iroh_tickets::endpoint::EndpointTicket;
use n0_future::StreamExt;
use serde::Serialize;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

pub use names::clean_device_name;

/// 通信の種類を表す合言葉。版が変わったら数字を上げる。
pub(crate) const ALPN: &[u8] = b"nifuda/1";
/// mDNS に載せる端末名の前置き。ほかのアプリの端末を一覧に出さないため。
const NAME_PREFIX: &str = "nfd1|";

/// 起動時の設定。
#[derive(Debug, Clone)]
pub struct Config {
    /// 相手の画面に出るこの端末の名前。
    pub device_name: String,
    /// この端末の秘密鍵を置くファイル。無ければ作る。
    pub key_path: PathBuf,
    /// 受け取ったファイルの保存先。
    pub download_dir: PathBuf,
}

/// 近くで見つかった端末。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub name: String,
}

/// 受け取り確認に出すファイルの情報。
#[derive(Debug, Clone, Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct FileInfo {
    pub name: String,
    pub size: u64,
}

/// 転送が止まった理由。画面側で文言に直す。
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum FailReason {
    /// 相手が受け取りを断った。
    Declined,
    /// 自分で取り消した。
    Cancelled,
    /// 相手が取り消した。
    PeerCancelled,
    /// 相手に繋がらなかった。
    Unreachable,
    /// 相手の応答を待つ時間が切れた。
    Timeout,
    /// 途中で接続が切れた。
    ConnectionLost,
    /// 届いた内容が送られた内容と一致しなかった。
    Corrupted,
    /// ファイルの読み書きに失敗した。
    Io,
    /// 共有コードが正しくない。
    BadCode,
    /// 送るファイルが無い。
    NothingToSend,
    /// 相手に、まだ答えていない申し込みがたまっている。
    Busy,
    /// 相手のアプリと話が合わない（版の違いなど）。
    Protocol,
}

/// エンジンから画面へ知らせる出来事。
#[derive(Debug, Clone, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Event {
    /// インターネット越しに受け取るための共有コード。未接続なら `None`。
    Code { code: Option<String> },
    /// 近くの端末の一覧（変わるたびに全件）。
    Nearby { devices: Vec<Device> },
    /// 送信を始めた。
    Sending {
        id: u64,
        peer_name: Option<String>,
        file_count: usize,
        total: u64,
        first_name: String,
    },
    /// 送信相手の名前が分かり、承認を待っている。
    Waiting { id: u64, peer_name: String },
    /// 受け取りの申し込みが来た。[`Engine::respond`] で答える。
    Incoming {
        id: u64,
        peer_name: String,
        peer_id: String,
        file_count: usize,
        total: u64,
        /// 先頭から最大50件。
        files: Vec<FileInfo>,
    },
    /// データが流れ始めた。
    Started { id: u64 },
    /// 進み具合。1秒に数回まで。
    Progress {
        id: u64,
        done: u64,
        total: u64,
        /// 中継サーバー経由なら `true`、端末同士の直接なら `false`。
        relayed: Option<bool>,
    },
    /// 終わった。受信なら保存した場所が入る。
    Done {
        id: u64,
        /// 画面で「開く」ときに見せる場所（1件ならそのもの、複数なら保存先フォルダ）
        saved_to: Option<String>,
        /// 保存先フォルダの直下にできたファイル・フォルダ
        items: Vec<String>,
    },
    /// 止まった。
    Failed {
        id: u64,
        reason: FailReason,
        detail: Option<String>,
        /// 受信で、止まる前に保存し終えていたファイルの数。これらは保存先に残る。
        kept: usize,
    },
}

/// 送るもの。
#[derive(Debug)]
pub enum SendItem {
    /// ファイルかフォルダの場所。フォルダは中身ごと送る。
    Path(PathBuf),
    /// 既に開いてあるファイル。パスでは開けない場所（Android の共有ストレージなど）用。
    File {
        name: String,
        size: u64,
        file: std::fs::File,
    },
}

/// 送り先。
#[derive(Debug, Clone)]
pub enum Target {
    /// 近くの端末の一覧にある ID。
    Nearby(String),
    /// 相手から教わった共有コード。
    Code(String),
}

pub(crate) struct Ctl {
    pub cancel: CancellationToken,
    pub decision: Option<oneshot::Sender<bool>>,
}

pub(crate) struct Inner {
    pub endpoint: Endpoint,
    pub events: mpsc::UnboundedSender<Event>,
    pub device_name: Mutex<String>,
    pub download_dir: Mutex<PathBuf>,
    pub transfers: Mutex<HashMap<u64, Ctl>>,
    /// 相手ごとの、まだ答えていない申し込みの数。
    pub pending: Mutex<HashMap<EndpointId, usize>>,
    nearby: Mutex<BTreeMap<String, Device>>,
    next_id: AtomicU64,
    pub shutdown: CancellationToken,
}

impl Inner {
    pub fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }

    pub fn new_transfer(&self, decision: Option<oneshot::Sender<bool>>) -> (u64, CancellationToken) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let cancel = self.shutdown.child_token();
        self.transfers.lock().unwrap().insert(
            id,
            Ctl {
                cancel: cancel.clone(),
                decision,
            },
        );
        (id, cancel)
    }

    pub fn finish_transfer(&self, id: u64) {
        self.transfers.lock().unwrap().remove(&id);
    }

    pub fn nearby_name(&self, id: &str) -> Option<String> {
        self.nearby.lock().unwrap().get(id).map(|d| d.name.clone())
    }
}

/// 転送エンジン。複製しても同じものを指す。
#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
    /// 画面側の呼び出しは tokio の外のスレッドから来ることがある（Android など）。
    /// そこからでも仕事を始められるよう、起動したときの実行環境を覚えておく。
    rt: tokio::runtime::Handle,
}

impl Engine {
    /// エンジンを起動する。tokio のランタイムの中で呼ぶこと。
    pub async fn start(
        config: Config,
    ) -> anyhow::Result<(Engine, mpsc::UnboundedReceiver<Event>)> {
        // 暗号の実装を一つに決めておく。決めないと、中継サーバーへの HTTPS 接続を
        // 作る時点で落ちる環境がある（iOS で確認）。既に決まっていれば何もしない。
        // iroh 本体と同じ実装（ring）にそろえる。
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();

        let secret = load_or_create_key(&config.key_path)?;
        let name = clean_device_name(&config.device_name);

        // 中継サーバーは使うが、端末の住所を公開の名簿（DNS）には載せない。
        // インターネット越しの相手には共有コードで住所を渡す。
        let endpoint = Endpoint::builder(presets::Minimal)
            .relay_mode(iroh::endpoint::default_relay_mode())
            .secret_key(secret)
            .alpns(vec![ALPN.to_vec()])
            .user_data_for_address_lookup(user_data(&name)?)
            .bind()
            .await
            .context("通信の準備に失敗しました")?;

        let mdns = MdnsAddressLookup::builder()
            .build(endpoint.id())
            .context("近くの端末を探す機能を始められませんでした")?;
        endpoint.address_lookup()?.add(mdns.clone());

        let (tx, rx) = mpsc::unbounded_channel();
        let inner = Arc::new(Inner {
            endpoint,
            events: tx,
            device_name: Mutex::new(name),
            download_dir: Mutex::new(config.download_dir),
            transfers: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
            nearby: Mutex::new(BTreeMap::new()),
            next_id: AtomicU64::new(1),
            shutdown: CancellationToken::new(),
        });

        tokio::spawn(watch_nearby(inner.clone(), mdns));
        tokio::spawn(watch_code(inner.clone()));
        tokio::spawn(transfer::accept_loop(inner.clone()));

        Ok((Engine { inner, rt: tokio::runtime::Handle::current() }, rx))
    }

    /// この端末の ID（近くの端末一覧で自分を見分けるのに使う）。
    pub fn id(&self) -> String {
        self.inner.endpoint.id().to_string()
    }

    pub fn device_name(&self) -> String {
        self.inner.device_name.lock().unwrap().clone()
    }

    /// 端末名を変える。近くの端末にもすぐ伝わる。
    pub fn set_device_name(&self, name: &str) -> anyhow::Result<String> {
        let name = clean_device_name(name);
        self.inner
            .endpoint
            .set_user_data_for_address_lookup(Some(user_data(&name)?));
        *self.inner.device_name.lock().unwrap() = name.clone();
        Ok(name)
    }

    pub fn download_dir(&self) -> PathBuf {
        self.inner.download_dir.lock().unwrap().clone()
    }

    pub fn set_download_dir(&self, dir: PathBuf) {
        *self.inner.download_dir.lock().unwrap() = dir;
    }

    /// いま見えている近くの端末。
    pub fn nearby(&self) -> Vec<Device> {
        self.inner.nearby.lock().unwrap().values().cloned().collect()
    }

    /// いまの共有コード。中継サーバーに繋がっていなければ `None`。
    pub fn code(&self) -> Option<String> {
        code_for(&self.inner.endpoint.addr())
    }

    /// ファイルやフォルダを送り始める。戻り値は転送の番号。
    pub fn send(&self, target: Target, paths: Vec<PathBuf>) -> u64 {
        self.send_items(target, paths.into_iter().map(SendItem::Path).collect())
    }

    /// [`Engine::send`] と同じだが、開いてあるファイルも混ぜて渡せる。
    pub fn send_items(&self, target: Target, paths: Vec<SendItem>) -> u64 {
        let (id, cancel) = self.inner.new_transfer(None);
        self.rt.spawn(transfer::run_send(
            self.inner.clone(),
            id,
            cancel,
            target,
            paths,
        ));
        id
    }

    /// 受け取りの申し込みに答える。
    pub fn respond(&self, id: u64, accept: bool) {
        let tx = self
            .inner
            .transfers
            .lock()
            .unwrap()
            .get_mut(&id)
            .and_then(|c| c.decision.take());
        if let Some(tx) = tx {
            let _ = tx.send(accept);
        }
    }

    /// 転送を取り消す。
    pub fn cancel(&self, id: u64) {
        if let Some(ctl) = self.inner.transfers.lock().unwrap().get(&id) {
            ctl.cancel.cancel();
        }
    }

    /// 進行中の転送の数。
    pub fn active_transfers(&self) -> usize {
        self.inner.transfers.lock().unwrap().len()
    }

    /// すべて止める。進行中の転送は取り消され、相手にもそれが伝わる。
    pub async fn shutdown(&self) {
        self.inner.shutdown.cancel();
        // 相手へ「閉じた」と伝えるための猶予。長くは待たない。
        let _ = tokio::time::timeout(Duration::from_secs(2), self.inner.endpoint.close()).await;
    }
}

fn user_data(name: &str) -> anyhow::Result<UserData> {
    UserData::try_from(format!("{NAME_PREFIX}{name}"))
        .map_err(|_| anyhow::anyhow!("端末名が長すぎます"))
}

fn load_or_create_key(path: &PathBuf) -> anyhow::Result<SecretKey> {
    if let Ok(bytes) = std::fs::read(path) {
        if let Ok(arr) = <[u8; 32]>::try_from(bytes.as_slice()) {
            return Ok(SecretKey::from_bytes(&arr));
        }
    }
    let key = SecretKey::generate();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_private(path, &key.to_bytes())
        .with_context(|| format!("鍵を保存できませんでした: {}", path.display()))?;
    Ok(key)
}

#[cfg(unix)]
fn write_private(path: &PathBuf, bytes: &[u8]) -> std::io::Result<()> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(bytes)
}

#[cfg(not(unix))]
fn write_private(path: &PathBuf, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, bytes)
}

/// 共有コードには中継サーバーの住所だけを入れる。
/// 端末のIPアドレスは入れないので、ネットワークを移ってもコードは変わりにくい。
fn code_for(addr: &EndpointAddr) -> Option<String> {
    let relay = addr.relay_urls().next()?.clone();
    let slim = EndpointAddr::new(addr.id).with_relay_url(relay);
    Some(EndpointTicket::new(slim).to_string())
}

pub(crate) fn parse_code(code: &str) -> Option<EndpointAddr> {
    let compact: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    EndpointTicket::from_str(&compact)
        .ok()
        .map(|t| t.endpoint_addr().clone())
}

pub(crate) fn parse_id(id: &str) -> Option<EndpointId> {
    EndpointId::from_str(id).ok()
}

async fn watch_code(inner: Arc<Inner>) {
    let mut watcher = inner.endpoint.watch_addr();
    let mut last: Option<Option<String>> = None;
    loop {
        let code = code_for(&watcher.get());
        if last.as_ref() != Some(&code) {
            inner.emit(Event::Code { code: code.clone() });
            last = Some(code);
        }
        tokio::select! {
            _ = inner.shutdown.cancelled() => break,
            r = watcher.updated() => if r.is_err() { break },
        }
    }
}

async fn watch_nearby(inner: Arc<Inner>, mdns: MdnsAddressLookup) {
    let mut events = mdns.subscribe().await;
    let me = inner.endpoint.id();
    loop {
        let event = tokio::select! {
            _ = inner.shutdown.cancelled() => break,
            e = events.next() => match e { Some(e) => e, None => break },
        };
        let changed = match event {
            DiscoveryEvent::Discovered { endpoint_info, .. } => {
                if endpoint_info.endpoint_id == me {
                    continue;
                }
                let Some(name) = endpoint_info
                    .data
                    .user_data()
                    .and_then(|u| u.as_ref().strip_prefix(NAME_PREFIX))
                else {
                    continue;
                };
                let id = endpoint_info.endpoint_id.to_string();
                let device = Device {
                    id: id.clone(),
                    name: clean_device_name(name),
                };
                let mut map = inner.nearby.lock().unwrap();
                map.insert(id, device.clone()) != Some(device)
            }
            DiscoveryEvent::Expired { endpoint_id } => inner
                .nearby
                .lock()
                .unwrap()
                .remove(&endpoint_id.to_string())
                .is_some(),
            _ => false,
        };
        if changed {
            let devices = inner.nearby.lock().unwrap().values().cloned().collect();
            inner.emit(Event::Nearby { devices });
        }
    }
}
