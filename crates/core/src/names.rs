//! 受け取るファイル名の無害化と、保存先の重複回避。
//!
//! 相手から届く名前は信用しない。`..` や絶対パスで保存先フォルダの外へ
//! 書き込まれないよう、必ずここを通してから使う。

use std::path::{Path, PathBuf};

const WINDOWS_RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// パスの1要素を、どのOSでも安全なファイル名にする。
fn clean_component(raw: &str) -> Option<String> {
    let mut s: String = raw
        .chars()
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
    Some(truncate_bytes(&s, 200))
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

/// `dir` の中でまだ使われていない名前を返す。`写真.jpg` があれば `写真 (2).jpg`。
pub fn unique_name(dir: &Path, name: &str, taken: &dyn Fn(&str) -> bool) -> String {
    let exists = |n: &str| {
        taken(n) || dir.join(n).exists() || dir.join(format!("{n}{PART_SUFFIX}")).exists()
    };
    if !exists(name) {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    for n in 2u32.. {
        let candidate = format!("{stem} ({n}){ext}");
        if !exists(&candidate) {
            return candidate;
        }
    }
    unreachable!()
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

/// 端末名を mDNS に載せられる長さに整える。
pub fn clean_device_name(raw: &str) -> String {
    let s: String = raw
        .chars()
        .filter(|c| !c.is_control() && *c != '|')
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
    fn unique_name_counts_up() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("写真.jpg"), b"x").unwrap();
        let none = |_: &str| false;
        assert_eq!(unique_name(dir.path(), "写真.jpg", &none), "写真 (2).jpg");
        assert_eq!(unique_name(dir.path(), "別.jpg", &none), "別.jpg");
        let taken = |n: &str| n == "別.jpg";
        assert_eq!(unique_name(dir.path(), "別.jpg", &taken), "別 (2).jpg");
    }
}
