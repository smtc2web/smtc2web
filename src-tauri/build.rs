use std::path::{Path, PathBuf};

/// 版本代号（发行代号）的配置文件。单独成文件而不塞进 tauri.conf.json：
/// 后者由 Tauri 严格校验，未知字段会导致构建失败。
const CODENAME_FILE: &str = "release-codename.json";
/// 各语言包中的占位符，构建时替换为真实代号，
/// 这样代号只需在配置里维护一处，又能在编译期固化进语言包，前端无需额外 IPC 或分块。
const CODENAME_PLACEHOLDER: &str = "__RELEASE_CODENAME__";
/// 相对仓库根目录（即 CARGO_MANIFEST_DIR 的上一级）的语言包目录。
///
/// 这里遍历目录而不是写死清单：新增语言（`src/i18n/locales/*.json`）后无需改动本文件，
/// 代号就会自动注入，避免出现「UI 加了新语言、代号却没跟着走」的遗漏。
const LOCALES_DIR: &str = "src/i18n/locales";

fn main() {
    inject_release_codename();
    tauri_build::build()
}

/// 读取版本代号，并注入 Vite 构建变量与前端回退语言包。
fn inject_release_codename() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    // 清空代号时也要重新构建，避免旧值残留。
    println!("cargo:rerun-if-env-changed=SMTC2WEB_RELEASE_CODENAME");

    let codename = read_codename(&manifest_dir.join(CODENAME_FILE));

    // 显式环境变量优先，便于在 CI 中覆盖代号。
    let codename = std::env::var("SMTC2WEB_RELEASE_CODENAME")
        .map(|v| v.trim().to_string())
        .unwrap_or(codename);

    // 交给 Rust 侧：可通过 env! 读取代号（此前还输出过 VITE_APP_RELEASE_CODENAME，
    // 但 cargo 的 rustc-env 不会传给独立的 Vite 进程，前端始终读不到，已移除；
    // 前端统一从语言包的 about.codename 取号）。
    println!("cargo:rustc-env=SMTC2WEB_RELEASE_CODENAME={codename}");

    let locales_dir = manifest_dir
        .parent()
        .expect("CARGO_MANIFEST_DIR 应位于 src-tauri 目录下")
        .join(LOCALES_DIR);

    // 监听目录本身（而非只监听已存在的文件）：新增语言文件时目录 mtime 变化，
    // 构建脚本才会重跑并给新语言注入代号。只监听文件的话，新语言永远注入不到。
    println!("cargo:rerun-if-changed={}", locales_dir.display());

    for locale_path in locale_files(&locales_dir) {
        // 同时监听文件内容：代号改动后重新注入依赖这一步。
        // 注意内容改写不会改变目录 mtime，因此不会因为本脚本自己的写入而反复重跑。
        println!("cargo:rerun-if-changed={}", locale_path.display());
        if let Err(e) = write_codename(&locale_path, &codename) {
            println!(
                "cargo:warning=写入版本代号到 {} 失败：{e}",
                locale_path.display()
            );
        }
    }
}

/// 列出语言包目录下的全部 `*.json`（按文件名排序，保证构建输出稳定）。
///
/// 目录缺失时返回空列表并告警，不中断构建——与「配置缺失仅告警」的既有约定一致。
fn locale_files(dir: &Path) -> Vec<PathBuf> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            println!(
                "cargo:warning=读取语言包目录 {} 失败：{e}",
                dir.display()
            );
            return Vec::new();
        }
    };

    let mut files: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    files.sort();
    files
}

/// 读取 `release-codename.json` 的 `codename`；文件缺失或格式错误时返回空串（不中断构建）。
fn read_codename(path: &Path) -> String {
    println!("cargo:rerun-if-changed={}", path.display());

    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return String::new(),
        Err(e) => {
            println!("cargo:warning=读取 {} 失败：{e}", path.display());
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
            println!("cargo:warning=解析 {} 失败：{e}", path.display());
            String::new()
        }
    }
}

/// 按 JSON 字符串规则转义（不含首尾引号），确保写回语言包后仍是合法 JSON。
fn json_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// 把语言包中的占位符替换为代号。
///
/// 占位符被替换后不会还原，因此后续构建（包括 cargo 复用缓存的场景）读到的是
/// 上一次编译期就已固化的代号。代号变动需要重新生成占位符，`scripts/set-codename.mjs`
/// 负责这件事。
fn write_codename(path: &Path, codename: &str) -> std::io::Result<()> {
    let content = std::fs::read_to_string(path)?;
    if !content.contains(CODENAME_PLACEHOLDER) {
        return Ok(());
    }

    // 代号来自配置，按 JSON 字符串字面量转义，保证写回后仍是合法 JSON。
    // 注意不能用 to_string：serde_json 会反转义 `\"`，写回后 `"` 会破坏 JSON 字面量，
    // 控制字符也不会被转义。这里逐字符按 JSON 规则转义。
    //
    // json_escape 的结果本身不含首尾引号（由语言包里的字面量提供），此处不要再
    // trim 引号：代号以 `"` 结尾时，转义产物是 `\"`，再裁掉末尾的 `"` 就只剩一个
    // 裸反斜杠，会把后面的闭合引号转义掉，写出的语言包便不再是合法 JSON。
    let escaped = json_escape(codename);
    let updated = content.replace(CODENAME_PLACEHOLDER, &escaped);

    std::fs::write(path, updated)
}
