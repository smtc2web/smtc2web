use std::path::{Path, PathBuf};

/// 版本代号（发行代号）的配置文件。单独成文件而不塞进 tauri.conf.json：
/// 后者由 Tauri 严格校验，未知字段会导致构建失败。
const CODENAME_FILE: &str = "release-codename.json";

fn main() {
    inject_release_codename();
    tauri_build::build()
}

/// 读取版本代号并以编译期环境变量提供给 Rust 侧。
///
/// 这里**不写任何文件**：前端通过 `get_release_codename` 命令在运行时取值。
/// 早期实现会在编译期把代号替换进 `src/i18n/locales/*.json` 的占位符，副作用有三：
/// 每次 cargo 构建都会改写工作区源码（污染 git status、易误提交）、
/// 注入发生在 `beforeBuildCommand` 之后导致发布版打包到旧值、
/// 还要额外维护占位符的恢复流程。改为运行时读取后这些都不再需要。
fn inject_release_codename() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let config_path = manifest_dir.join(CODENAME_FILE);
    // 通过环境变量覆盖代号时也要重新构建，否则会沿用上一次注入的旧值。
    println!("cargo:rerun-if-env-changed=SMTC2WEB_RELEASE_CODENAME");

    let codename = read_codename(&config_path);
    // 显式环境变量优先，便于在 CI 中覆盖代号。
    let codename = std::env::var("SMTC2WEB_RELEASE_CODENAME")
        .map(|v| v.trim().to_string())
        .unwrap_or(codename);
    // `cargo:rustc-env=` 是逐行协议，值里出现换行会破坏输出，
    // 因此把控制字符折成空格并压缩空白（代号本身是短标签，不会因此失真）。
    let codename = sanitize(&codename);

    // 供 `commands::get_release_codename` 通过 env! 读取。
    println!("cargo:rustc-env=SMTC2WEB_RELEASE_CODENAME={codename}");
}

/// 去掉控制字符并压缩空白，保证值可以安全地写进 `cargo:rustc-env=`。
fn sanitize(value: &str) -> String {
    value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// 读取 `release-codename.json` 的 `codename`；文件缺失或格式错误时返回空串（不中断构建）。
fn read_codename(path: &Path) -> String {
    println!("cargo:rerun-if-changed={}", path.display());

    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return String::new(),
        Err(e) => {
            println!("cargo:warning=Failed to read {}: {e}", path.display());
            return String::new();
        }
    };

    match serde_json::from_str::<serde_json::Value>(&raw) {
        Ok(conf) => conf
            .get("codename")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim()
            .to_string(),
        Err(e) => {
            println!("cargo:warning=Failed to parse {}: {e}", path.display());
            String::new()
        }
    }
}
