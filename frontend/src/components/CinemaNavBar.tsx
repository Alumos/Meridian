import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { Button, LinkButton } from './Button'
import { Dialog } from './Dialog'
import {
  ArrowLeftIcon,
  CheckIcon,
  ClapperboardIcon,
  CompassIcon,
  CopyIcon,
  LogOutIcon,
  SearchIcon,
  SlidersIcon,
  TvIcon,
} from './Icons'
import { Segmented } from './Segmented'
import { ThemeMenu } from './ThemeMenu'
import { absoluteUrl } from '../lib/format'
import { useCopiedFlag, useLogout } from '../lib/hooks'
import { fetchBrandingSettings, type SessionUserInfo } from '../lib/api'

export type CinemaCategoryFilter = 'all' | 'movie' | 'tv' | 'anime' | 'collection'

export function CinemaNavBar({
  user,
  activeCategory,
  onSelectCategory,
  searchQuery,
  onSearchChange,
  showFilters = true,
  backToCinema = false,
}: {
  user: SessionUserInfo
  activeCategory?: CinemaCategoryFilter
  onSelectCategory?: (cat: CinemaCategoryFilter) => void
  searchQuery?: string
  onSearchChange?: (q: string) => void
  showFilters?: boolean
  backToCinema?: boolean
}) {
  const [embyModalOpen, setEmbyModalOpen] = useState(false)
  const { isCopied, copy } = useCopiedFlag()
  const logoutMutation = useLogout()
  const brandingQuery = useQuery({
    queryKey: ['settings', 'branding'],
    queryFn: fetchBrandingSettings,
    staleTime: 5 * 60 * 1000,
  })
  const cinemaName = brandingQuery.data?.cinema_name || 'Meridian 影院'
  const embyServerName = brandingQuery.data?.emby_server_name || 'Meridian'
  const serverOrigin = typeof window !== 'undefined' ? absoluteUrl('') : 'http://127.0.0.1:8080'

  const canRequest = user.role !== 'super_admin' && user.can_request

  const tabs: { value: CinemaCategoryFilter; label: string }[] = [
    { value: 'all', label: '首页' },
    { value: 'movie', label: '电影' },
    { value: 'tv', label: '剧集' },
    { value: 'anime', label: '动画' },
    { value: 'collection', label: '合集' },
  ]

  return (
    <>
      <header className="sticky top-0 z-40 px-4 pt-3 sm:px-8">
        <div className="mrd-glass mx-auto flex max-w-[1440px] flex-wrap items-center justify-between gap-x-3 gap-y-2.5 rounded-[22px] px-3 py-2.5 sm:px-5 lg:justify-start lg:gap-x-5">
          <div className="flex shrink-0 items-center gap-2 sm:gap-5">
            {backToCinema ? (
              <Link
                to="/cinema"
                aria-label="返回影院首页"
                className="flex items-center gap-2 rounded-xl px-2.5 py-1.5 text-xs font-medium transition-colors hover:bg-black/5 dark:hover:bg-white/10"
                style={{ color: 'var(--mrd-text-secondary)' }}
              >
                <ArrowLeftIcon size={15} />
                <span className="hidden sm:inline">返回影院首页</span>
              </Link>
            ) : null}

            {/* On a phone the search needs its room. */}
            <Link to="/cinema" className={`${canRequest && onSearchChange ? 'hidden sm:flex' : 'flex'} items-center gap-2.5`}>
              <div
                className="flex h-8 w-8 items-center justify-center rounded-xl"
                style={{ backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }}
              >
                <ClapperboardIcon size={17} />
              </div>
              <div className="hidden min-w-0 sm:block">
                <p className="max-w-[14rem] truncate text-sm font-semibold leading-none tracking-tight">
                  {cinemaName}
                </p>
                <p className="mt-0.5 text-[10px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                  私有影库
                </p>
              </div>
            </Link>
          </div>

          {/* A row of its own until everything fits on one. */}
          {showFilters && onSelectCategory ? (
            <Segmented
              label="影院分类"
              value={activeCategory ?? 'all'}
              onChange={onSelectCategory}
              options={tabs}
              stretch
              className="order-last lg:order-none lg:w-fit"
            />
          ) : null}

          <div className="flex min-w-0 flex-1 items-center justify-end gap-1 sm:gap-2.5">
            {onSearchChange ? (
              <div className="relative min-w-0 flex-1 sm:max-w-56">
                <SearchIcon
                  size={14}
                  className="pointer-events-none absolute left-3 top-1/2 -translate-y-1/2"
                  style={{ color: 'var(--mrd-text-tertiary)' }}
                />
                <input
                  type="search"
                  value={searchQuery ?? ''}
                  onChange={(e) => onSearchChange(e.target.value)}
                  placeholder="搜片名 / 拼音首字母…"
                  className="mrd-input !py-1.5 !text-xs"
                  style={{ paddingLeft: '2.15rem' }}
                  aria-label="搜索影库影片"
                />
              </div>
            ) : null}

            {canRequest ? (
              <LinkButton to="/discover" variant="tonal" aria-label="求片">
                <CompassIcon size={14} />
                <span className="hidden sm:inline">求片</span>
              </LinkButton>
            ) : null}

            <Button variant="ghost" onClick={() => setEmbyModalOpen(true)} title="Infuse / VidHub / Emby 直连参数">
              <TvIcon size={14} />
              <span className="hidden md:inline">客户端接入</span>
            </Button>

            <ThemeMenu />

            {user.role === 'super_admin' ? (
              <LinkButton to="/">
                <SlidersIcon size={14} />
                <span className="hidden sm:inline">管理后台</span>
              </LinkButton>
            ) : (
              <div className="flex shrink-0 items-center gap-1.5">
                <span
                  className="hidden rounded-xl px-2.5 py-1.5 text-xs font-medium sm:inline-flex"
                  style={{ backgroundColor: 'var(--mrd-bg-subtle)', color: 'var(--mrd-text-secondary)' }}
                >
                  {user.username}
                </span>
                <Button onClick={() => logoutMutation.mutate()} disabled={logoutMutation.isPending} title="退出当前账号">
                  <LogOutIcon size={14} />
                  <span className="hidden sm:inline">退出</span>
                </Button>
              </div>
            )}
          </div>
        </div>
      </header>

      <Dialog
        open={embyModalOpen}
        onClose={() => setEmbyModalOpen(false)}
        leading={
          <div
            className="flex h-10 w-10 items-center justify-center rounded-2xl"
            style={{ backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }}
          >
            <TvIcon size={19} />
          </div>
        }
        title="客户端直连参数"
        subtitle="Infuse · VidHub · SenPlayer · Emby / Apple TV"
      >
        <div className="space-y-3 text-xs">
          <div
            className="rounded-2xl border p-3.5"
            style={{ backgroundColor: 'var(--mrd-bg-subtle)', borderColor: 'var(--mrd-border-subtle)' }}
          >
            <p className="font-medium" style={{ color: 'var(--mrd-text-primary)' }}>
              外部播放器接入说明
            </p>
            <p className="mt-1 leading-relaxed" style={{ color: 'var(--mrd-text-secondary)' }}>
              在 Infuse / VidHub / Emby 客户端中新增 <strong>Emby 服务器</strong> 并填入下方地址即可直连播放，媒体流直接走 115 CDN 不经 NAS 中转。你也可以在「系统设置」管理本地生成的{' '}
              <code className="font-mono">.strm</code> 文件存放目录。
            </p>
          </div>

          <div className="space-y-2">
            <div
              className="flex items-center justify-between gap-2 rounded-2xl border px-3.5 py-2.5"
              style={{ borderColor: 'var(--mrd-border-subtle)' }}
            >
              <div className="min-w-0">
                <p className="text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                  服务器名称
                </p>
                <p className="truncate text-xs font-semibold">{embyServerName}</p>
              </div>
            </div>

            <div
              className="flex items-center justify-between gap-2 rounded-2xl border px-3.5 py-2.5"
              style={{ borderColor: 'var(--mrd-border-subtle)' }}
            >
              <div className="min-w-0">
                <p className="text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                  服务器地址
                </p>
                <p className="truncate font-mono text-xs font-semibold">{serverOrigin}</p>
              </div>
              <Button variant="tonal" size="sm" onClick={() => void copy(serverOrigin, 'origin')}>
                {isCopied('origin') ? <CheckIcon size={13} /> : <CopyIcon size={13} />}
                <span>{isCopied('origin') ? '已复制' : '复制'}</span>
              </Button>
            </div>

            <div
              className="flex items-center justify-between gap-2 rounded-2xl border px-3.5 py-2.5"
              style={{ borderColor: 'var(--mrd-border-subtle)' }}
            >
              <div className="min-w-0">
                <p className="text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                  登录用户名
                </p>
                <p className="truncate font-mono text-xs font-semibold">{user.username}</p>
              </div>
              <Button size="sm" onClick={() => void copy(user.username, 'user')}>
                {isCopied('user') ? <CheckIcon size={13} /> : <CopyIcon size={13} />}
                <span>{isCopied('user') ? '已复制' : '复制'}</span>
              </Button>
            </div>
          </div>
        </div>
      </Dialog>
    </>
  )
}
