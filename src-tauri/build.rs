use std::path::{Path, PathBuf};

/// 版本代号（发行代号）的配置文件。单独成文件而不塞进 tauri.conf.json：
/// 后者由 Tauri 严格校验，未知字段会导致构建失败。
const CODENAME_FILE: &str = "release-codename.json";
/// 前端回退语言包中的占位符，构建时替换为真实代号，
/// 这样代号只需在配置里维护一处，又能在编译期固化进语言包，前端无需额外 IPC 或分块。
const CODENAME_PLACEHOLDER: &str = "__RELEASE_CODENAME__";
/// 相对仓库根目录（即 CARGO_MANIFEST_DIR 的上一级）。
const FALLBACK_LOCALE: &str = "src/i18n/locales/zh-CN.json";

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

    // 交给 Vite：纯网页预览等非 Tauri 构建同样能拿到代号。
    println!("cargo:rustc-env=SMTC2WEB_RELEASE_CODENAME={codename}");
    println!("cargo:rustc-env=VITE_APP_RELEASE_CODENAME={codename}");

    let locale_path = manifest_dir
        .parent()
        .expect("CARGO_MANIFEST_DIR 应位于 src-tauri 目录下")
        .join(FALLBACK_LOCALE);
    if let Err(e) = write_codename(&locale_path, &codename) {
        println!(
            "cargo:warning=写入版本代号到 {} 失败：{e}",
            locale_path.display()
        );
    }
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
    let encoded = json_escape(codename);
    let escaped = encoded.trim_matches('"');
    let updated = content.replace(CODENAME_PLACEHOLDER, escaped);

    std::fs::write(path, updated)
}
