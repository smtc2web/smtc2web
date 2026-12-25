# Flatpak 打包

这里存放 smtc2web 的 Flatpak 清单与桌面元数据：

- `com.smtc2web.smtc2web.yml`：Flatpak manifest（应用 ID、权限与打包命令）
- `com.smtc2web.smtc2web.desktop`：桌面入口
- `com.smtc2web.smtc2web.metainfo.xml`：AppStream 元数据

Flatpak 包直接复用 `pnpm tauri build` 生成的 Linux 可执行文件与许可清单，不在 flatpak-builder 沙盒内重复编译 Rust/前端。

## 前置条件

- Linux 主机（构建架构需与目标架构一致）
- `flatpak`、`flatpak-builder`
- GNOME 运行时与 SDK（版本见 manifest 中的 `runtime-version`）：

```bash
flatpak remote-add --if-not-exists flathub https://flathub.org/repo/flathub.flatpakrepo
flatpak install flathub org.gnome.Platform//51 org.gnome.Sdk//51
```

## 构建

先构建 Tauri 应用（会同时生成 `src-tauri/third-party-licenses/`）：

```bash
pnpm tauri build
```

然后打包单文件 Flatpak：

```bash
# 本机架构（默认读取 src-tauri/target/release/smtc2web）
pnpm flatpak:build

# 指定目标三元组
pnpm flatpak:build -- --target x86_64-unknown-linux-gnu

# 查看全部参数
node scripts/build-flatpak.mjs --help
```

默认输出到 `flatpak/output/smtc2web_<版本>_<架构>.flatpak`。

## 安装与更新

正式版发布流水线会把两个架构的包发布到现有 R2 上的签名 OSTree 仓库。用户通过 `.flatpakref` 安装后，由 Flatpak 或桌面软件管理器自动更新：

```bash
flatpak install --user https://download.smtc2web.org/flatpak/com.smtc2web.smtc2web.flatpakref
flatpak run com.smtc2web.smtc2web
```

本地构建产生的单文件包仍可用于离线安装和测试，但它没有更新来源，不会自动更新：

```bash
flatpak install --user ./flatpak/output/smtc2web_<版本>_<架构>.flatpak
```

应用内更新在 Flatpak 环境中会自动停用，避免尝试改写只读的应用目录。Flatpak 沙盒未内置 `git`，因此“从 Git 安装主题/更新 Git 主题”在 Flatpak 版本中不可用；可改用主题商店或 ZIP 导入。

## 正式版仓库发布

`.github/workflows/release.yml` 在所有平台构建成功后，将 `x86_64` 和 `aarch64` 单文件包导入共享仓库，签名提交与仓库摘要，然后发布到：

- 仓库：`https://download.smtc2web.org/flatpak/repo/`
- 安装入口：`https://download.smtc2web.org/flatpak/com.smtc2web.smtc2web.flatpakref`
- 仓库说明：`https://download.smtc2web.org/flatpak/com.smtc2web.smtc2web.flatpakrepo`

仓库更新是增量的：工作流先恢复 R2 上已有的仓库状态，再导入新包，按“不可变对象、辅助元数据、`summary.sig`、`summary`”的顺序上传；`summary` 是客户端切换版本的原子入口。同一版本重跑允许覆盖当前引用，但低于仓库当前版本的标签会被拒绝。仓库不自动裁剪旧对象，以免破坏尚未完成更新的客户端。

发布流程依赖以下 GitHub Actions secrets：

- `FLATPAK_GPG_PRIVATE_KEY`：仓库签名私钥的 base64 编码；工作流会导出公钥并写入 `.flatpakref` / `.flatpakrepo`
- `R2_ACCESS_KEY_ID`、`R2_SECRET_ACCESS_KEY`：限制到发布桶的 R2 S3 API 凭据，供 `rclone` 同步仓库
- 现有的 `CLOUDFLARE_ACCOUNT_ID`、`R2_BUCKET`（变量或 secret）、`TAURI_SIGNING_PRIVATE_KEY` 等发布凭据

Cloudflare R2 会对格式不合法的 `If-Modified-Since` 返回 `400`。部分非英文 locale 下，libostree 会用本地化日期发送条件请求，导致客户端在已有摘要缓存后无法再次读取 `summary.sig`。`download.smtc2web.org` 上的 Cloudflare Worker 会在转发 `/flatpak/repo/` 请求前移除 `If-Modified-Since`，同时保留 `If-None-Match` 以继续通过 ETag 命中 `304`。重建下载站 Worker 时需要保留这段逻辑。

签名密钥应使用无交互口令的专用密钥并离线备份：

```bash
gpg --batch --passphrase '' --quick-generate-key \
  'smtc2web Flatpak Repository Signing Key' rsa3072 sign 5y
gpg --armor --export-secret-keys <主密钥指纹> | base64 -w0
```

脚本 `scripts/publish-flatpak-repo.mjs` 只修改本地仓库并生成 `.flatpakref` / `.flatpakrepo`，不访问网络；可在本地用临时仓库和测试密钥验证导入、签名与降级检查。

## 沙盒权限说明

| 权限 | 用途 |
| --- | --- |
| `--socket=wayland` / `--socket=fallback-x11` / `--share=ipc` | 显示 Tauri/WebKitGTK 窗口 |
| `--device=dri` | WebKitGTK 硬件加速 |
| `--share=network` | 与宿主共享网络命名空间，使 OBS 可访问 `127.0.0.1:3030`；同时用于主题下载 |
| `--talk-name=org.mpris.MediaPlayer2.*` | 读取宿主上的 MPRIS2 播放器 |
| `--filesystem=home:ro` | 只读访问宿主主目录，读取播放器提供的本地专辑封面缓存 |
| `--talk-name=org.kde.StatusNotifierWatcher` | 注册系统托盘 StatusNotifierItem |
