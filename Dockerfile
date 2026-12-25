# syntax=docker/dockerfile:1.9
# 生产容器由 GitHub Actions 双架构原生构建（runtime-ci 目标复用云端预编译缓存，几秒封包）；
# 手动从完整源码自建时请附带同级 SDK 上下文：
#   docker buildx build --build-context p115-rs=../p115-rs -t meridian:local --load .

# 1. 前端静态构建（独立源码构建使用；CI 流水线中由 Runner 缓存提前产好）
FROM --platform=$BUILDPLATFORM node:24-bookworm-slim AS web-builder
WORKDIR /web
RUN corepack enable
COPY frontend/package.json ./
COPY frontend/pnpm-lock.yaml* ./
RUN if [ -f pnpm-lock.yaml ]; then pnpm install --frozen-lockfile; else pnpm install; fi
COPY frontend/ ./
RUN pnpm build

# 2. Rust 后端源码构建（独立源码构建使用；基于 Debian 12 glibc 2.36，向后兼容 Ubuntu 24.04）
FROM rust:1.97-bookworm AS rust-builder
WORKDIR /src
RUN apt-get update && apt-get install -y --no-install-recommends pkg-config && \
    rm -rf /var/lib/apt/lists/*

COPY --from=p115-rs Cargo.toml /p115-rs/
COPY --from=p115-rs crates /p115-rs/crates
COPY . .
RUN rm -f rust-toolchain.toml && cp .cargo/config.toml.example .cargo/config.toml
COPY --from=web-builder /web/dist ./frontend/dist

# 可选：写进二进制的版本号与提交，控制台据此检查更新
ARG MERIDIAN_VERSION=
ARG MERIDIAN_COMMIT=
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release -p meridian-server && \
    cp /src/target/release/meridian-server /usr/local/bin/meridian-server

# 3. 轻量运行基底（Ubuntu 24.04 同源 glibc 2.39，跨提交极高缓存命中）
# ffmpeg/ffprobe 用 jellyfin-ffmpeg：自带 Intel 核显驱动和支持杜比视界的色调映射滤镜，体积也比发行版的小
FROM scratch AS ffmpeg-amd64
ADD --checksum=sha256:22e3bbb6ca67f4d7badb16ae4a3c677940b97cb76eb273af7d70f6cb2b9b62bf \
  https://github.com/jellyfin/jellyfin-ffmpeg/releases/download/v8.1.3-2/jellyfin-ffmpeg8_8.1.3-2-noble_amd64.deb /ffmpeg.deb
FROM scratch AS ffmpeg-arm64
ADD --checksum=sha256:feaf81775079ce08fd6c07a478b16562454c61e5ed4fb15e3bff762543d6f337 \
  https://github.com/jellyfin/jellyfin-ffmpeg/releases/download/v8.1.3-2/jellyfin-ffmpeg8_8.1.3-2-noble_arm64.deb /ffmpeg.deb
ARG TARGETARCH
FROM ffmpeg-${TARGETARCH} AS ffmpeg-package

FROM ubuntu:24.04 AS runtime-base
ENV DEBIAN_FRONTEND=noninteractive
RUN --mount=type=bind,from=ffmpeg-package,target=/pkg \
    apt-get update && apt-get install -y --no-install-recommends ca-certificates tzdata libjemalloc2 /pkg/ffmpeg.deb && \
    ln -s /usr/lib/jellyfin-ffmpeg/ffmpeg /usr/lib/jellyfin-ffmpeg/ffprobe /usr/local/bin/ && \
    rm -rf /var/lib/apt/lists/* && \
    if id -u ubuntu >/dev/null 2>&1; then \
        usermod -l meridian -d /home/meridian -m ubuntu && groupmod -n meridian ubuntu; \
    else \
        groupadd -g 1000 meridian && useradd -u 1000 -g meridian -m meridian; \
    fi
LABEL org.opencontainers.image.source="https://github.com/Alumos/Meridian" \
      org.opencontainers.image.description="Meridian 私有媒体库中枢（单端口 :8080）"
# 以 root 启动，入口脚本按 PUID/PGID 修正 /app/data、/app/cache、/strm 属主后降权运行服务
COPY --chmod=755 deploy/entrypoint.sh /usr/local/bin/meridian-entrypoint
WORKDIR /app
EXPOSE 8080
ENV MERIDIAN_PORT=8080 PUID=1000 PGID=1000 \
    MALLOC_ARENA_MAX=2 MALLOC_MMAP_THRESHOLD_=131072 MALLOC_TRIM_THRESHOLD_=131072 \
    MALLOC_CONF="background_thread:true,dirty_decay_ms:1000,muzzy_decay_ms:0,narenas:2"
# dash 不支持 /dev/tcp，必须用 bash；按 /healthz 的响应体判断，而不只是端口能连上
HEALTHCHECK --interval=30s --timeout=5s --start-period=30s --retries=3 \
  CMD ["bash", "-c", "exec 3<>/dev/tcp/127.0.0.1/${MERIDIAN_PORT:-8080} && printf 'GET /healthz HTTP/1.0\\r\\nHost: localhost\\r\\n\\r\\n' >&3 && grep -q '\"ok\"' <&3"]
ENTRYPOINT ["/usr/local/bin/meridian-entrypoint"]

# 4a. CI 秒级封包目标：直接接收 GitHub Runner 复用 rust-cache 增量编好的产物
FROM runtime-base AS runtime-ci
COPY --from=prebuilt meridian-server /usr/local/bin/meridian-server

# 4b. 默认源码自建目标：使用第 2 阶段容器内编译产物
FROM runtime-base AS runtime
COPY --from=rust-builder /usr/local/bin/meridian-server /usr/local/bin/meridian-server
