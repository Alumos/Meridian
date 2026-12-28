# Meridian：仓库级容器与开发约定

宿主机只保留 `mise`、`rustup` 和容器运行时，不在宿主机安装系统包。开发期依赖一律走容器。

## 开发期依赖（宿主机直跑 dev 服务）

- **PostgreSQL 18**：`docker compose -f compose.dev.yaml up -d`，只监听 `127.0.0.1`。
- **构建与运行**：
  - 先 `pnpm build`（在 `frontend/` 下），再 `cargo build -p meridian-server`，前端在编译时嵌入服务端；
  - 启动用 `mise exec -- ./target/debug/meridian-server`，`mise.toml` 的 `[env]` 提供 `DATABASE_URL` 等开发变量。
- **ffprobe**：宿主机没有 ffprobe，开发时走容器包装：
  - 首次先执行 `mise run ffprobe-image`，用 `docker/ffprobe-dev.Dockerfile` 构建 `meridian-ffprobe-dev:latest`。它用 Ubuntu 24.04 的 apt ffmpeg，只负责探测，按本机原生架构构建；成品镜像用的是 jellyfin-ffmpeg；
  - `mise.toml` 设置 `MERIDIAN_FFPROBE_BIN=scripts/ffprobe-dev.sh`。脚本用 `docker run --rm --pull never` 运行 ffprobe，并把 `MERIDIAN_LOCAL_ROOTS`（默认 `data/mounts`）以只读方式挂进容器，路径与宿主机一致；
  - 115 直链探测从容器的 bridge 网络出站；容器内另有 30 秒 `timeout -s KILL` 兜底，防止残留进程。

## Rust 开发产物

- 本地通过 `mise exec -- cargo …` 编译：关闭增量目录堆积（`CARGO_INCREMENTAL=0`），由 `scripts/sccache-wrapper.sh` 从仓库根解析真实的 `sccache`，本地编译缓存上限为 4 GiB。
- 完成一轮验证、没有构建任务运行时，执行 `mise run clean-target`。它清理本项目的开发产物及临时文件，保留第三方依赖产物和 `sccache`；不要日常执行全量 `cargo clean`。清理后如需重启本地开发服务，先完成构建。

## 成品镜像（GitHub Actions）

- `.github/workflows/docker-publish.yml` 用主 `Dockerfile` 的 `runtime-ci` 目标，分别在原生 runner 上构建 `linux/amd64`（x86 NAS）和 `linux/arm64`。
- 测试版镜像：在功能分支上手动触发 `docker-publish.yml`，默认打 `edge` 标签，不影响 `latest`。`p115-rs` 的配套改动还没合入 main 时，用 `p115_ref` 指定它的分支。插件要求的 Meridian 版本还没发布时，用 `version` 指定版本号（如 `0.7.0-edge`），否则测试镜像装不上该插件。
- 发版的 Rust 依赖缓存靠 `release-cache.yml` 在 main 上预热：tag 构建只能读到 main 或 tag 自己存的缓存，所以 `docker-publish.yml` 只恢复、不保存。两边的 `rust-cache` 参数（`prefix-key`、`shared-key`、工具链、删除 `rust-toolchain.toml`）必须保持一致，否则 key 对不上；每周一的定时运行只恢复缓存，防止 7 天未访问被清理。
- 成品镜像在 `runtime-base` 层安装对应架构的 jellyfin-ffmpeg（自带 Intel/AMD 的 VAAPI 驱动和 `tonemapx` 等滤镜），不设置 `MERIDIAN_FFPROBE_BIN`/`MERIDIAN_FFMPEG_BIN`，直接调用 PATH 里的 `ffprobe`、`ffmpeg`。版本固定在 `Dockerfile` 里，升级时要重新验证转码。
- 转码分片缓存在 `<图片缓存目录>/transcode/<键>/<编号>.ts`（`transcode/cache.rs`），按「文件 id + 大小、转码方式、音轨、烧录的字幕、分辨率码率帧率」分目录，同参数的会话共用，重启后扫描接着用。改动 `args.rs` 里影响分片内容的参数时，必须调高 `cache::VERSION`，否则旧分片会和新分片混在一起播放。每轮 ffmpeg 先写带本轮前缀的文件，写完再改名进缓存，遇到已有的分片就停；在家观看（服务端判断或浏览器测得近）转到片尾，缓存满了或在外网只领先 48 秒。
- 网页播放转码在 `crates/meridian-server/src/transcode/`。宿主机没有 ffmpeg，直跑 dev 服务时转码显示为不可用；要验证转码，按「本地验证成品编排」在容器里跑。`MERIDIAN_RENDER_DEVICE` 可指定 render 节点，默认按顺序逐个检测 `/dev/dri` 下的节点。
- 图形字幕（PGS、VobSub 等）在转码时烧录：请求带 `subtitle_stream_index`，`args.rs` 的 `Burn` 改用 `-filter_complex`，在色调映射之后叠加。核显流水线里只上传字幕图，缩放和叠加都由 `overlay_vaapi` 完成，画面不能 `hwdownload` 回内存；驱动不支持叠加时按原有的失败回退改走软件转码。必须传 `-canvas_size`：探测不到 PGS 画布时 ffmpeg 会拿视频尺寸代替，4K 片的字幕会缩到左上角。`/session` 的 `transcode.burns_subtitles` 告诉客户端可以这样请求；网页播放器还没有接。
- 外挂字幕的读取、下载都在 `crates/meridian-media/src/subtitle_files.rs`。正文只存一份，就在 `.strm` 旁边，影院、Emby 接口和外部媒体服务器都读它；不要再加数据库或 `<data_dir>` 里的副本。路径记在 `media_subtitles.local_path`，`fetched_at` 不为空才表示文件是当前这条字幕的内容。本地影片自带的字幕（没有网盘编号、不是生成的）只读原文件，绝不改名、覆盖或删除；AI 字幕没有别的来源，即使关了导出也要写。
- `media_subtitles.content` 只剩旧版本留下的正文：不为空时优先读它，由手动任务搬成文件、读回核对后清空，任何新代码都不能再往里写。
- 数据清理（系统体检页，`meridian-db/src/cleanup.rs`、`meridian-server/src/database_cleanup.rs`）只由管理员手动触发，不能加进默认工作流。每类只有一条判定，统计和删除共用；任务走 `MAIN_LANE`，和扫描、整理不会同时跑。新增引用图片、`storage_nodes` 或 `media_files` 的字段时，要同时加进对应判定和测试 `cleanup_removes_leftovers_and_nothing_in_use`（空库，`MERIDIAN_CLEANUP_TEST_DATABASE_URL`），否则会删掉在用的数据。与库内影片 SHA-1 相同的节点不能删，换号播放靠它。
- 批量下载只有两个入口：新入库（「伴生字幕」开关，默认开）和管理员手动点「下载到本地」（`POST /api/v1/media/download-subtitles`，不看开关）。每条停 2 秒，连续失败 5 条就停；分享直连的不批量下载，每条都要申请一次分享直链。「STRM 补写」默认每天运行，只能移动已下载的字幕，不能触发下载或搬数据库正文，否则所有用户都会自动跑全库。下载任务走单独的 `TRICKLE_LANE`，不堵 AI 字幕和秒传。
- 扫描按大小和网盘文件 ID 判断同名字幕是否换过，换过就重新下载，`origin = 'generated'` 的不动。写出的路径要记进整理日志的 `generated_local_paths`，撤销和删除靠它清理。
- 用户删除的分享文件记在 `deleted_share_files`（按分享码 + 文件编号，不分账号），扫描分享时跳过；直接勾选文件或已重新入库的不跳过。只有用户主动删除才走 `delete_for_user`（网页删除任务、Emby 删除），失效分享清理、数据清理等维护删除用 `delete_media_scope`，不能记。
- 批量探测只走 `probe_queue.rs`：全进程共用一个 `LinkGate`，同一时间只探测一个文件，间隔从上一个结束后算起（默认 5 秒，最短 3 秒），不要再加并发。115 CDN 会随机重置连接，这不是风控：失败的文件排到最后，隔 1、2、5 分钟换新直链重试，连续断开就暂停；接口明确报限流或风控才立即停止。任务走单独的 `PROBE_LANE`，等待时不堵扫描。
- ffprobe 不直接读网盘：`probe/single_line.rs` 在本机回环上给它供数，自己用一条长连接按小段顺序取，每段读完整。断线按 `probe::RECONNECT_DELAYS` 最多重连 4 次（0.5、1、2、4 秒，整次探测合计），403 等明确拒绝不重连；探测结束后必须停止重连，否则会和下一个文件抢连接。MP4 原生探测和字幕下载用同一组间隔，断线原因连同 CDN 主机名记进日志，不能记整条直链。MP4 原生探测重连用完后不再交给 ffprobe。直接把直链交给 ffprobe 时，它每次跳转都会新开连接，和旧连接重叠，115 会重置。一次探测最多读 48 MB；MKV 里超过 1 MB 的内封附件（多是字体）由 `mkv_text.rs` 的 `hide_large_attachments` 改标成填充，让 ffprobe 跳过，不要靠调高上限解决。
- 转码器回环拉 115 时不跟随 302，由 `transcode/relay.rs` 转发：同一文件只保留一条上游连接，新请求先结束旧的。ffmpeg 拖动时先开新连接再关旧连接，115 会重置同一直链上并行的读取。
- 网页影院的内封文字字幕由 `embedded_subtitle.rs` 按 MKV 的 Cues 逐句读，从播放位置开始，同一文件同时只读一条轨，读完存到 `<图片缓存目录>/subtitles/`。没读完时应答带 `X-Subtitle-Pending: 1`，前端（`subtitleTrack.ts`）隔几秒重取。读取用的 UA 必须和转码器的 `PROBE_USER_AGENT` 不同，否则两边会读到同一条直链。
- 网页播放器界面用 ArtPlayer（`frontend/src/lib/artPlayer.ts`，播放时才加载）。字幕走浏览器原生字幕轨（`subtitleTrack.ts`），保留 ASS 的位置和样式；弹幕由 `DanmakuLayer.tsx` 画在 canvas 上，官方弹幕插件只提供开关和设置面板，不要把弹幕列表传给它：它每次都遍历全部弹幕，几万条时会卡。传给 ArtPlayer 的文字会当 HTML 插入，来自文件的名称必须先转义（`playerMenus.ts` 的 `escape`）。
- 外网转码前要用户确认（`confirm_remote`，默认开）。是否在家由 `crates/meridian-server/src/viewer_network.rs` 判断：经过的地址全是内网，或公网地址与所访问域名的解析结果一致，才算在家；拿不准时由浏览器测延迟（`frontend/src/lib/nearby.ts`）。判断结果只决定要不要询问，不能当作权限检查。改动时补测试用例。
- `deploy/entrypoint.sh` 只给服务端进程设置 jemalloc 的 `LD_PRELOAD`，不能放到 `setpriv` 之前导出：预加载 jemalloc 后再切换 uid，在部分内核上会直接崩溃。render 节点的属组也在这里通过 `setpriv --groups` 传入。
- `docker/` 和 `scripts/` 是开发专用目录，已列入 `.dockerignore`，不会进入成品镜像的构建上下文。
- 成品镜像以 root 启动 `deploy/entrypoint.sh`，按 `PUID`/`PGID` 修正 `/app/data`、`/app/cache`、`/strm` 的属主后，用 `setpriv` 降权运行；`/media` 的属主永远不会被修改。
- 部署只靠 `compose.yaml` + `.env.example`（或文档站生成器），没有安装脚本。镜像公开：`docker-publish.yml` 推 Docker Hub `alumos0804/meridian`（需要仓库 Secrets `DOCKERHUB_USERNAME`/`DOCKERHUB_TOKEN`），同时继续推 GHCR，供早期指向 `ghcr.io/alumos/meridian` 的部署更新。默认镜像（compose、`.env.example`、`update.rs` 的 `DEFAULT_IMAGE`、文档生成器）统一用 Docker Hub。`deploy/` 会进入构建上下文（Dockerfile 要从中 `COPY` 入口脚本），所以不能列入 `.dockerignore`。
- 版本号在编译期写入二进制：CI 在 `v*` tag 构建时设置 `MERIDIAN_VERSION`（去掉 `v`）和 `MERIDIAN_COMMIT`，本地不设置时回落到 Cargo 版本。控制台的检查更新就是拿它和镜像仓库的 semver tag 比较，所以发版必须打 `vX.Y.Z[-pre]` 形式的 tag。
- 更新日志写在 `crates/meridian-server/changelog.json`。它编进程序，用来显示当前版本的内容；发布流程还会把它附在镜像总清单的 `org.meridian.changelog` 注释里，检查更新时从镜像仓库读出新版本的内容，不依赖文档站。打 tag 前必须先写好新版本的条目，缺条目时 `docker-publish.yml` 会直接失败。内容写给用户看：说明能做什么、改了什么，不写代码细节。
- 默认部署只有 Meridian 和 PostgreSQL 两个容器，不要再加必需的容器。榜单、会话等缓存由 `cache.rs` 放在进程内存（上限 16 MiB，重启清空）；只有设置了 `VALKEY_URL` 才改用 Valkey，这是给已有部署留的，文档和编排里不提供。
- 一键更新是可选的（`compose.yaml` 用 `profiles: [updater]`，生成器用勾选框），由 `updater`（`nickfedor/watchtower`）完成：只开启 `update` 接口，不映射端口，靠 `MERIDIAN_UPDATER_TOKEN` 鉴权，只处理带 `com.centurylinklabs.watchtower.enable=true` 标签的 meridian 容器。Meridian 本身不挂 docker.sock。网页上的「重启服务」让进程正常退出，由 `restart: unless-stopped` 拉起，同样不碰 docker.sock。改 compose 时要同步改 `wiki/assets/docs.js` 里的生成器模板。

## 本地验证成品编排

- 本地构建成品镜像：`docker buildx build --build-context p115-rs=../p115-rs --target runtime -t meridian:local --load .`；
- `compose.yaml` 声明了 `name: meridian`，与开发编排的项目名相同。本地跑成品编排必须设置 `COMPOSE_PROJECT_NAME=meridian-e2e`，并改用其他端口，在仓库外的临时目录里进行，避免覆盖开发容器或改到仓库内的 `.env.example`。

## 用户文档站（`wiki/`）

- 纯静态 HTML/CSS/JS，无构建步骤、无依赖，独立于 `frontend/` 与 `crates/`，已列入 `.dockerignore`；
- `index.html` 是落地页，`docs.html` 是文档页（hash 路由、⌘K 搜索、compose 生成器），共用 `assets/`；
- 本地预览：`python3 -m http.server 8091 --bind 127.0.0.1 --directory wiki`；
- 发布：Cloudflare Workers 后台连接本仓库（Workers Builds，不需要仓库 Secrets）。仓库根目录的 `wrangler.jsonc` 只声明静态资源目录 `./wiki` 和空的 `previews` 块（PR 分支的预览构建跑 `npx wrangler preview`，缺了它会失败），没有 Worker 脚本；后台的 Worker 名称必须与其中的 `name`（`meridian-wiki`）一致。后台设置：构建命令留空，部署命令 `npx wrangler deploy`，根目录留空，构建监视路径为 `wiki/*` 和 `wrangler.jsonc`。Workers 的自定义域名要求域名托管在 Cloudflare。`wrangler.jsonc` 已列入 `.dockerignore`；
- 文档只写已实现的功能，并且始终描述最新版本：不写针对旧版本的升级或迁移提示（“某版本之后加入”“升级后会自动迁移”“早期部署”之类），也不用具体的旧版本号举例，版本号用 `x.y.z` 表示。界面文案或部署方式变化时同步更新 `docs.html`，生成器模板需与 `compose.yaml` 保持一致。
- 配图放在 `wiki/assets/shots/`，用 `<figure class="shot">` 插在章节导语之后，不加图注。图片取自已部署实例：1280×800 视口按 2 倍截图，再压成 1600 宽的 JPEG。截图前隐藏自定义壁纸，并把用户名、局域网 IP、115 UID 换成示例值；系统与凭据库页不配图。界面明显改版时，同步重截对应的图。


## 官方插件（`plugins/`）

- 官方 WASM 插件的源码在 `plugins/`。它是独立的 Cargo 工作区，不属于服务端 workspace，已列入 `.dockerignore`；
- 构建用 `mise run plugins`，目标是 `wasm32-wasip2`（由 rustup 管理），产物拷进 `crates/meridian-plugin-host/official/`，随服务端一起嵌入；
- `.wasm` 产物提交进仓库，成品镜像构建不需要 wasm 工具链。改插件源码或 `crates/meridian-plugin-sdk/wit/meridian-plugin.wit` 后，要重新运行 `mise run plugins` 并一并提交产物；
- `official/fixtures/sandbox-probe.wasm` 只用于沙箱越权测试，不会安装。
- 每类插件调用的燃料、内存和请求数上限在 `component.rs` 的 `InvocationBudget`：搜索和 `resolve` 用 `RESOURCE`，会读大段 JSON 的新调用不要用 `DEFAULT`。调用失败由 `service.rs` 的 `log_failure` 写进 `/api/v1/system/logs`（带操作名和燃料用量），新增调用时要传操作名。

## 网盘插件（`cloud-drive`）

- 115 走原来的代码路径，其他网盘一律由插件实现 WIT 的 `cloud-drive` 接口。插件实例对应一行 `storage_accounts`，`driver_type = 'plugin:<实例 id>'`，由 `crates/meridian-server/src/cloud_drive.rs` 的 `sync_drives` 在启动、安装、启停后同步；
- 入库流程只认数字 ID，插件网盘的字符串 ID 在 `cloud_drive_nodes` 里映射成 9×10¹⁸ 以上的编号（`DRIVE_HANDLE_START`），不会与 115 的 ID 重叠。默认目录存在 `cloud_drives.workspace`，设置项 `cloud_workspace` 只属于 115；
- 插件的错误、超时、停用只能影响它自己的网盘，不能改动 115 的熔断状态或启动流程；
- 卸载插件或删除实例前必须先走 `forget_drive`，清掉账号、编号、媒体条目和生成的文件。以后给网盘增加新的数据，要同时在 `CloudDriveRepo::remove_account` 里清理，并更新测试 `removing_a_drive_leaves_115_alone`（需要一个空的 PG 18 库，用 `MERIDIAN_DRIVE_TEST_DATABASE_URL` 指定）。任何时候都不删网盘里的文件；
- 播放先问插件的 `playback-link`：有直链就 302（可以是网盘转码过的版本），没有或出错时用 `resolve-link` 的原文件；原文件地址需要附加请求头时由 Meridian 转发，目标域名必须在插件获批的域名内。媒体信息、字幕和服务端转码只用原文件：播放地址加 `?original=true` 就不走转码直链；
- 夸克直链拒绝带外站来源页的请求，浏览器拖动时又会绕过 302 直接请求，所以 `frontend/index.html` 的 `referrer` 必须保持 `same-origin`，不能放宽；也不能改成 `no-referrer`，`viewer_network.rs` 要读同站的来源；
- 转发时不能向网盘请求「读到文件末尾」：夸克会把这种连接限到约 0.1 MB/s。`read_ahead.rs` 只发短分段，同时最多 2 个连接；连接数关系到用户账号的风控，不要随意调大。

## 删除 115 账号

- 设置和任务里存的账号编号可能已经失效。取默认目录的账号一律用 `meridian_db::workspace_account`，不要直接用 `cloud_workspace.account_id`：账号没了、又还有别的 115 号时要报错让用户重选，不能悄悄换一个号，目录编号在别的号上不通用；
- 删除走 `delete_storage_account`：同一 `p115_uid` 还有别的登录端就把 `storage_nodes`、分享、媒体库和默认目录转过去；没有就在设置里留下 `account_uid`，把影片对应的网盘文件存进 `removed_account_files`，同一个号再添加时在同一个事务里接回，不访问 115。以后新增按账号存的数据，要同时加进 `hand_over_tx` 和测试 `a_removed_115_account_leaves_its_folders_to_the_same_user`（空库，`MERIDIAN_ACCOUNT_TEST_DATABASE_URL`）；
- 没留在 `removed_account_files` 里的旧影片由 `account_relink.rs` 找回（任务 `account.relink`，添加账号、重新扫码、改了默认目录，或更新后首次启动时排队）：先用整理记录里的文件编号和提取码，向 115 抽查最多 5 个文件，确认是同一个号才接回；其余按影片路径列出所在文件夹，用 SHA-1 对应，每列一个文件夹停 1 秒。不能改成重新识别或扫描整个网盘，STRM 只含影片编号，不用重写。改动后跑测试 `lost_files_are_found_through_logs_and_folders`（空库，`MERIDIAN_RELINK_TEST_DATABASE_URL`）；
- 账号删除后影片条目还在，但 `storage_node_id` 是空的。再扫描到同一个文件时要接回原条目（`lost_its_drive_file`），不能当成重复：否则影片一直不能播放，重复清理还会把唯一的源文件列为多余。

## 借号播放（`borrow_play.rs`）

- 成员的专属 115 小号没有这部影片时，播放池用 `Source::Borrow` 把影片按 SHA-1 秒传到小号根目录的 `Meridian 临时播放`，再用小号的 pickcode 取直链；记录在 `borrowed_copies`/`borrow_dirs`。115 的二次校验由持有文件的账号读一小段直链应答，Cookie 秒传走 `p115-rs` 的 `upload_init`（`initupload.php`）；
- 清理任务只删这个文件夹里的文件，正在播放或 1 小时内用过的副本保留。不要把这个文件夹改到小号的其他目录，也不要借号到主号。

## 资源渠道与洗版（`unlock.rs`、`acquisition.rs`、`upgrade.rs`）

- 一个渠道就是一个搜索插件实例，设置（`acquisition.channels`）按 `instance_slug` 存，配置备份靠它恢复；不要在主程序里写死渠道名。保存过设置后新装的渠道排在最后、上限为 0。
- 搜索一律经过 `resource_search::search_by_names`：原名和译名各搜一次再合并。只搜原名会漏掉中文站的大部分资源。
- 搜索插件在 `extra-json` 的 `published` 里给出发布时间（RFC 3339 或 RFC 2822），主程序统一成 UTC 的 `published_at`，资源弹窗靠它按时间排序。站点不统计做种人数时不要填 `seeders`：自动下载会跳过做种为 0 的资源。
- 资源弹窗按渠道分别请求（`/discover/resources/search` 带 `instance_id`），慢的站点不能拖住其他渠道。片名对不上的（`matched = false`）在任何排序下都排在后面。
- 发现页的榜单按来源分组（`DiscoverCharts.tsx` 的 `chartGroups`）：插件在分类里写了 `group` 就按平台分组，没写就用插件名称；以「Bangumi」开头的并入 Bangumi 那一组。加平台或榜单只改插件，不在主程序里写死平台名。
- 榜单插件只给片名、年份和名次，详情统一用 TMDb 的：主程序用 `find_tmdb_by_title` 对应条目（`scrape/chart_match.rs`，片名要一致、年份要接近，没有年份时只取唯一的或热度明显领先的，拿不准就不对应）。TMDb 每 10 秒最多查 40 次，先到先查，所以一次请求只等 3 秒，没对完的条目带 `matching`，前端隔 3 秒再取，同一片名不会重复排队。
- 榜单的顺序和名次必须是平台自己的，不要用 TMDb 热度代替；几季合并成一条时留下最前的名次，不重新编号。优先读平台公开网页里带的数据，不绕过登录、签名或验证码。`robots.txt` 禁止抓取的来源要先问用户：腾讯视频的榜单接口就是用户同意后才接的。
- 花费记在 `point_spends`，带 `channel` 和 `work`，所有自动获取都要先过 `Budget::allows`。秒传包按实际发出的文件计费，所以先裁剪清单再记账；其他资源在 `resolve_link` 里记账。
- 选资源的顺序：画质差距达到最小升级分差的优先，其次看渠道顺序，最后看每集平均花费。
- 洗版入库时沿用库里的元数据（`meridian-media/src/stored.rs`），不请求 TMDb；新集、资料不全、锁定了自定义标题的作品仍走完整刮削。播放进度在同一个事务里转到新文件。
- 旧文件由 `upgrade::remove_replaced` 经重复清理的流程移入回收站；正在播放的、被分享直连替换的不自动删。

## 求片（`requests.rs`）

- 求片存在 `media_requests`，权限是 `users.can_request`（默认关），接口用 `RequestUser` 校验。成员只能看到、修改自己的求片，看不到花费、订阅和找资源的细节；`media_item_id` 只在成员看得到那个媒体库时才返回（`AuthUser::sees_library`）。
- 同意就是以管理员身份订阅，花费走同一套 `Budget`，不要另写扣费逻辑。贴链接只入库，不建订阅，也不花渠道积分。
- 求片是否完成只看片库里有没有（`settle`），不看资源从哪来；不要在各个入库入口单独改状态。
- 贴链接、选资源拿到的文件用 `ChosenWork` 认定作品，并存进名字带 `[tmdbid=N]` 的专用文件夹，别的扫描先碰到也能认对。新增获取途径时，要把 `work` 一路传下去。
- 渠道的货币名称在 `ChannelConfig.unit`，文案里不要写死「积分」。
- Telegram 的求片按钮用 `r:<码>:<求片 id>`，不依赖内存，重启后旧消息仍然能点；网页助手和机器人共用 `assistant/request_cards.rs`。

## 影院手机布局

- 首页的海报栏用 `POSTER_SHELF`（手机上横滑一排），片库和合集用 `POSTER_GRID`（手机上三列）。轮播在手机上固定高度，换片时下方内容不能跳动。改动后在 320、375、768、1280 宽度下检查页面没有横向溢出。

## 播放状态与起播预热

- `now_playing.rs` 是进程内的播放登记表，不落库，重启清空。播放地址、Emby `Sessions/Playing*`、网页进度上报和转码创建都会写入；转码器自己回环拉流（`PROBE_USER_AGENT` + 127.0.0.1）不能登记成观看者。管理员接口 `GET /api/v1/system/now-playing`，前端页面 `NowPlayingPage.tsx`；
- `playback_warm.rs` 在打开详情页时预取直链（网页影院连借号秒传一起做，Emby 详情只取直链不秒传），在一次播放的第一个进度上报时预取下一集。预取复用 `playback_pool::warm_from_pool`，不开租约、不记流量。限额（同时 2 个、每用户每分钟 3 次、同一文件 10 分钟内不重复）关系到 115 风控，不要随意调大；
- 115 直链和 UA 绑定，预取必须用真正播放时的 UA：网页用浏览器 UA，下一集用当前播放的 UA，Emby 用请求头里的 UA；
- 池子 302 应答带 `Server-Timing: pool;dur=…`，排查起播慢时在浏览器开发者工具里看。

- 网盘插件的 `plugin.toml` 用 `icon` 提供图标（安装时转成 data URI 存进清单，媒体库预览和号池页通过 `DriveIcon.tsx` 取用），用 `[drive] share_hosts` 声明分享链接的域名，助手和 Telegram 机器人据此找到网盘（`cloud_drive::share_drive`）。不要在主程序里写死某个网盘的域名或图标，只有 115 例外；
- 账号改名走 `PATCH /api/v1/accounts/{id}`：插件网盘的名字存在插件实例上，改名时同步改实例。

## 外部评分（`ratings.rs`）

- IMDb 用官方每日数据集，存在 `<data_dir>/imdb-ratings.tsv.gz`，只更新片库里有的编号，写 `media_items.rating_imdb` 时不改 `updated_at`；片库里没有 IMDb 编号时不联网。
- 烂番茄走 MDBList，用管理员自己的密钥。条款要求按需获取、不要定时刷新全部，本地最多存 7 天，所以默认只在打开详情页时查询。节点 `media.rating_backfill`（工作流「补全评分」）只补没有有效分数的作品，用批量接口，每轮最多 1000 部；内置工作流必须保持默认关闭，不要延长 `tomatoes_ratings` 的保留时间。密钥只能放在网址参数里，报错必须先去掉网址。
- 豆瓣没有免授权的接口，网页会跳人机验证，主程序不接。
- 详情页的评分标识（`CinemaDetailPage.tsx` 的 `RatingRow`）是自己画的文字牌和 🍅，不要换成各站的官方 logo 文件：我们没有取得授权。

## 插件市场（`meridian-plugins`）

- 第三方与非内置插件放在单独的开源仓库 `Alumos/meridian-plugins`（本地路径 `../meridian-plugins`）。它同时是市场索引、官方插件合集和开发模板，有自己的 `AGENTS.md`；
- 服务端通过 `plugin_repositories` 表读取各仓库的 `index.json`（schema 1），官方仓库由迁移写入，不可删除。安装包要先通过 SHA-256 校验，再解压到 `<data_dir>/plugins/<id>/<version>/`，`artifact_path` 记为 `package://<id>/<version>`。运行时读取 `plugin.wasm`，并对照 `plugin_packages.sha256_hex` 再校验一次；
- `crates/meridian-plugin-sdk/wit/meridian-plugin.wit` 是接口的唯一来源。修改后要同步复制到 `meridian-plugins/wit/`；1.x 只做向后兼容的增加；
- 市场里的插件不能嵌入本仓库：`meridian-plugins/plugins/media-cover` 是 GPL-3.0-only，不能进 `official/`，也不能进成品镜像；
- 秒传入库（`rapid_ingest.rs`）：搜索插件的 `resolve` 返回 `kind = "p115_rapid"` 的文件清单，Meridian 用自己的 115 账号秒传，再按需调用插件的 `rapid_prepare`、`rapid_sign`、`rapid_report`。主程序不写死任何第三方共享池的域名或协议，对接代码只放在插件里；
- 媒体库封面：插件通过 `host-library` 写入 `libraries.cover_*`，图片存进图片缓存；Emby 兼容层的 `Users/{id}/Views` 和 `Items/{id}/Images/Primary` 会返回这张封面。

## 连续性记录（`.agent/CONTINUITY.md`）

- `.agent/` 只留在本地，已列入 `.gitignore`，不要提交：里面会记到内网地址、真实分享和第三方服务的细节。测试数据同样只用编造的分享码、文件编号和账号；
- 热文件只放最近几天的条目和 `[MILESTONE]` 里程碑。超过 20 KiB 或单条超过 800 字节时 `mise run continuity-check` 失败。超总量时运行 `mise run continuity-archive`：它按天数（默认 2 天）原样把旧条目移到 `.agent/archive/CONTINUITY-YYYY-MM.md`，仍超过 12 KiB 就从最旧的开始移；带 `[KEEP]`、`[MILESTONE]` 或没有日期的条目不动。归档只追加，不改写；
- 长期有效的规则写进本文件，不要只留在 CONTINUITY 里，否则归档后就看不到了；
- 同一件事只留一条：发版后把“未提交”“已推分支”“已发布”这类过程条目合并成一条结果。先用 `python3 scripts/continuity.py archive --only 关键词` 把原条目移进归档，再写新条目；
- 细节放提交说明或 wiki 日志。查旧事用 `rg 关键词 .agent/archive`。
