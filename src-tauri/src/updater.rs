use crate::{log_info, log_warn};
use serde::Serialize;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::{Update, UpdaterExt};

/// 博客更新日志地址前缀。
const BLOG_POSTS_BASE: &str = "https://smtc2web.org/posts";
/// 单个博客页面允许读取的最大 HTML 大小。
const MAX_CHANGELOG_HTML_BYTES: usize = 512 * 1024;
/// 展示给前端的更新日志最大字符数，避免超长文章撑爆弹窗。
const MAX_CHANGELOG_CHARS: usize = 20_000;

/// 暂存 `check` 得到的待安装更新，供 `start_update` 使用。
#[derive(Default)]
pub struct PendingUpdate(pub Mutex<Option<Update>>);

/// 返回给前端的检查结果
#[derive(Debug, Serialize, Clone)]
pub struct UpdateCheckResult {
    /// 是否有可用更新
    pub has_update: bool,
    /// 当前版本
    pub current_version: String,
    /// 最新版本
    pub latest_version: String,
    /// 更新说明
    pub notes: Option<String>,
    /// 错误信息（如果有）
    pub error: Option<String>,
    /// 是否由 Flatpak 等外部包管理器负责更新（此时应用内更新不可用）
    pub managed_by_flatpak: bool,
}

/// 更新下载进度事件负载
#[derive(Debug, Serialize, Clone)]
pub struct UpdateProgress {
    /// 已下载字节数
    pub downloaded: u64,
    /// 总字节数（服务器未提供时为 null）
    pub total: Option<u64>,
    /// 百分比（0–100，总大小未知时为 null）
    pub percent: Option<f64>,
}

/// 本模块注册的命令名，用于路由（见 [`crate::dispatch`]），须与 [`command_routes`] 一致。
pub(crate) static COMMANDS: &[&str] = &["check_update", "start_update"];

// 本模块命令的路由表。`generate_handler!` 生成的 `__cmd__*` 宏只在本模块可见，
// 因此必须在这里展开；新增命令时与上方 COMMANDS 同步补一行。
macro_rules! command_routes_inner {
    () => {
        tauri::generate_handler![check_update, start_update]
    };
}

/// 本模块的命令处理器（在定义处展开 `generate_handler!`，见 [`crate::dispatch`]）。
pub(crate) fn command_routes(invoke: tauri::ipc::Invoke<tauri::Wry>) -> bool {
    let routes: fn(tauri::ipc::Invoke<tauri::Wry>) -> bool = command_routes_inner!();
    routes(invoke)
}

/// 手动检查更新。更新源、签名校验均由 Tauri updater 插件管理。
///
/// 发现新版本后，会从官方博客拉取对应版本的更新日志：
/// 中文（简体 / 繁体）使用中文文章，其余语言使用英文文章。
/// 博客不可用时回退到更新包自带的 `body`。
#[tauri::command]
pub async fn check_update(
    app: AppHandle,
    locale: Option<String>,
) -> Result<UpdateCheckResult, String> {
    let current = app.package_info().version.to_string();

    // Flatpak 应用目录只读，且由 Flatpak 统一管理更新，不能在应用内安装更新包。
    if crate::is_flatpak() {
        log_info!("Flatpak environment detected; skipping in-app update check (updates are managed by Flatpak)");
        return Ok(UpdateCheckResult {
            has_update: false,
            current_version: current.clone(),
            latest_version: current,
            notes: None,
            error: None,
            managed_by_flatpak: true,
        });
    }

    let updater = app.updater().map_err(|e| format!("更新器不可用: {}", e))?;

    match updater.check().await {
        Ok(Some(update)) => {
            log_info!(
                "New version found: {} -> {}",
                update.current_version,
                update.version
            );

            let use_chinese = locale.as_deref().unwrap_or_default().starts_with("zh");
            let blog_notes = fetch_blog_changelog(&update.version, use_chinese).await;
            if blog_notes.is_none() {
                log_warn!(
                    "Failed to fetch changelog for v{} from blog; falling back to release notes",
                    update.version
                );
            }

            let result = UpdateCheckResult {
                has_update: true,
                current_version: update.current_version.clone(),
                latest_version: update.version.clone(),
                notes: blog_notes.or_else(|| update.body.clone()),
                error: None,
                managed_by_flatpak: false,
            };
            *app.state::<PendingUpdate>().0.lock().unwrap() = Some(update);
            Ok(result)
        }
        Ok(None) => {
            *app.state::<PendingUpdate>().0.lock().unwrap() = None;
            Ok(UpdateCheckResult {
                has_update: false,
                current_version: current.clone(),
                latest_version: current,
                notes: None,
                error: None,
                managed_by_flatpak: false,
            })
        }
        Err(e) => {
            *app.state::<PendingUpdate>().0.lock().unwrap() = None;
            Ok(UpdateCheckResult {
                has_update: false,
                current_version: current,
                latest_version: String::new(),
                notes: None,
                error: Some(format!("检查更新失败: {}", e)),
                managed_by_flatpak: false,
            })
        }
    }
}

/// 下载并安装待处理的更新，过程中通过 `update-progress` 事件上报进度。
#[tauri::command]
pub async fn start_update(app: AppHandle) -> Result<(), String> {
    if crate::is_flatpak() {
        return Err("Flatpak 版本由 Flatpak 管理更新，请通过软件管理器更新".to_string());
    }

    let update = app
        .state::<PendingUpdate>()
        .0
        .lock()
        .unwrap()
        .take()
        .ok_or("没有待安装的更新，请先检查更新")?;

    log_info!("Starting download and install of update: {}", update.version);

    let downloaded = std::sync::Arc::new(AtomicU64::new(0));

    // Linux 上 deb/rpm 由本模块自行安装：Tauri 默认直接执行 `rpm -U`，
    // 而 Fedora 默认 `%_pkgverify_level all` 会拒绝未签名的 RPM，使更新必然
    // 失败。这里仍先用 `download` 让 updater 校验 minisign 签名，再按安装包
    // 类型安装，避免绕过更新器自身的完整性校验。
    #[cfg(target_os = "linux")]
    {
        let bytes = update
            .download(progress_callback(app.clone(), downloaded.clone()), || {})
            .await
            .map_err(|e| format!("下载更新失败: {}", e))?;

        let package = match tauri::utils::platform::bundle_type() {
            Some(tauri::utils::config::BundleType::Deb) => Some(LinuxPackage::Deb),
            Some(tauri::utils::config::BundleType::Rpm) => Some(LinuxPackage::Rpm),
            _ => None,
        };

        match package {
            Some(package) => install_linux_package(&bytes, package)?,
            // AppImage 及无法识别的安装方式继续交给 updater 插件处理。
            None => update
                .install(&bytes)
                .map_err(|e| format!("安装更新失败: {}", e))?,
        }
    }

    #[cfg(not(target_os = "linux"))]
    {
        update
            .download_and_install(progress_callback(app.clone(), downloaded.clone()), || {})
            .await
            .map_err(|e| format!("安装更新失败: {}", e))?;
    }

    let _ = app.emit(
        "update-progress",
        UpdateProgress {
            downloaded: downloaded.load(Ordering::Relaxed),
            total: None,
            percent: Some(100.0),
        },
    );

    app.restart();
}

/// 构造下载进度回调，供 updater 的 `download` / `download_and_install` 使用。
fn progress_callback(
    app: AppHandle,
    downloaded: std::sync::Arc<AtomicU64>,
) -> impl FnMut(usize, Option<u64>) {
    move |chunk_length, content_length| {
        let current =
            downloaded.fetch_add(chunk_length as u64, Ordering::Relaxed) + chunk_length as u64;
        let percent = content_length
            .filter(|total| *total > 0)
            .map(|total| (current as f64 / total as f64 * 100.0).min(100.0));
        let _ = app.emit(
            "update-progress",
            UpdateProgress {
                downloaded: current,
                total: content_length,
                percent,
            },
        );
    }
}

/* ------------------------- Linux 安装包安装 ------------------------- */

/// 支持在应用内安装的 Linux 系统包类型。
#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
enum LinuxPackage {
    Deb,
    Rpm,
}

#[cfg(target_os = "linux")]
impl LinuxPackage {
    /// 根据更新包文件头判断包类型。
    fn detect(bytes: &[u8]) -> Option<Self> {
        const DEB_MAGIC: &[u8] = b"!<arch>\ndebian-binary";
        const RPM_MAGIC: &[u8] = &[0xED, 0xAB, 0xEE, 0xDB];

        if bytes.starts_with(DEB_MAGIC) {
            Some(Self::Deb)
        } else if bytes.starts_with(RPM_MAGIC) {
            Some(Self::Rpm)
        } else {
            None
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Self::Deb => "deb",
            Self::Rpm => "rpm",
        }
    }

    /// 返回安装命令及其参数。
    fn install_command(self) -> (&'static str, &'static [&'static str]) {
        match self {
            Self::Deb => ("dpkg", &["-i"]),
            // 更新包由 updater 的 minisign 签名保证来源与完整性，这里跳过
            // 发行版层面的 GPG 校验：Fedora 默认 `%_pkgverify_level all`
            // 会拒绝 Tauri 产物这类未用发行版密钥签名的包。
            Self::Rpm => ("rpm", &["-U", "--replacepkgs", "--nosignature"]),
        }
    }
}

/// 使用系统包管理器安装更新包，必要时通过 pkexec / sudo 提权。
#[cfg(target_os = "linux")]
fn install_linux_package(bytes: &[u8], package: LinuxPackage) -> Result<(), String> {
    // 安装器类型由运行环境决定，这里再核对一次更新包格式，避免把 .rpm
    // 交给 dpkg 或把 .deb 交给 rpm。
    let kind_matches = matches!(
        (LinuxPackage::detect(bytes), package),
        (Some(LinuxPackage::Deb), LinuxPackage::Deb) | (Some(LinuxPackage::Rpm), LinuxPackage::Rpm)
    );
    if !kind_matches {
        return Err("更新包格式与当前安装方式不匹配".to_string());
    }

    let temp_dir = tempfile::Builder::new()
        .prefix("smtc2web-update")
        .tempdir()
        .map_err(|e| format!("创建更新临时目录失败: {}", e))?;
    let package_path = temp_dir
        .path()
        .join(format!("smtc2web-update.{}", package.extension()));
    std::fs::write(&package_path, bytes).map_err(|e| format!("写入更新包失败: {}", e))?;

    let (command, args) = package.install_command();
    let mut last_error = None;

    // 1) pkexec：桌面环境下的 polkit 图形授权框。
    match run_elevated("pkexec", command, args, &package_path) {
        Ok(()) => return Ok(()),
        Err(e) => {
            log_warn!("Failed to install update via pkexec: {}", e);
            if last_error.is_none() {
                last_error = Some(e);
            }
        }
    }

    // 2) zenity / kdialog 获取密码后交给 sudo -S。
    if let Some(password) = read_password_graphically() {
        match run_sudo_with_password(&password, command, args, &package_path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                log_warn!("Failed to install update via sudo: {}", e);
                last_error = Some(e);
            }
        }
    }

    // 3) sudo -n：已配置 NOPASSWD 或缓存了凭据时可用。
    match run_elevated("sudo", command, args, &package_path) {
        Ok(()) => Ok(()),
        // 优先返回包管理器/提权阶段的详细错误，而不是 sudo 的密码提示。
        Err(e) => Err(last_error.unwrap_or(e)),
    }
}

/// 执行一个需要提权的命令，失败时返回包含包管理器 stderr 的错误信息。
#[cfg(target_os = "linux")]
fn run_elevated(
    elevater: &str,
    command: &str,
    args: &[&str],
    package_path: &std::path::Path,
) -> Result<(), String> {
    let mut cmd = std::process::Command::new(elevater);
    if elevater == "sudo" {
        // GUI 进程没有终端，避免 sudo 等待交互式密码输入。
        cmd.arg("-n");
    }

    let output = cmd
        .arg(command)
        .args(args)
        .arg(package_path)
        .output()
        .map_err(|e| format!("无法执行 {}: {}", elevater, e))?;

    command_output_result(elevater, output)
}

/// 使用 zenity 或 kdialog 弹出图形密码框。
#[cfg(target_os = "linux")]
fn read_password_graphically() -> Option<String> {
    const PROMPT: &str = "Enter your password to install the update:";

    let text = format!("--text={PROMPT}");
    let zenity = std::process::Command::new("zenity")
        .args(["--password", "--title=Authentication Required", &text])
        .output();
    if let Ok(output) = zenity
        && output.status.success()
    {
        return Some(String::from_utf8_lossy(&output.stdout).trim().to_string());
    }

    let kdialog = std::process::Command::new("kdialog")
        .args(["--password", PROMPT])
        .output();
    if let Ok(output) = kdialog
        && output.status.success()
    {
        return Some(String::from_utf8_lossy(&output.stdout).trim().to_string());
    }

    None
}

/// 将密码写入 `sudo -S` 的 stdin 并执行安装命令。
#[cfg(target_os = "linux")]
fn run_sudo_with_password(
    password: &str,
    command: &str,
    args: &[&str],
    package_path: &std::path::Path,
) -> Result<(), String> {
    use std::io::Write;
    use std::process::Stdio;

    let mut child = std::process::Command::new("sudo")
        .arg("-S")
        .arg(command)
        .args(args)
        .arg(package_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("无法执行 sudo: {}", e))?;

    if let Some(mut stdin) = child.stdin.take() {
        writeln!(stdin, "{}", password).map_err(|e| format!("写入 sudo 密码失败: {}", e))?;
    }

    let output = child
        .wait_with_output()
        .map_err(|e| format!("等待 sudo 执行失败: {}", e))?;
    command_output_result("sudo", output)
}

/// 将命令输出转换为结果，错误信息优先使用 stderr 的内容。
#[cfg(target_os = "linux")]
fn command_output_result(program: &str, output: std::process::Output) -> Result<(), String> {
    if output.status.success() {
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let detail = stderr.trim();
    let detail = if detail.is_empty() {
        stdout.trim()
    } else {
        detail
    };

    Err(if detail.is_empty() {
        format!("{} 退出码 {}", program, output.status)
    } else {
        format!("{}: {}", program, detail)
    })
}

/* ------------------------- 博客更新日志 ------------------------- */

/// 将版本号转换为博客文章 slug（例如 `0.7.1` -> `v0.7.1`）。
///
/// 只接受版本号中常见的 ASCII 字符，避免把不可信内容拼进 URL 路径。
fn blog_slug(version: &str) -> Option<String> {
    let version = version.trim().trim_start_matches(['v', 'V']);
    if version.is_empty() || version.len() > 64 {
        return None;
    }
    if !version
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    {
        return None;
    }
    Some(format!("v{version}"))
}

/// 从博客抓取对应版本的更新日志并转换为可展示的纯文本。
///
/// 中文（简体 / 繁体）访问中文文章，其余语言访问 `.en` 英文文章。
/// 网络失败、文章不存在或页面结构变化时返回 `None`，由调用方回退到更新包说明。
async fn fetch_blog_changelog(version: &str, chinese: bool) -> Option<String> {
    let slug = blog_slug(version)?;
    let url = if chinese {
        format!("{BLOG_POSTS_BASE}/{slug}")
    } else {
        format!("{BLOG_POSTS_BASE}/{slug}.en")
    };

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(6))
        .user_agent(concat!("smtc2web/", env!("CARGO_PKG_VERSION")))
        .build()
        .ok()?;

    let response = match client.get(&url).send().await {
        Ok(response) => response,
        Err(e) => {
            log_warn!("Failed to request blog changelog ({}): {}", url, e);
            return None;
        }
    };

    if !response.status().is_success() {
        log_warn!("Blog changelog not found ({}): HTTP {}", url, response.status());
        return None;
    }
    if response
        .content_length()
        .is_some_and(|len| len as usize > MAX_CHANGELOG_HTML_BYTES)
    {
        log_warn!("Blog changelog page too large; ignored: {}", url);
        return None;
    }

    let html = response.text().await.ok()?;
    if html.len() > MAX_CHANGELOG_HTML_BYTES {
        log_warn!("Blog changelog page too large; ignored: {}", url);
        return None;
    }

    let content = extract_main_content(&html)?;
    let mut notes = String::new();
    if let Some(title) = extract_post_title(&html) {
        notes.push_str(&title);
        notes.push_str("\n\n");
    }
    notes.push_str(&html_to_text(content));

    let notes = notes.trim().to_string();
    if notes.is_empty() {
        return None;
    }
    Some(truncate_changelog(notes))
}

/// 提取 VitePress 文章正文 `<main class="main">...</main>`。
fn extract_main_content(html: &str) -> Option<&str> {
    const MARKER: &str = "<main class=\"main\"";
    let start = html.find(MARKER)?;
    let content_start = html[start..].find('>')? + start + 1;
    let content_end = html[content_start..].find("</main>")? + content_start;
    Some(&html[content_start..content_end])
}

/// 提取文章标题 `<h1 class="post-title">...</h1>`。
fn extract_post_title(html: &str) -> Option<String> {
    const MARKER: &str = "class=\"post-title\"";
    let start = html.find(MARKER)?;
    let content_start = html[start..].find('>')? + start + 1;
    let content_end = html[content_start..].find("</h1>")? + content_start;
    let title = html_to_text(&html[content_start..content_end]);
    (!title.is_empty()).then_some(title)
}

/// 将受限 HTML 片段转换为纯文本，保留段落、标题与列表结构。
///
/// 返回值会经过实体解码与空白归一化，前端只需用 `white-space: pre-line`
/// 展示即可，不需要 `v-html`，避免渲染远程 HTML 带来的 XSS 风险。
fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;

    while let Some(lt) = rest.find('<') {
        out.push_str(&rest[..lt]);
        let Some(gt) = rest[lt..].find('>') else {
            out.push_str(&rest[lt..]);
            rest = "";
            break;
        };
        append_tag_markup(&rest[lt + 1..lt + gt], &mut out);
        rest = &rest[lt + gt + 1..];
    }
    out.push_str(rest);

    normalize_text(&decode_entities(&out))
}

fn append_tag_markup(tag: &str, out: &mut String) {
    let tag = tag.trim();
    if tag.is_empty() || tag.starts_with('!') || tag.starts_with('?') {
        return;
    }

    let closing = tag.starts_with('/');
    let name = tag
        .trim_start_matches('/')
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .trim_end_matches('/')
        .to_ascii_lowercase();

    match name.as_str() {
        "br" => out.push('\n'),
        "hr" => {
            ensure_blank_line(out);
            out.push_str("────────");
            out.push('\n');
        }
        "li" => {
            if closing {
                out.push('\n');
            } else {
                ensure_newline(out);
                out.push_str("• ");
            }
        }
        "p" => {
            if closing {
                out.push('\n');
            } else {
                ensure_blank_line(out);
            }
        }
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            if closing {
                out.push('\n');
            } else {
                ensure_blank_line(out);
                out.push('▍');
            }
        }
        "div" | "section" | "article" | "blockquote" | "ul" | "ol" | "table" | "thead"
        | "tbody" | "tr" | "pre" => {
            if closing {
                out.push('\n');
            } else {
                ensure_newline(out);
            }
        }
        // 表格单元格之间用空格分隔，保证纯文本可读。
        "td" | "th" if !closing => out.push_str("  "),
        _ => {}
    }
}

fn ensure_newline(out: &mut String) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

fn ensure_blank_line(out: &mut String) {
    ensure_newline(out);
    if !out.ends_with("\n\n") {
        out.push('\n');
    }
}

fn decode_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp..];
        if let Some(end) = after.find(';')
            && let Some(ch) = decode_entity(&after[1..end])
        {
            out.push(ch);
            rest = &after[end + 1..];
            continue;
        }
        out.push('&');
        rest = &after[1..];
    }
    out.push_str(rest);
    out
}

fn decode_entity(entity: &str) -> Option<char> {
    match entity {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        _ => {
            let code = if let Some(hex) = entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
            {
                u32::from_str_radix(hex, 16).ok()?
            } else {
                let decimal = entity.strip_prefix('#')?;
                decimal.parse::<u32>().ok()?
            };
            char::from_u32(code)
        }
    }
}

/// 按行裁剪空白：保留段落之间的单个空行，去掉零宽字符和多余缩进。
fn normalize_text(input: &str) -> String {
    let mut lines: Vec<String> = Vec::new();

    for raw in input.lines() {
        let cleaned: String = raw
            .chars()
            .filter(|c| !matches!(c, '\u{200B}' | '\u{FEFF}'))
            .collect();
        let line = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");

        if line.is_empty() {
            if !lines.is_empty() && !lines.last().is_some_and(|line| line.is_empty()) {
                lines.push(String::new());
            }
        } else {
            lines.push(line);
        }
    }

    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

fn truncate_changelog(mut text: String) -> String {
    if text.chars().count() > MAX_CHANGELOG_CHARS {
        text = text.chars().take(MAX_CHANGELOG_CHARS).collect();
        text.push('…');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(target_os = "linux")]
    fn detect_linux_package_formats() {
        assert!(matches!(
            LinuxPackage::detect(b"!<arch>\ndebian-binary   "),
            Some(LinuxPackage::Deb)
        ));
        assert!(matches!(
            LinuxPackage::detect(&[0xED, 0xAB, 0xEE, 0xDB, 0x03, 0x00]),
            Some(LinuxPackage::Rpm)
        ));
        assert!(LinuxPackage::detect(b"\x7fELF").is_none());
    }

    #[test]
    fn test_pending_update_default_is_empty() {
        let pending = PendingUpdate::default();
        assert!(pending.0.lock().unwrap().is_none());
    }

    #[test]
    fn blog_slug_accepts_versions_and_rejects_paths() {
        assert_eq!(blog_slug("0.7.1").as_deref(), Some("v0.7.1"));
        assert_eq!(blog_slug("v0.7.1").as_deref(), Some("v0.7.1"));
        assert_eq!(
            blog_slug("0.1.9-nightly1").as_deref(),
            Some("v0.1.9-nightly1")
        );
        assert_eq!(blog_slug("../secret"), None);
        assert_eq!(blog_slug("0.7.1?x=1"), None);
        assert_eq!(blog_slug(""), None);
    }

    #[test]
    fn extract_post_title_and_main_content() {
        let html = r#"<h1 class="post-title">v1.2.3 &amp; fixes</h1>
        <main class="main" data-v-1><p>Hello <strong>world</strong>.</p></main>"#;
        assert_eq!(extract_post_title(html).as_deref(), Some("v1.2.3 & fixes"));
        assert_eq!(
            extract_main_content(html),
            Some("<p>Hello <strong>world</strong>.</p>")
        );
    }

    #[test]
    fn html_to_text_keeps_structure_and_decodes_entities() {
        let html = r#"<p>First&nbsp;line &amp; more.</p><h2>Fix</h2><ul><li>A</li><li>B</li></ul><p>Use &lt;style&gt; and &#39;quotes&#39;.</p>"#;
        let text = html_to_text(html);

        assert!(text.contains("First line & more."));
        assert!(text.contains("▍Fix"));
        assert!(text.contains("• A"));
        assert!(text.contains("• B"));
        assert!(text.contains("Use <style> and 'quotes'."));
    }

    #[test]
    fn truncate_changelog_respects_char_limit() {
        let text = "a".repeat(MAX_CHANGELOG_CHARS + 10);
        let truncated = truncate_changelog(text);
        assert_eq!(truncated.chars().count(), MAX_CHANGELOG_CHARS + 1);
        assert!(truncated.ends_with('…'));
    }
}
