import type { ReactNode } from 'react'
import {
  ActivityIcon,
  CloudIcon,
  CompassIcon,
  DashboardIcon,
  FilmIcon,
  FolderIcon,
  InboxIcon,
  LibraryIcon,
  PuzzleIcon,
  SettingsIcon,
  ShieldCheckIcon,
  SlidersIcon,
  SparklesIcon,
  TvIcon,
  UsersIcon,
  WorkflowIcon,
} from './Icons'

export interface NavItem {
  to:
    | '/'
    | '/now-playing'
    | '/libraries'
    | '/library-preview'
    | '/organize'
    | '/tasks'
    | '/storage'
    | '/files'
    | '/presets'
    | '/discover'
    | '/requests'
    | '/automation'
    | '/plugins'
    | '/users'
    | '/settings'
    | '/doctor'
  label: string
  /** Extra words that find the page in the command palette. */
  keywords: string
  icon: ReactNode
}

const PRIMARY_NAV: NavItem[] = [
  { to: '/', label: '概览仪表盘', keywords: 'home 首页 总览', icon: <DashboardIcon size={17} /> },
  { to: '/now-playing', label: '播放状态', keywords: 'playing 正在播放 在线 会话 转码', icon: <TvIcon size={17} /> },
  { to: '/library-preview', label: '媒体库预览', keywords: 'library 海报 片库', icon: <FilmIcon size={17} /> },
  { to: '/libraries', label: '媒体库目录', keywords: 'library 扫描 分类 目录', icon: <LibraryIcon size={17} /> },
  { to: '/organize', label: '入库与整理', keywords: 'organize 日志 纠偏 重复', icon: <SparklesIcon size={17} /> },
  { to: '/tasks', label: '任务记录', keywords: 'tasks 历史 进度 队列', icon: <ActivityIcon size={17} /> },
  { to: '/storage', label: '网盘号池管理', keywords: 'storage 账号 网盘 扫码', icon: <CloudIcon size={17} /> },
  { to: '/files', label: '文件管理', keywords: 'files 上传 重命名', icon: <FolderIcon size={17} /> },
  { to: '/presets', label: '预设与规则', keywords: 'presets 命名 画质 洗版', icon: <SlidersIcon size={17} /> },
]

const SECONDARY_NAV: NavItem[] = [
  { to: '/discover', label: '发现与订阅', keywords: 'discover 榜单 搜片', icon: <CompassIcon size={17} /> },
  { to: '/requests', label: '求片管理', keywords: 'request 家人 审批', icon: <InboxIcon size={17} /> },
  { to: '/automation', label: '自动化', keywords: 'workflow 工作流 定时', icon: <WorkflowIcon size={17} /> },
  { to: '/plugins', label: '插件中心', keywords: 'plugins 市场 扩展', icon: <PuzzleIcon size={17} /> },
]

const ADMIN_NAV: NavItem[] = [
  { to: '/users', label: '用户与权限', keywords: 'users 成员 账号 权限', icon: <UsersIcon size={17} /> },
  { to: '/settings', label: '系统与凭据库', keywords: 'settings 设置 密钥 更新 tmdb', icon: <SettingsIcon size={17} /> },
  { to: '/doctor', label: '系统体检', keywords: 'doctor 诊断 检查', icon: <ShieldCheckIcon size={17} /> },
]

export const NAV_GROUPS = [
  { label: '核心工作台', items: PRIMARY_NAV },
  { label: '媒体生态', items: SECONDARY_NAV },
  { label: '管理', items: ADMIN_NAV },
]
