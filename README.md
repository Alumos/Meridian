<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/readme/logo-dark.png">
  <img src=".github/readme/logo-light.png" width="88" alt="Meridian">
</picture>

<h1>Meridian</h1>

<p><b>网盘里的片子，全家打开就能看。</b></p>

<p>
把 115 网盘和 NAS 本地的影视文件，自动识别、整理、刮削成一座媒体库；<br>
内置网页影院与 Emby 兼容协议，客户端填个地址就能播。
</p>

<p>
<a href="https://hub.docker.com/r/alumos0804/meridian"><img src="https://img.shields.io/docker/v/alumos0804/meridian?sort=semver&style=flat-square&logo=docker&logoColor=white&label=docker&color=2496ED" alt="Docker 版本"></a>
<a href="https://hub.docker.com/r/alumos0804/meridian"><img src="https://img.shields.io/docker/pulls/alumos0804/meridian?style=flat-square&color=0ea5e9" alt="Docker 拉取量"></a>
<img src="https://img.shields.io/badge/platform-amd64%20%7C%20arm64-6366f1?style=flat-square" alt="amd64 | arm64">
<img src="https://img.shields.io/badge/Rust-2024-b7410e?style=flat-square&logo=rust&logoColor=white" alt="Rust 2024">
<img src="https://img.shields.io/badge/React-19-149eca?style=flat-square&logo=react&logoColor=white" alt="React 19">
<img src="https://img.shields.io/badge/PostgreSQL-18-336791?style=flat-square&logo=postgresql&logoColor=white" alt="PostgreSQL 18">
<a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-22c55e?style=flat-square" alt="AGPL-3.0 许可证"></a>
</p>

<p>
<a href="#功能">功能</a>&nbsp;&nbsp;·&nbsp;&nbsp;<a href="#快速开始">快速开始</a>&nbsp;&nbsp;·&nbsp;&nbsp;<a href="#架构">架构</a>&nbsp;&nbsp;·&nbsp;&nbsp;<a href="#本地开发">本地开发</a>&nbsp;&nbsp;·&nbsp;&nbsp;<a href="#许可证">许可证</a>&nbsp;&nbsp;·&nbsp;&nbsp;<a href="https://meridian.8041024.xyz/docs.html">用户文档</a>
</p>

<br>

<img src=".github/readme/hero.webp" alt="Meridian 内置影院、媒体库与发现页" width="100%">

</div>

<br>

## 片子从哪来，在哪看

```mermaid
flowchart LR
  subgraph 片源
    A[115 网盘<br/>待整理目录 · 生活事件增量]
    B[115 分享链接<br/>转存或直连入库]
    C[NAS 本地目录<br/>硬链接或拷贝整理]
    D[已有 STRM 媒体库]
  end

  M{{Meridian<br/>识别 · 整理 · 刮削 · 媒体服务器}}

  subgraph 播放
    E[网页影院 /cinema]
    F[Emby 客户端<br/>手机 · 电视 · 电脑]
    G[Infuse<br/>按 Emby 服务器添加]
    H[外部 Emby / Jellyfin<br/>扫描 STRM 目录]
  end

  A & B & C & D --> M --> E & F & G & H
```

每个文件都走同一条流水线：**发现 → 识别 → 洗版判定 → 整理 → 刮削 → 入库 → 播放**。片子留在网盘，播放时 302 到 115 直链，原画直连，不经过 NAS 中转；只有网页影院遇到浏览器放不了的片子时，才由 NAS 转码。

<br>

## 功能

### 自己就是媒体服务器

内置网页影院，同时提供 Emby 兼容协议：Emby 客户端、Infuse、VidHub、SenPlayer 填上服务器地址就能播。为整部剧设置片头片尾、播放时一键跳过；同名外挂字幕自动加载；观看进度在网页和客户端之间互通。同系列电影自动成为合集；浏览器放不了的编码自动转码，HDR 转成 SDR，画质、码率、帧率可选，支持 Intel 核显。

<p align="center"><img src=".github/readme/players-emby.webp" width="72%" alt="Emby / Jellyfin 客户端直连参数"></p>

### 从一堆文件名，到一面海报墙

多级规则解析文件名，疑难片名交给 AI 推断，再经 TMDb 校验。整理前可以先模拟预览；识别错了随时手工纠正，或一键撤回。

<p align="center">
  <img src=".github/readme/organize.webp" width="49%" alt="入库与整理">
  <img src=".github/readme/library-preview.webp" width="49%" alt="媒体库预览">
</p>

### 一键预设，透明覆写

命名模板、分类目录、洗版优先级、115 风控护号四组预设开箱即用；每一项都能在界面里逐条调整，看得见、改得动。

<p align="center"><img src=".github/readme/presets.webp" width="88%" alt="预设与规则"></p>

### 115 风控护号与分享直连

18 种扫码通道避免顶号，请求限速、熔断与自动恢复；多个小号组成播放分流池。粘贴分享链接，既可以转存后自动整理，也可以不转存直接入库，播放时读取分享直链，不占网盘空间。

<p align="center"><img src=".github/readme/storage.webp" width="88%" alt="网盘号池管理"></p>

### 洗版、发现与家庭求片

按你的画质偏好打分，遇到更好的版本自动替换；重复副本生成清理计划，确认后才执行。热门片单对照库内状态，一键追踪剧集缺集；家人搜片求片，管理员点一下同意就自动找资源，也可以贴上自己找到的分享链接入库。

<p align="center"><img src=".github/readme/discover.webp" width="88%" alt="发现与订阅中心"></p>

### 任务不丢，自动化常驻

扫描、整理、转存都进持久化队列，容器重启后自动续跑，临时失败按退避间隔重试。每日体检、订阅追更、STRM 补写、补全媒体信息等工作流按计划运行。

<p align="center">
  <img src=".github/readme/automation.webp" width="49%" alt="自动化工作流">
  <img src=".github/readme/tasks.webp" width="49%" alt="任务记录">
</p>

### WASM 插件中心

插件统一用 Rust 编写、编译为 WASM 组件，在 Wasmtime 沙箱中运行，按声明的权限访问网络与数据。弹幕、RE0、Torznab 搜索、qBittorrent、消息通知、媒体服务器刷新随镜像内置；动态封面、蜜柑计划搜索、Nuvio 媒体徽章、二次元主题等从插件仓库安装，安装包先校验 SHA-256。

<p align="center"><img src=".github/readme/plugins.webp" width="88%" alt="插件中心"></p>

### 还有这些

| | |
| --- | --- |
| **家庭多账号** | 每个人能看哪些库、分级上限、用哪个 115 小号播放，都可以单独设置 |
| **后台助手** | 网页助手与 Telegram 机器人共用一套对话核心，AI 只调用只读工具 |
| **简中字幕补齐** | 繁体用 OpenCC 本地转换，其他语言交给翻译插件 |
| **控制台一键更新** | 可选的 updater 容器拉取新镜像并重建 Meridian，Meridian 本身不挂 docker.sock |
| **凭据加密** | 登录口令用 Argon2id 哈希，115 Cookie 等账号凭据用 AES-256-GCM 加密保存 |

<br>

## 快速开始

只有两个容器：Meridian 和 PostgreSQL 18。x86_64 与 arm64 都有原生镜像，默认端口 `8080`。

**1. 准备编排文件**：用文档站的 [compose 生成器](https://meridian.8041024.xyz/docs.html#deploy-compose)生成 `compose.yaml`，或复制本仓库的 [`compose.yaml`](compose.yaml) 与 [`.env.example`](.env.example)：

```bash
cp .env.example .env   # 按注释修改数据库密码、PUID/PGID 与媒体目录
```

**2. 启动**

```bash
docker compose up -d
```

**3. 走完[首次向导](https://meridian.8041024.xyz/docs.html#setup)**：浏览器打开 `http://<NAS 地址>:8080`，选择使用场景、创建管理员、扫码绑定 115、填好 TMDb 密钥、确认推荐预设。然后指定待整理目录，先模拟预览再正式整理，入库完成就能播放。

> [!IMPORTANT]
> `MERIDIAN_MASTER_KEY` 留空时，首次启动会在配置目录下生成 `master.key`。把它和配置目录、`data/postgres` 一起备份；主密钥丢失后，已保存的账号凭据无法解密。

> [!TIP]
> [升级](https://meridian.8041024.xyz/docs.html#update)执行 `docker compose pull && docker compose up -d` 即可；启用可选的 updater 后，也能在控制台里一键完成。容器以 root 启动，入口脚本把 `/app/data`、`/app/cache`、`/strm` 的属主改为 `PUID:PGID` 后降权运行，`/media` 的属主永远不会被修改。

镜像发布在 Docker Hub [`alumos0804/meridian`](https://hub.docker.com/r/alumos0804/meridian)，`latest` 为最新正式版，同时同步推送到 `ghcr.io/alumos/meridian`。

<br>

## 架构

Rust 后端与 React 前端编译进同一个二进制，单端口 `:8080` 同时提供 REST、SSE、Emby 兼容接口、302 直链与网页界面。

```mermaid
flowchart TB
  web["frontend<br/>React 19 · Vite 8 · TanStack · Tailwind v4 · Base UI"]
  server["meridian-server<br/>Axum 0.8 · 单端口 :8080"]
  media["meridian-media<br/>识别 · 命名 · 刮削 · 洗版 · 探测"]
  workflow["meridian-workflow<br/>DAG 工作流引擎"]
  host["meridian-plugin-host<br/>Wasmtime 51 沙箱"]
  sdk["meridian-plugin-sdk<br/>WIT 契约 · 清单 · 签名"]
  storage["meridian-storage<br/>存储驱动 · 播放分流池 · 302"]
  db["meridian-db<br/>SQLx · PostgreSQL 18 · Outbox"]
  core["meridian-core<br/>配置 · 预设 · 凭据库 · 鉴权"]
  p115[("p115-rs<br/>115 Rust SDK")]

  web -. 编译期嵌入 .-> server
  server --> media & workflow & host & storage
  host --> sdk
  media --> storage
  storage --> p115
  media & workflow & host & storage --> db --> core
```

<details>
<summary><b>仓库结构</b></summary>

<br>

| 路径 | 内容 |
| --- | --- |
| `crates/meridian-core` | 全局配置、预设求值（RFC 7396 覆写）、Argon2id 鉴权、AES-256-GCM 凭据库 |
| `crates/meridian-db` | SQLx 连接池、PostgreSQL 18 迁移、类型化仓库与 Outbox 队列 |
| `crates/meridian-storage` | 统一存储驱动、115 文件系统桥接（`p115-rs`）、本地卷沙箱、播放分流池 |
| `crates/meridian-media` | L0–L5 识别、MiniJinja 命名、TMDb 刮削、图片缓存、Range 探测、整理 |
| `crates/meridian-workflow` | 与领域无关的可视化 DAG 工作流引擎、节点注册表与静态校验 |
| `crates/meridian-plugin-sdk` | WIT 契约（`meridian:plugin@1.0.0`）、`plugin.toml` 清单、Ed25519 验签 |
| `crates/meridian-plugin-host` | Wasmtime 51 组件模型宿主：燃料/内存/时长限制、HTTP 域名白名单 |
| `crates/meridian-server` | Axum 路由、Emby 兼容层、302 直链、SSE 事件、后台任务入口 |
| `frontend/` | React 19 网页客户端，构建产物在编译时嵌入服务端 |
| `plugins/` | 官方 WASM 插件源码（独立 Cargo 工作区） |
| `wiki/` | 用户文档静态站 [meridian.8041024.xyz](https://meridian.8041024.xyz)（落地页 + 文档页 + compose 生成器） |

</details>

<br>

## 本地开发

宿主机只需要 `mise`、`rustup`（`--default-toolchain none`）和容器运行时（OrbStack / Docker），其余依赖都在项目作用域或容器里。

```bash
mise trust && mise install                      # Rust、Node、pnpm 与测试工具
docker compose -f compose.dev.yaml up -d        # PostgreSQL 18，只监听 127.0.0.1
(cd frontend && pnpm install && pnpm build)     # 前端产物会在编译时嵌入服务端
mise exec -- cargo build -p meridian-server
mise exec -- ./target/debug/meridian-server     # mise.toml 的 [env] 提供 DATABASE_URL 等变量
```

<details>
<summary><b>ffprobe、p115-rs 联调、插件与清理</b></summary>

<br>

- **ffprobe**：宿主机不装 ffprobe。首次执行 `mise run ffprobe-image` 构建 `meridian-ffprobe-dev:latest`，`mise.toml` 已把 `MERIDIAN_FFPROBE_BIN` 指向容器包装脚本 `scripts/ffprobe-dev.sh`。
- **p115-rs 联调**：`.cargo/config.toml.example` 通过 `[patch.crates-io]` 指向同级目录 `../p115-rs`，复制为（被 Git 忽略的）`.cargo/config.toml` 后，修改 SDK 会即时在 Meridian 中生效。
- **官方插件**：`mise run plugins` 把 `plugins/` 编译为 `wasm32-wasip2` 组件并拷进 `crates/meridian-plugin-host/official/`，`.wasm` 产物随源码一起提交。
- **清理**：一轮验证结束后执行 `mise run clean-target`，只清理本项目的开发产物，保留第三方依赖与 `sccache` 缓存。
- **本地构建成品镜像**：`docker buildx build --build-context p115-rs=../p115-rs --target runtime -t meridian:local --load .`
- **用户文档预览**：`python3 -m http.server 8091 --bind 127.0.0.1 --directory wiki`

</details>

<details>
<summary><b>发布</b></summary>

<br>

推送 `vX.Y.Z[-pre]` 形式的 tag 后，GitHub Actions 在原生 runner 上分别构建 `linux/amd64` 与 `linux/arm64`，合并推送到 Docker Hub 与 GHCR。版本号在编译期写入二进制，控制台的检查更新拿它与镜像仓库的 semver tag 比较。

用户文档站由 Cloudflare Workers Builds 连接本仓库发布：`wrangler.jsonc` 只声明静态资源目录 `./wiki`，`wiki/` 或 `wrangler.jsonc` 有改动时自动部署到 [meridian.8041024.xyz](https://meridian.8041024.xyz)。

</details>

<br>

## 许可证

Meridian 以 [GNU AGPL-3.0](LICENSE) 开源，内置插件（`plugins/`）也一样。

- 可以自由使用、修改和分发，自己部署不需要公开任何东西；
- 分发 Meridian 或修改版时，要以同样的许可证提供完整源码；
- 改了 Meridian 再通过网络给别人用，也要向这些使用者公开修改后的源码。

以上只是简要说明，以 [LICENSE](LICENSE) 原文为准。[`p115-rs`](https://github.com/Alumos/p115-rs) 和[插件仓库](https://github.com/Alumos/meridian-plugins)里的项目使用各自的许可证。

<br>

<div align="center">
<sub>Meridian 的设计与实现均为净室原创。</sub>
</div>
