//! Android だけの処理。
//!
//! Android では、利用者が選んだファイルは `content://` で始まる場所として渡され、
//! ふつうのパスでは開けない。受け取ったファイルも、ほかのアプリから見える
//! 「ダウンロード」へは専用の手続きで書く必要がある。

use std::path::{Path, PathBuf};

use nifuda_core::SendItem;
use tauri::AppHandle;
use tauri_plugin_android_fs::{AndroidFsExt, FsUri, PublicGeneralPurposeDir};

/// 「ダウンロード」の中に作る、このアプリ用のフォルダ名。
pub const FOLDER: &str = "Nifuda";

/// ファイル選択を開く。戻り値は、選ばれた場所を文字列にしたもの。
pub fn pick_files(app: &AppHandle) -> Vec<String> {
    app.android_fs()
        .picker()
        .pick_files(None, &["*/*"], false)
        .unwrap_or_default()
        .iter()
        .filter_map(|uri| serde_json::to_string(uri).ok())
        .collect()
}

fn parse(raw: &str) -> Result<FsUri, String> {
    serde_json::from_str(raw).map_err(|_| "ファイルの場所が正しくありません".to_string())
}

/// 名前と大きさを調べる。
pub fn describe(app: &AppHandle, raw: &str) -> Option<(String, u64)> {
    let uri = parse(raw).ok()?;
    let fs = app.android_fs();
    Some((fs.get_name_or_last_path_segment(&uri), fs.get_len(&uri).ok()?))
}

/// 送るために開く。
pub fn open(app: &AppHandle, raw: &str) -> Result<SendItem, String> {
    let uri = parse(raw)?;
    let fs = app.android_fs();
    let name = fs.get_name_or_last_path_segment(&uri);
    let file = fs.open_file_readable(&uri).map_err(|e| format!("{name}: {e}"))?;
    let size = file.metadata().map(|m| m.len()).map_err(|e| e.to_string())?;
    Ok(SendItem::File { name, size, file })
}

fn files_under(path: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    if path.is_dir() {
        let mut children: Vec<_> = std::fs::read_dir(path)?.collect::<Result<_, _>>()?;
        children.sort_by_key(|e| e.file_name());
        for child in children {
            files_under(&child.path(), out)?;
        }
    } else {
        out.push(path.to_path_buf());
    }
    Ok(())
}

/// アプリ専用の場所に受け取ったものを「ダウンロード > Nifuda」へ移す。
pub fn export(app: &AppHandle, items: &[String]) -> Result<(), String> {
    let fs = app.android_fs();
    let storage = fs.public_storage();
    // 古い Android だけ、書き込みの許可を尋ねる（新しい Android では何も出ない）
    let _ = storage.request_permission();

    for item in items {
        let root = PathBuf::from(item);
        let base = root.parent().unwrap_or(Path::new("")).to_path_buf();
        let mut files = Vec::new();
        files_under(&root, &mut files).map_err(|e| e.to_string())?;
        for file in files {
            let rel = Path::new(FOLDER).join(file.strip_prefix(&base).unwrap_or(&file));
            let uri = storage
                .create_new_file(None, PublicGeneralPurposeDir::Download, &rel, None)
                .map_err(|e| e.to_string())?;
            let mut to = fs.open_file_writable(&uri).map_err(|e| e.to_string())?;
            let mut from = std::fs::File::open(&file).map_err(|e| e.to_string())?;
            std::io::copy(&mut from, &mut to).map_err(|e| e.to_string())?;
        }
        if root.is_dir() {
            let _ = std::fs::remove_dir_all(&root);
        } else {
            let _ = std::fs::remove_file(&root);
        }
    }
    Ok(())
}
