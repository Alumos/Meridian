# 仅供本机开发：给直接跑在宿主机上的 dev 服务提供 ffprobe（scripts/ffprobe-dev.sh 调用）。
# 用 Ubuntu 24.04 的 apt ffmpeg，只负责探测（成品镜像用 jellyfin-ffmpeg），按本机原生架构构建，
# 不参与 GitHub Actions，也不进入成品镜像；成品镜像里的 ffprobe 由主 Dockerfile 提供。
FROM ubuntu:24.04
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates ffmpeg && \
    rm -rf /var/lib/apt/lists/*
# 服务端 25s 超时只能杀掉 docker CLI，容器内再加 30s 强制超时，确保不会残留 ffprobe 进程。
ENTRYPOINT ["timeout", "-s", "KILL", "30", "ffprobe"]
