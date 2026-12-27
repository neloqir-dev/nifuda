//! 受け取るファイル名の無害化と、保存先の重複回避。
//!
//! 相手から届く名前は信用しない。`..` や絶対パスで保存先フォルダの外へ
//! 書き込まれないよう、必ずここを通してから使う。

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
};

const WINDOWS_RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// 文字の並ぶ向きを変える、目に見えない文字。
/// `見積書[向きを逆に]fdp.exe` が「見積書exe.pdf」に見えるので、名前からは取りのぞく。
fn is_direction_mark(c: char) -> bool {
    matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// パスの1要素を、どのOSでも安全なファイル名にする。
fn clean_component(raw: &str) -> Option<String> {
    let mut s: String = raw
        .chars()
        .filter(|c| !is_direction_mark(*c))
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' | '/' | '\\' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    // Windows は末尾の空白とピリオドを黙って落とすので先に落としておく
    while s.ends_with(' ') || s.ends_with('.') {
        s.pop();
    }
    let s = s.trim_start().to_string();
    if s.is_empty() || s == "." || s == ".." {
        return None;
    }
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    if WINDOWS_RESERVED.contains(&stem.as_str()) {
        return Some(format!("_{s}"));
    }
    // 長すぎる名前は多くのファイルシステムで作れない（255バイトまで）
    Some(shorten(&s, 200))
}

/// 長い名前を縮める。`.pdf` などの拡張子は残す（無くなると開けなくなる）。
fn shorten(name: &str, max: usize) -> String {
    if name.len() <= max {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 && name.len() - i <= 32 && !name[i..].contains(char::is_whitespace) => {
            name.split_at(i)
        }
        _ => (name, ""),
    };
    let stem = truncate_bytes(stem, max - ext.len());
    format!("{}{ext}", stem.trim_end_matches([' ', '.']))
}

fn truncate_bytes(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

/// 相手が送ってきた相対パス（`/` 区切り）を、安全な要素の並びに直す。
pub fn sanitize_relative(raw: &str) -> Vec<String> {
    let parts: Vec<String> = raw
        .split(['/', '\\'])
        .filter_map(clean_component)
        .collect();
    if parts.is_empty() {
        vec!["file".to_string()]
    } else {
        parts
    }
}

/// 名前に番号を付ける。1番目はそのまま、2番目からは `写真 (2).jpg`。
pub fn numbered(name: &str, n: u32) -> String {
    if n < 2 {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    format!("{stem} ({n}){ext}")
}

/// その名前が使われているか。リンク切れのシンボリックリンクも「ある」と数える。
fn taken(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// 書き込み途中のファイルに付ける接尾辞。完了したら外す。
pub const PART_SUFFIX: &str = ".part";

pub fn part_path(final_path: &Path) -> PathBuf {
    let mut name = final_path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(PART_SUFFIX);
    final_path.with_file_name(name)
}

/// macOS で「外から来たファイル」の印を付ける。アプリなどを開く前に OS が確かめるようになる。
/// 印を付けられない保存先もあるので、失敗しても受け取りは続ける。
#[cfg(target_os = "macos")]
fn mark_from_outside(path: &Path) {
    use std::{
        ffi::{c_char, c_int, c_void, CString},
        os::unix::ffi::OsStrExt,
    };
    extern "C" {
        fn setxattr(
            path: *const c_char,
            name: *const c_char,
            value: *const c_void,
            size: usize,
            position: u32,
            options: c_int,
        ) -> c_int;
    }
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let value = format!("0081;{now:08x};Nifuda;");
    // SAFETY: 渡す場所はどれも、この呼び出しの間は生きている。長さは value のもの。
    unsafe {
        setxattr(
            path.as_ptr(),
            c"com.apple.quarantine".as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
            0,
        );
    }
}

#[cfg(not(target_os = "macos"))]
fn mark_from_outside(_path: &Path) {}

/// 書き込み中のファイル。`tmp` を持っている間、`dest` の名前はほかの受け取りに取られない。
pub struct Claim {
    pub tmp: PathBuf,
    pub dest: PathBuf,
}

/// 1回の受け取りの保存先を決める。既にある名前は上書きせず、番号を付けて避ける。
///
/// 空いているかを先に調べて後で書くと、その間にほかの受け取りが同じ名前を使う。
/// そこで、新しく作れた時だけ成功する開き方で、書く直前に名前を取る。
/// 大文字と小文字を区別しない保存先でも、判断はファイルシステムに任せられる。
///
/// どの操作も途中で待たない（取り消しで、作ったものの記録が抜けないように）。
pub struct Placer {
    dir: PathBuf,
    /// 相手が付けた一番上のフォルダ名 → 実際に作ったフォルダ
    folders: HashMap<String, PathBuf>,
    /// その中に、もう作ったフォルダ
    made: HashSet<PathBuf>,
    /// 名前ごとの、次に試す番号
    next: HashMap<PathBuf, u32>,
    /// 保存先の直下にできたもの
    items: Vec<PathBuf>,
}

impl Placer {
    pub fn new(dir: PathBuf) -> Self {
        Placer {
            dir,
            folders: HashMap::new(),
            made: HashSet::new(),
            next: HashMap::new(),
            items: Vec::new(),
        }
    }

    /// 相手が送ってきた相対パスから保存先を決め、書き込み途中のファイルを作る。
    pub fn claim(&mut self, raw: &str) -> io::Result<(File, Claim)> {
        let mut parts = sanitize_relative(raw);
        let name = parts.pop().unwrap_or_else(|| "file".to_string());
        let parent = self.folder(&parts)?;
        let (file, claim) = self.claim_in(&parent, &name)?;
        mark_from_outside(&claim.tmp);
        Ok((file, claim))
    }

    /// 中身の無いフォルダを作る。
    pub fn empty_folder(&mut self, raw: &str) -> io::Result<()> {
        self.folder(&sanitize_relative(raw)).map(|_| ())
    }

    /// 保存先の中のフォルダを、無ければ作る。
    fn folder(&mut self, parts: &[String]) -> io::Result<PathBuf> {
        let Some((top, rest)) = parts.split_first() else {
            return Ok(self.dir.clone());
        };
        let mut path = match self.folders.get(top) {
            Some(made) => made.clone(),
            None => {
                let made = self.make_folder(top)?;
                mark_from_outside(&made);
                self.folders.insert(top.clone(), made.clone());
                self.items.push(made.clone());
                made
            }
        };
        for part in rest {
            path.push(part);
            if !self.made.contains(&path) {
                std::fs::create_dir_all(&path)?;
                mark_from_outside(&path);
                self.made.insert(path.clone());
            }
        }
        Ok(path)
    }

    fn make_folder(&mut self, name: &str) -> io::Result<PathBuf> {
        loop {
            let path = self.candidate(&self.dir.clone(), name);
            match std::fs::create_dir(&path) {
                Ok(()) => return Ok(path),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
    }

    fn claim_in(&mut self, parent: &Path, name: &str) -> io::Result<(File, Claim)> {
        loop {
            let dest = self.candidate(parent, name);
            if taken(&dest) {
                continue;
            }
            let tmp = part_path(&dest);
            let file = match File::create_new(&tmp) {
                Ok(file) => file,
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(io::Error::new(e.kind(), format!("{}: {e}", tmp.display()))),
            };
            // 途中のファイルを取った後で、完成品の有無をもう一度見る。
            // 上で調べてから取るまでの間に、ほかの受け取りが書き終えることがある。
            if taken(&dest) {
                drop(file);
                let _ = std::fs::remove_file(&tmp);
                continue;
            }
            return Ok((file, Claim { tmp, dest }));
        }
    }

    fn candidate(&mut self, parent: &Path, name: &str) -> PathBuf {
        let n = self.next.entry(parent.join(name)).or_insert(1);
        let path = parent.join(numbered(name, *n));
        *n += 1;
        path
    }

    /// 書き終えたファイルを、本当の名前にする。
    /// 書いている間に同じ名前のものが置かれていたら、別の番号を取り直す。
    pub fn finish(&mut self, claim: Claim) -> io::Result<()> {
        let Claim { tmp, mut dest } = claim;
        let mut from = tmp;
        while taken(&dest) {
            let parent = dest.parent().unwrap_or(&self.dir).to_path_buf();
            let name = dest
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let (file, fresh) = self.claim_in(&parent, &name)?;
            drop(file);
            if let Err(e) = std::fs::rename(&from, &fresh.tmp) {
                let _ = std::fs::remove_file(&fresh.tmp);
                return Err(e);
            }
            from = fresh.tmp;
            dest = fresh.dest;
        }
        if let Err(e) = std::fs::rename(&from, &dest) {
            let _ = std::fs::remove_file(&from);
            return Err(e);
        }
        if dest.parent() == Some(self.dir.as_path()) {
            self.items.push(dest);
        }
        Ok(())
    }

    /// 画面で「開く」ときに見せる場所と、保存先の直下にできたものの一覧。
    pub fn into_result(self) -> (PathBuf, Vec<PathBuf>) {
        let mut items = self.items;
        items.sort();
        let shown = match items.as_slice() {
            [only] => only.clone(),
            _ => self.dir,
        };
        (shown, items)
    }
}

/// 端末名を mDNS に載せられる長さに整える。
pub fn clean_device_name(raw: &str) -> String {
    let s: String = raw
        .chars()
        .filter(|c| !c.is_control() && !is_direction_mark(*c) && *c != '|')
        .collect();
    let s = s.trim();
    if s.is_empty() {
        "名前のない端末".to_string()
    } else {
        truncate_bytes(s, 120)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn traversal_is_removed() {
        assert_eq!(sanitize_relative("../../etc/passwd"), ["etc", "passwd"]);
        assert_eq!(sanitize_relative("/abs/path.txt"), ["abs", "path.txt"]);
        assert_eq!(sanitize_relative("a\\..\\b.txt"), ["a", "b.txt"]);
        assert_eq!(sanitize_relative("C:\\x.txt"), ["C_", "x.txt"]);
        assert_eq!(sanitize_relative(".."), ["file"]);
        assert_eq!(sanitize_relative(""), ["file"]);
    }

    #[test]
    fn windows_names_are_made_safe() {
        assert_eq!(sanitize_relative("CON.txt"), ["_CON.txt"]);
        assert_eq!(sanitize_relative("a?b*.txt. "), ["a_b_.txt"]);
    }

    #[test]
    fn long_names_keep_their_extension() {
        let long = format!("{}.pdf", "あ".repeat(80));
        let name = sanitize_relative(&long).remove(0);
        assert!(name.ends_with("あ.pdf"), "{name}");
        assert!(name.len() <= 200);
        // 拡張子と言えない長さの「.」より後ろは、ふつうの文字として切る
        let odd = format!("a.{}", "b".repeat(300));
        assert_eq!(sanitize_relative(&odd)[0].len(), 200);
        // 切った所に空白やピリオドが残らない
        let gap = format!("{} {}.txt", "a".repeat(195), "b".repeat(50));
        assert_eq!(sanitize_relative(&gap), [format!("{}.txt", "a".repeat(195))]);
    }

    #[test]
    fn direction_marks_are_removed() {
        assert_eq!(sanitize_relative("見積書\u{202E}fdp.exe"), ["見積書fdp.exe"]);
        assert_eq!(clean_device_name("A\u{2066}さん"), "Aさん");
    }

    #[test]
    fn empty_folders_are_made_next_to_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut placer = Placer::new(dir.path().to_path_buf());
        placer.empty_folder("写真/空/中").unwrap();
        put(&mut placer, "写真/a.txt", "a");
        assert!(dir.path().join("写真/空/中").is_dir());
        assert_eq!(read(dir.path(), "写真/a.txt"), "a");
        assert_eq!(placer.into_result().1.len(), 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn received_files_are_marked_as_from_outside() {
        let dir = tempfile::tempdir().unwrap();
        let mut placer = Placer::new(dir.path().to_path_buf());
        put(&mut placer, "写真/旅行/a.txt", "a");
        for path in ["写真", "写真/旅行", "写真/旅行/a.txt"] {
            let out = std::process::Command::new("/usr/bin/xattr")
                .args(["-p", "com.apple.quarantine"])
                .arg(dir.path().join(path))
                .output()
                .unwrap();
            let value = String::from_utf8_lossy(&out.stdout).into_owned();
            assert!(value.starts_with("0081;") && value.contains(";Nifuda;"), "{path}: {value}");
        }
    }

    fn put(placer: &mut Placer, raw: &str, body: &str) {
        let (mut file, claim) = placer.claim(raw).unwrap();
        file.write_all(body.as_bytes()).unwrap();
        drop(file);
        placer.finish(claim).unwrap();
    }

    fn read(dir: &Path, name: &str) -> String {
        std::fs::read_to_string(dir.join(name)).unwrap()
    }

    #[test]
    fn unique_name_counts_up() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("写真.jpg"), b"x").unwrap();
        let mut placer = Placer::new(dir.path().to_path_buf());
        put(&mut placer, "写真.jpg", "a");
        put(&mut placer, "別.jpg", "b");
        put(&mut placer, "別.jpg", "c");
        assert_eq!(read(dir.path(), "写真.jpg"), "x");
        assert_eq!(read(dir.path(), "写真 (2).jpg"), "a");
        assert_eq!(read(dir.path(), "別.jpg"), "b");
        assert_eq!(read(dir.path(), "別 (2).jpg"), "c");
        assert_eq!(placer.into_result().1.len(), 3);
    }

    #[test]
    fn two_receivers_never_get_the_same_name() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = Placer::new(dir.path().to_path_buf());
        let mut b = Placer::new(dir.path().to_path_buf());
        let (_f1, one) = a.claim("a.txt").unwrap();
        let (_f2, two) = b.claim("a.txt").unwrap();
        assert_ne!(one.dest, two.dest);
        let (_f3, one) = a.claim("写真/a.txt").unwrap();
        let (_f4, two) = b.claim("写真/a.txt").unwrap();
        assert_ne!(one.dest, two.dest);
    }

    #[test]
    fn file_placed_while_receiving_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let mut placer = Placer::new(dir.path().to_path_buf());
        let (mut file, claim) = placer.claim("a.txt").unwrap();
        file.write_all(b"received").unwrap();
        drop(file);
        std::fs::write(dir.path().join("a.txt"), b"mine").unwrap();
        placer.finish(claim).unwrap();
        assert_eq!(read(dir.path(), "a.txt"), "mine");
        assert_eq!(read(dir.path(), "a (2).txt"), "received");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }
}
