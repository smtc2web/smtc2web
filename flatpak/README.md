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

```bash
flatpak install --user ./flatpak/output/smtc2web_1.0.0+beta.4_x86_64.flatpak
flatpak run com.smtc2web.smtc2web
```

Flatpak 版本由 Flatpak 管理更新，应用内更新在 Flatpak 环境中会自动停用。Flatpak 沙盒未内置 `git`，因此“从 Git 安装主题/更新 Git 主题”在 Flatpak 版本中不可用；可改用主题商店或 ZIP 导入。

## 沙盒权限说明

| 权限 | 用途 |
| --- | --- |
| `--socket=wayland` / `--socket=fallback-x11` / `--share=ipc` | 显示 Tauri/WebKitGTK 窗口 |
| `--device=dri` | WebKitGTK 硬件加速 |
| `--share=network` | 与宿主共享网络命名空间，使 OBS 可访问 `127.0.0.1:3030`；同时用于主题下载 |
| `--talk-name=org.mpris.MediaPlayer2.*` | 读取宿主上的 MPRIS2 播放器 |
| `--filesystem=home:ro` | 只读访问宿主主目录，读取播放器提供的本地专辑封面缓存 |
| `--talk-name=org.kde.StatusNotifierWatcher` | 注册系统托盘 StatusNotifierItem |
