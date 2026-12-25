#!/bin/sh
# Meridian 容器入口：以 root 启动时按 PUID/PGID 修正可写目录属主后降权运行（群晖 / 飞牛 / Unraid 等 NAS 常用约定）。
# 只修正 Meridian 自己的配置、缓存与 STRM 目录；/media 等用户媒体目录从不改动属主。
set -eu

PUID="${PUID:-1000}"
PGID="${PGID:-1000}"
SERVER=/usr/local/bin/meridian-server

# 内存分配器：MERIDIAN_ALLOCATOR=auto（默认）先在 jemalloc 下跑一次服务端自检，崩溃或超时就改用 glibc malloc；
# jemalloc 跳过自检强制使用；system 直接用 glibc。自己设置了 LD_PRELOAD（含空值）时不干预。
self_check() {
  status=0
  LD_PRELOAD="$1" timeout -s KILL 20 "$SERVER" --self-check >/dev/null || status=$?
  return "$status"
}

PRELOAD=""
pick_allocator() {
  [ "${LD_PRELOAD+x}" = x ] && return 0
  mode="${MERIDIAN_ALLOCATOR:-auto}"
  case "$mode" in
    auto | jemalloc) ;;
    system)
      echo "meridian-entrypoint: 内存分配器 glibc（MERIDIAN_ALLOCATOR=system）"
      return 0
      ;;
    *)
      echo "meridian-entrypoint: 未知的 MERIDIAN_ALLOCATOR=$mode，改用 glibc"
      return 0
      ;;
  esac
  for allocator in /usr/lib/x86_64-linux-gnu/libjemalloc.so.2 /usr/lib/aarch64-linux-gnu/libjemalloc.so.2; do
    [ -r "$allocator" ] || continue
    if [ "$mode" = auto ] && ! self_check "$allocator"; then
      echo "meridian-entrypoint: jemalloc 自检失败（退出码 $status），改用 glibc"
      self_check "" || echo "meridian-entrypoint: glibc 下自检同样失败（退出码 $status），问题不在内存分配器"
      return 0
    fi
    PRELOAD="$allocator"
    echo "meridian-entrypoint: 内存分配器 jemalloc"
    return 0
  done
}

pick_allocator

# jemalloc 只给服务进程预载：setpriv 自己带着它切换用户时会崩溃。
set -- "$SERVER" "$@"
[ -z "$PRELOAD" ] || set -- env "LD_PRELOAD=$PRELOAD" "$@"

if [ "$(id -u)" != "0" ]; then
  exec "$@"
fi

for dir in /app/data /app/cache "${MERIDIAN_STRM_MOUNT:-/strm}"; do
  mkdir -p "$dir"
  if [ "$(stat -c '%u:%g' "$dir")" != "$PUID:$PGID" ]; then
    echo "meridian-entrypoint: 修正 $dir 属主为 $PUID:$PGID"
    chown -R "$PUID:$PGID" "$dir"
  fi
done

# 映射了核显时，把显卡设备所属的组加给服务进程，否则降权后打不开 /dev/dri。
groups=""
for device in /dev/dri/renderD*; do
  [ -e "$device" ] || continue
  gid="$(stat -c '%g' "$device")"
  case ",$groups," in
    *",$gid,"*) ;;
    *) groups="${groups:+$groups,}$gid" ;;
  esac
done
if [ -n "$groups" ]; then
  set -- "--groups=$groups" --inh-caps=-all "$@"
else
  set -- --clear-groups --inh-caps=-all "$@"
fi

exec setpriv --reuid="$PUID" --regid="$PGID" "$@"
