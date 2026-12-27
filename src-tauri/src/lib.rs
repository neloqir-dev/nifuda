//! Nifuda のアプリ本体。
//!
//! 窓を閉じるとアプリが終わり、通信も待ち受けもそこで止まる。
//! 常駐（トレイ、自動起動、裏で動くサービス）は持たない。

#[cfg(target_os = "android")]
mod android;

use std::path::{Path, PathBuf};

#[cfg(target_os = "android")]
use nifuda_core::FailReason;
use nifuda_core::{Config, Device, Engine, Event, SendItem, Target};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, RunEvent, State, WindowEvent};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

#[derive(Serialize, Deserialize, Default)]
struct Settings {
    device_name: Option<String>,
    download_dir: Option<PathBuf>,
}

fn settings_path(app: &AppHandle) -> Option<PathBuf> {
    app.path().app_config_dir().ok().map(|d| d.join("settings.json"))
}

fn load_settings(app: &AppHandle) -> Settings {
    settings_path(app)
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_settings(app: &AppHandle, engine: &Engine) {
    let Some(path) = settings_path(app) else { return };
    let settings = Settings {
        device_name: Some(engine.device_name()),
        download_dir: Some(engine.download_dir()),
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(body) = serde_json::to_vec_pretty(&settings) {
        let _ = std::fs::write(path, body);
    }
}

fn default_device_name() -> String {
    let host = gethostname::gethostname().to_string_lossy().into_owned();
    let host = host.trim_end_matches(".local").trim();
    if host.is_empty() || host == "localhost" {
        "この端末".to_string()
    } else {
        host.to_string()
    }
}

/// エンジンの起動結果。失敗したら理由を画面に出す。
struct Share(Result<Engine, String>);

impl Share {
    fn engine(&self) -> Result<&Engine, String> {
        self.0.as_ref().map_err(|e| e.clone())
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InitState {
    id: String,
    name: String,
    code: Option<String>,
    download_dir: String,
    nearby: Vec<Device>,
    mobile: bool,
    /// スマートフォンで、保存先を言葉で示すための表示名
    save_label: Option<String>,
}

fn save_label() -> Option<String> {
    if cfg!(target_os = "android") {
        Some("ダウンロード › Nifuda".into())
    } else if cfg!(target_os = "ios") {
        Some("「ファイル」アプリ › この iPhone 内 › Nifuda".into())
    } else {
        None
    }
}

#[tauri::command]
fn init(share: State<'_, Share>) -> Result<InitState, String> {
    let engine = share.engine()?;
    Ok(InitState {
        id: engine.id(),
        name: engine.device_name(),
        code: engine.code(),
        download_dir: engine.download_dir().to_string_lossy().into_owned(),
        nearby: engine.nearby(),
        mobile: cfg!(mobile),
        save_label: save_label(),
    })
}

#[cfg(not(target_os = "android"))]
#[tauri::command]
async fn pick_files(app: AppHandle) -> Vec<String> {
    app.dialog()
        .file()
        .set_title("送るファイルを選ぶ")
        .blocking_pick_files()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|f| f.into_path().ok())
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

#[cfg(target_os = "android")]
#[tauri::command]
async fn pick_files(app: AppHandle) -> Vec<String> {
    tauri::async_runtime::spawn_blocking(move || android::pick_files(&app))
        .await
        .unwrap_or_default()
}

#[cfg(desktop)]
#[tauri::command]
async fn pick_folders(app: AppHandle) -> Vec<String> {
    app.dialog()
        .file()
        .set_title("送るフォルダを選ぶ")
        .blocking_pick_folders()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|f| f.into_path().ok())
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

#[cfg(mobile)]
#[tauri::command]
async fn pick_folders(_app: AppHandle) -> Vec<String> {
    Vec::new()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PathSummary {
    path: String,
    name: String,
    is_dir: bool,
    /// 中のファイル数（ファイルなら1）
    files: u64,
    size: u64,
}

fn measure(path: &Path) -> (u64, u64) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return (0, 0);
    };
    if meta.is_file() {
        return (1, meta.len());
    }
    if !meta.is_dir() {
        return (0, 0);
    }
    let mut files = 0;
    let mut size = 0;
    if let Ok(children) = std::fs::read_dir(path) {
        for child in children.flatten() {
            let (f, s) = measure(&child.path());
            files += f;
            size += s;
        }
    }
    (files, size)
}

/// 選んだものの名前・件数・大きさを数える（送る前の確認表示用）。
#[tauri::command]
async fn describe_paths(app: AppHandle, paths: Vec<String>) -> Vec<PathSummary> {
    tauri::async_runtime::spawn_blocking(move || {
        paths.into_iter().filter_map(|raw| describe(&app, raw)).collect()
    })
    .await
    .unwrap_or_default()
}

#[cfg(not(target_os = "android"))]
fn describe(_app: &AppHandle, raw: String) -> Option<PathSummary> {
    let path = PathBuf::from(&raw);
    let meta = std::fs::metadata(&path).ok()?;
    let (files, size) = measure(&path);
    Some(PathSummary {
        name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| raw.clone()),
        path: raw,
        is_dir: meta.is_dir(),
        files,
        size,
    })
}

#[cfg(target_os = "android")]
fn describe(app: &AppHandle, raw: String) -> Option<PathSummary> {
    let (name, size) = android::describe(app, &raw)?;
    Some(PathSummary {
        path: raw,
        name,
        is_dir: false,
        files: 1,
        size,
    })
}

#[cfg(not(target_os = "android"))]
fn to_item(_app: &AppHandle, raw: String) -> Result<SendItem, String> {
    Ok(SendItem::Path(PathBuf::from(raw)))
}

#[cfg(target_os = "android")]
fn to_item(app: &AppHandle, raw: String) -> Result<SendItem, String> {
    android::open(app, &raw)
}

#[tauri::command]
fn send(
    app: AppHandle,
    share: State<'_, Share>,
    kind: String,
    target: String,
    paths: Vec<String>,
) -> Result<u64, String> {
    let target = match kind.as_str() {
        "nearby" => Target::Nearby(target),
        "code" => Target::Code(target),
        _ => return Err("送り先の指定が正しくありません".into()),
    };
    let items = paths
        .into_iter()
        .map(|raw| to_item(&app, raw))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(share.engine()?.send_items(target, items))
}

#[tauri::command]
fn respond(share: State<'_, Share>, id: u64, accept: bool) -> Result<(), String> {
    share.engine()?.respond(id, accept);
    Ok(())
}

#[tauri::command]
fn cancel(share: State<'_, Share>, id: u64) -> Result<(), String> {
    share.engine()?.cancel(id);
    Ok(())
}

#[tauri::command]
fn set_name(app: AppHandle, share: State<'_, Share>, name: String) -> Result<String, String> {
    let engine = share.engine()?;
    let name = engine.set_device_name(&name).map_err(|e| e.to_string())?;
    save_settings(&app, engine);
    Ok(name)
}

#[tauri::command]
async fn choose_download_dir(app: AppHandle) -> Result<Option<String>, String> {
    #[cfg(desktop)]
    {
        let picked = app
            .dialog()
            .file()
            .set_title("受け取ったファイルの保存先")
            .blocking_pick_folder()
            .and_then(|f| f.into_path().ok());
        let Some(dir) = picked else { return Ok(None) };
        let share = app.state::<Share>();
        let engine = share.engine()?;
        engine.set_download_dir(dir.clone());
        save_settings(&app, engine);
        Ok(Some(dir.to_string_lossy().into_owned()))
    }
    #[cfg(mobile)]
    {
        let _ = app;
        Ok(None)
    }
}

/// 受け取ったものをファイル管理アプリで見せる。
/// 画面から任意の場所を開けないよう、保存先フォルダの中だけに限る。
#[tauri::command]
fn reveal(app: AppHandle, share: State<'_, Share>, path: Option<String>) -> Result<(), String> {
    let dir = share.engine()?.download_dir();
    if cfg!(mobile) {
        // スマートフォンにはフォルダを開く仕組みが無いので何もしない
        return Ok(());
    }
    let opener = app.opener();
    match path.map(PathBuf::from) {
        Some(p) if p != dir && p.starts_with(&dir) && p.exists() => {
            opener.reveal_item_in_dir(p).map_err(|e| e.to_string())
        }
        _ => {
            let _ = std::fs::create_dir_all(&dir);
            opener
                .open_path(dir.to_string_lossy(), None::<&str>)
                .map_err(|e| e.to_string())
        }
    }
}

/// アプリを終える。進行中の転送は、終了処理の中で取り消される。
#[tauri::command]
fn quit(app: AppHandle) {
    app.exit(0);
}

/// 受け取り終わった後の、端末ごとの仕上げ。
/// Android では「ダウンロード」へ移し、移せなかったら失敗として知らせる。
#[cfg(target_os = "android")]
async fn finish_on_device(app: &AppHandle, event: Event) -> Event {
    // 途中で止まった分は「ダウンロード」へ移さないので、残ったとは知らせない
    if let Event::Failed { id, reason, detail, .. } = event {
        return Event::Failed { id, reason, detail, kept: 0 };
    }
    let Event::Done { id, items, .. } = &event else { return event };
    if items.is_empty() {
        return event;
    }
    let (id, items, app) = (*id, items.clone(), app.clone());
    let moved = tauri::async_runtime::spawn_blocking(move || android::export(&app, &items))
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
    match moved {
        Ok(()) => Event::Done {
            id,
            saved_to: None,
            items: Vec::new(),
        },
        Err(detail) => Event::Failed {
            id,
            reason: FailReason::Io,
            detail: Some(detail),
            kept: 0,
        },
    }
}

#[cfg(not(target_os = "android"))]
async fn finish_on_device(_app: &AppHandle, event: Event) -> Event {
    // ほかの OS では、エンジンが保存先へ直接書いているので何もしない
    event
}

/// 画面上端のメニュー。何もしないと英語の既定のものが出るので、日本語で組む。
#[cfg(target_os = "macos")]
fn japanese_menu(app: &AppHandle) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use tauri::menu::{MenuBuilder, PredefinedMenuItem as Item, SubmenuBuilder};
    let about = Item::about(app, Some("Nifuda について"), None)?;
    let app_menu = SubmenuBuilder::new(app, "Nifuda")
        .item(&about)
        .separator()
        .item(&Item::hide(app, Some("Nifuda を隠す"))?)
        .item(&Item::hide_others(app, Some("ほかを隠す"))?)
        .item(&Item::show_all(app, Some("すべてを表示"))?)
        .separator()
        .item(&Item::quit(app, Some("Nifuda を終了"))?)
        .build()?;
    let edit = SubmenuBuilder::new(app, "編集")
        .item(&Item::undo(app, Some("取り消す"))?)
        .item(&Item::redo(app, Some("やり直す"))?)
        .separator()
        .item(&Item::cut(app, Some("カット"))?)
        .item(&Item::copy(app, Some("コピー"))?)
        .item(&Item::paste(app, Some("ペースト"))?)
        .item(&Item::select_all(app, Some("すべてを選択"))?)
        .build()?;
    let window = SubmenuBuilder::new(app, "ウインドウ")
        .item(&Item::minimize(app, Some("しまう"))?)
        .item(&Item::maximize(app, Some("拡大／縮小"))?)
        .separator()
        .item(&Item::close_window(app, Some("閉じる"))?)
        .build()?;
    MenuBuilder::new(app).items(&[&app_menu, &edit, &window]).build()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // 暗号の実装を最初に一つに決める。スマートフォンでは Tauri 自身が窓を作る時点で
    // HTTPS の部品を組み立てるため、決めていないとそこで落ちる。
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init());
    #[cfg(target_os = "android")]
    let builder = builder.plugin(tauri_plugin_android_fs::init());
    let app = builder
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_menu(japanese_menu(app.handle())?)?;
            let handle = app.handle().clone();
            let settings = load_settings(&handle);
            let data_dir = handle.path().app_data_dir()?;
            // スマートフォンでは、ファイルアプリから見える「書類」フォルダに保存する
            // Android はいったんアプリ専用の場所に受け、終わってから「ダウンロード」へ移す
            #[cfg(target_os = "android")]
            let default_dir = Some(data_dir.join("received"));
            #[cfg(target_os = "ios")]
            let default_dir = handle.path().document_dir().ok();
            #[cfg(desktop)]
            let default_dir = handle.path().download_dir().ok();
            let download_dir = settings
                .download_dir
                .filter(|_| cfg!(desktop))
                .or(default_dir)
                .unwrap_or_else(|| data_dir.join("received"));
            let config = Config {
                device_name: settings.device_name.unwrap_or_else(default_device_name),
                key_path: data_dir.join("device.key"),
                download_dir,
            };

            let started = tauri::async_runtime::block_on(Engine::start(config));
            let share = match started {
                Ok((engine, mut events)) => {
                    let emitter = handle.clone();
                    tauri::async_runtime::spawn(async move {
                        while let Some(event) = events.recv().await {
                            let _ = emitter.emit("share", finish_on_device(&emitter, event).await);
                        }
                    });
                    Share(Ok(engine))
                }
                Err(e) => Share(Err(format!("{e:#}"))),
            };
            app.manage(share);
            Ok(())
        })
        .on_window_event(|window, event| {
            // 転送の途中で閉じようとしたら、止まることを一度だけ確かめる
            if let WindowEvent::CloseRequested { api, .. } = event {
                let active = window
                    .state::<Share>()
                    .engine()
                    .map(|e| e.active_transfers())
                    .unwrap_or(0);
                if active > 0 {
                    api.prevent_close();
                    let _ = window.emit("confirm-close", active);
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            init,
            pick_files,
            pick_folders,
            describe_paths,
            send,
            respond,
            cancel,
            set_name,
            choose_download_dir,
            reveal,
            quit
        ])
        .build(tauri::generate_context!())
        .expect("Nifuda を起動できませんでした");

    app.run(|handle, event| {
        // 最後の窓が閉じるとここに来る。通信をすべて止めてから終わる。
        if let RunEvent::Exit = event {
            if let Ok(engine) = handle.state::<Share>().engine() {
                tauri::async_runtime::block_on(engine.shutdown());
            }
        }
    });
}
