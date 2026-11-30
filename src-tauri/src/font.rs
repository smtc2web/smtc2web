use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

pub fn list_system_fonts() -> Vec<String> {
    // Linux 的字体通常按厂商/字族放在子目录中（如 /usr/share/fonts/noto），
    // 必须递归扫描。优先使用 fontconfig：既能覆盖非标准目录，也避免为了
    // 读取字体名而把整个字体目录（可能数百 MB）全部读入内存。
    #[cfg(target_os = "linux")]
    if let Some(names) = fontconfig_families() {
        return names;
    }

    let mut font_paths = Vec::new();
    let mut visited = HashSet::new();
    for dir in system_font_dirs() {
        collect_font_paths(&dir, &mut visited, &mut font_paths);
    }

    let mut names = BTreeSet::new();
    for path in font_paths {
        let Ok(data) = fs::read(&path) else {
            continue;
        };
        if let Some(name) = parse_font_family(&data) {
            names.insert(name);
        }
        if path
            .extension()
            .is_some_and(|ext| ext.to_string_lossy().eq_ignore_ascii_case("ttc"))
            && let Some(collect) = parse_ttc_families(&data)
        {
            names.extend(collect);
        }
    }

    names.into_iter().collect()
}

/// 递归收集字体文件，跳过非字体文件和重复的目录（符号链接可能形成循环）。
fn collect_font_paths(dir: &Path, visited: &mut HashSet<PathBuf>, paths: &mut Vec<PathBuf>) {
    let canonical = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if !visited.insert(canonical) {
        return;
    }

    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = fs::metadata(&path) else {
            continue;
        };
        if metadata.is_dir() {
            collect_font_paths(&path, visited, paths);
        } else if metadata.is_file() && is_font_file(&path) {
            paths.push(path);
        }
    }
}

fn is_font_file(path: &Path) -> bool {
    path.extension()
        .map(|ext| {
            let ext = ext.to_string_lossy().to_ascii_lowercase();
            matches!(ext.as_str(), "ttf" | "otf" | "ttc")
        })
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn fontconfig_families() -> Option<Vec<String>> {
    let output = std::process::Command::new("fc-list")
        .args(["--format", r"%{family[0]}\n"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }

    let families = parse_fontconfig_families(&String::from_utf8_lossy(&output.stdout));
    (!families.is_empty()).then_some(families)
}

#[cfg(target_os = "linux")]
fn parse_fontconfig_families(stdout: &str) -> Vec<String> {
    let names: BTreeSet<&str> = stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    names.into_iter().map(str::to_string).collect()
}

fn parse_font_family(data: &[u8]) -> Option<String> {
    let face = ttf_parser::Face::parse(data, 0).ok()?;
    for name in face.names() {
        if name.name_id == 1
            && let Some(s) = name.to_string()
        {
            return Some(s);
        }
    }
    None
}

fn parse_ttc_families(data: &[u8]) -> Option<Vec<String>> {
    let count = ttf_parser::fonts_in_collection(data)?;
    let mut names = Vec::with_capacity(count as usize);
    for i in 0..count {
        if let Ok(face) = ttf_parser::Face::parse(data, i) {
            for name in face.names() {
                if name.name_id == 1
                    && let Some(s) = name.to_string()
                {
                    names.push(s);
                    break;
                }
            }
        }
    }
    if names.is_empty() { None } else { Some(names) }
}

fn system_font_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    #[cfg(target_os = "windows")]
    {
        if let Ok(windir) = std::env::var("WINDIR") {
            dirs.push(PathBuf::from(windir).join("Fonts"));
        }
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            dirs.push(
                PathBuf::from(local)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Fonts"),
            );
        }
    }

    #[cfg(target_os = "macos")]
    {
        dirs.push(PathBuf::from("/System/Library/Fonts"));
        dirs.push(PathBuf::from("/Library/Fonts"));
        if let Ok(home) = std::env::var("HOME") {
            dirs.push(PathBuf::from(home).join("Library").join("Fonts"));
        }
    }

    #[cfg(target_os = "linux")]
    {
        dirs.push(PathBuf::from("/usr/share/fonts"));
        dirs.push(PathBuf::from("/usr/local/share/fonts"));
        if let Ok(home) = std::env::var("HOME") {
            dirs.push(PathBuf::from(&home).join(".fonts"));
            dirs.push(
                PathBuf::from(&home)
                    .join(".local")
                    .join("share")
                    .join("fonts"),
            );
        }
    }

    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_fonts_in_nested_directories() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("vendor").join("family");
        fs::create_dir_all(&nested).unwrap();

        let font = nested.join("Demo.TTF");
        fs::write(&font, b"not a real font").unwrap();
        fs::write(dir.path().join("readme.txt"), b"ignored").unwrap();

        let mut paths = Vec::new();
        collect_font_paths(dir.path(), &mut HashSet::new(), &mut paths);

        assert_eq!(paths, vec![font]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn parses_and_deduplicates_fontconfig_output() {
        assert_eq!(
            parse_fontconfig_families("Noto Sans\n\nDejaVu Sans\nNoto Sans\n"),
            vec!["DejaVu Sans".to_string(), "Noto Sans".to_string()]
        );
    }
}
