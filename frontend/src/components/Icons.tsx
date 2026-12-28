import type { SVGProps } from 'react'

type IconProps = SVGProps<SVGSVGElement> & {
  size?: number
}

function baseProps(size: number, props: SVGProps<SVGSVGElement>): SVGProps<SVGSVGElement> {
  return {
    width: size,
    height: size,
    viewBox: '0 0 24 24',
    fill: 'none',
    stroke: 'currentColor',
    strokeWidth: 1.75,
    strokeLinecap: 'round',
    strokeLinejoin: 'round',
    'aria-hidden': true,
    ...props,
  }
}

export function ShieldCheckIcon({ size = 18, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M12 3l7 3v5.5c0 4.6-2.9 8.4-7 9.5-4.1-1.1-7-4.9-7-9.5V6l7-3z" />
      <path d="M9 12.2l2 2 4.2-4.4" />
    </svg>
  )
}

export function CloudIcon({ size = 18, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M7 18h10.2a4.3 4.3 0 00.5-8.57A5.5 5.5 0 007.1 8.6 3.9 3.9 0 007 18z" />
    </svg>
  )
}

export function FolderIcon({ size = 18, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M3.5 6.5a2 2 0 012-2h4l2 2h7a2 2 0 012 2v8a2 2 0 01-2 2h-13a2 2 0 01-2-2v-10z" />
    </svg>
  )
}

export function SlidersIcon({ size = 18, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M4 7h16M4 17h16M9 4v6M15 14v6" />
    </svg>
  )
}

export function QrCodeIcon({ size = 18, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <rect x="3.5" y="3.5" width="6.5" height="6.5" rx="1.2" />
      <rect x="14" y="3.5" width="6.5" height="6.5" rx="1.2" />
      <rect x="3.5" y="14" width="6.5" height="6.5" rx="1.2" />
      <path d="M14 14h2.5v2.5H14zM18.5 14H20.5v2.5M14 18.5h2.5v2M18.5 18.5h2v2" />
    </svg>
  )
}

export function CheckIcon({ size = 16, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M5 12.5l4.2 4.2L19 7" />
    </svg>
  )
}

export function ArrowRightIcon({ size = 16, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M5 12h14M13 6l6 6-6 6" />
    </svg>
  )
}

export function ArrowLeftIcon({ size = 16, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M19 12H5M11 6l-6 6 6 6" />
    </svg>
  )
}

export function EyeIcon({ size = 17, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M2.5 12s3.5-6 9.5-6 9.5 6 9.5 6-3.5 6-9.5 6-9.5-6-9.5-6z" />
      <circle cx="12" cy="12" r="2.7" />
    </svg>
  )
}

export function EyeOffIcon({ size = 17, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M3 3l18 18M10.6 6.2A9.6 9.6 0 0121.5 12s-1.2 2.2-3.4 4M6.8 6.8C4.3 8.4 2.5 12 2.5 12s3.5 6 9.5 6c1.8 0 3.4-.4 4.8-1.1" />
    </svg>
  )
}

export function SunIcon({ size = 15, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <circle cx="12" cy="12" r="4" />
      <path d="M12 2.5v2M12 19.5v2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M2.5 12h2M19.5 12h2M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4" />
    </svg>
  )
}

export function MoonIcon({ size = 15, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M20.2 14.4A8.2 8.2 0 019.6 3.8a8.5 8.5 0 1010.6 10.6z" />
    </svg>
  )
}

export function SparklesIcon({ size = 18, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M12 3l1.7 4.3L18 9l-4.3 1.7L12 15l-1.7-4.3L6 9l4.3-1.7L12 3z" />
      <path d="M19 15l.8 2 .2.1 2 .8-2 .8-.8 2-.8-2-2-.8 2-.8.8-2z" />
    </svg>
  )
}

export function RefreshIcon({ size = 16, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M20 11a8 8 0 00-14.3-4.9L4 8M4 4v4h4M4 13a8 8 0 0014.3 4.9L20 16M20 20v-4h-4" />
    </svg>
  )
}

export function LogOutIcon({ size = 16, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M9 21H5a2 2 0 01-2-2V5a2 2 0 012-2h4M16 17l5-5-5-5M21 12H9" />
    </svg>
  )
}

export function HistoryIcon({ size = 16, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M3 12a9 9 0 103-6.7L3 8M3 3v5h5M12 7v5l3 2" />
    </svg>
  )
}

export function FilmIcon({ size = 18, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <rect x="3" y="5" width="18" height="14" rx="2.5" />
      <path d="M7 5v14M17 5v14M3 9.5h4M3 14.5h4M17 9.5h4M17 14.5h4" />
    </svg>
  )
}

export function KeyIcon({ size = 18, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <circle cx="8" cy="14" r="4.2" />
      <path d="M11.2 11.2L20.5 2M17 5.5l2.5 2.5M14.5 8l2 2" />
    </svg>
  )
}

export function ChevronDownIcon({ size = 16, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M6 9l6 6 6-6" />
    </svg>
  )
}

export function DashboardIcon({ size = 18, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <rect x="3.5" y="3.5" width="7.2" height="8.5" rx="2" />
      <rect x="13.3" y="3.5" width="7.2" height="5.5" rx="2" />
      <rect x="13.3" y="11.5" width="7.2" height="9" rx="2" />
      <rect x="3.5" y="14.5" width="7.2" height="6" rx="2" />
    </svg>
  )
}

export function LibraryIcon({ size = 18, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M4 5.5A1.5 1.5 0 015.5 4h2A1.5 1.5 0 019 5.5v13A1.5 1.5 0 017.5 20h-2A1.5 1.5 0 014 18.5v-13z" />
      <path d="M9.5 4h2A1.5 1.5 0 0113 5.5v13a1.5 1.5 0 01-1.5 1.5h-2" />
      <path d="M14 5.2l4.4-1.1a1.4 1.4 0 011.7 1l2.8 11.4a1.4 1.4 0 01-1 1.7l-4.4 1.1L14 5.2z" />
    </svg>
  )
}

export function SettingsIcon({ size = 18, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <circle cx="12" cy="12" r="3" />
      <path d="M19.4 15a1.6 1.6 0 00.3 1.8l.1.1a2 2 0 01-2.8 2.8l-.1-.1a1.6 1.6 0 00-1.8-.3 1.6 1.6 0 00-1 1.5V21a2 2 0 01-4 0v-.1a1.6 1.6 0 00-1-1.5 1.6 1.6 0 00-1.8.3l-.1.1a2 2 0 01-2.8-2.8l.1-.1a1.6 1.6 0 00.3-1.8 1.6 1.6 0 00-1.5-1H3a2 2 0 010-4h.1a1.6 1.6 0 001.5-1 1.6 1.6 0 00-.3-1.8l-.1-.1a2 2 0 012.8-2.8l.1.1a1.6 1.6 0 001.8.3h.1a1.6 1.6 0 001-1.5V3a2 2 0 014 0v.1a1.6 1.6 0 001 1.5 1.6 1.6 0 001.8-.3l.1-.1a2 2 0 012.8 2.8l-.1.1a1.6 1.6 0 00-.3 1.8v.1a1.6 1.6 0 001.5 1H21a2 2 0 010 4h-.1a1.6 1.6 0 00-1.5 1z" />
    </svg>
  )
}

export function CompassIcon({ size = 18, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <circle cx="12" cy="12" r="9" />
      <path d="M15.8 8.2l-2.2 5.4-5.4 2.2 2.2-5.4 5.4-2.2z" />
    </svg>
  )
}

export function WorkflowIcon({ size = 18, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <rect x="3.5" y="4" width="6" height="5" rx="1.4" />
      <rect x="14.5" y="4" width="6" height="5" rx="1.4" />
      <rect x="9" y="15" width="6" height="5" rx="1.4" />
      <path d="M6.5 9v2.5a1.5 1.5 0 001.5 1.5h8a1.5 1.5 0 001.5-1.5V9M12 13v2" />
    </svg>
  )
}

export function MenuIcon({ size = 18, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M4 7h16M4 12h16M4 17h16" />
    </svg>
  )
}

export function PlusIcon({ size = 16, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M12 5v14M5 12h14" />
    </svg>
  )
}

export function TrashIcon({ size = 15, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M4 7h16M9 7V4.5a1 1 0 011-1h4a1 1 0 011 1V7M7 7l1 12.5a1 1 0 001 .5h6a1 1 0 001-.5L17 7" />
    </svg>
  )
}

export function XIcon({ size = 16, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M6 6l12 12M18 6L6 18" />
    </svg>
  )
}

export function FileIcon({ size = 17, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M14 3.5H7a2 2 0 00-2 2v13a2 2 0 002 2h10a2 2 0 002-2V8.5L14 3.5z" />
      <path d="M14 3.5V8.5h5" />
    </svg>
  )
}

export function CopyIcon({ size = 15, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <rect x="9" y="9" width="11" height="11" rx="2" />
      <path d="M5 15H4a2 2 0 01-2-2V4a2 2 0 012-2h9a2 2 0 012 2v1" />
    </svg>
  )
}

export function ScissorsIcon({ size = 15, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <circle cx="6.5" cy="6.5" r="2.5" />
      <circle cx="6.5" cy="17.5" r="2.5" />
      <path d="M20 4L8.3 15.7M14.5 14.5L20 20M8.3 8.3L12 12" />
    </svg>
  )
}

export function ClipboardIcon({ size = 15, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <rect x="6" y="4" width="12" height="16" rx="2" />
      <path d="M9 4.5h6v-1.5a1 1 0 00-1-1h-4a1 1 0 00-1 1V4.5z" />
    </svg>
  )
}

export function EditIcon({ size = 15, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M12 20h9M16.5 3.5a2.1 2.1 0 013 3L7 19l-4 1 1-4L16.5 3.5z" />
    </svg>
  )
}

export function FolderPlusIcon({ size = 16, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M3 6.5A2.5 2.5 0 015.5 4H9l2 2.5h7.5A2.5 2.5 0 0121 9v8.5a2.5 2.5 0 01-2.5 2.5h-13A2.5 2.5 0 013 17.5V6.5z" />
      <path d="M12 10.5v5M9.5 13h5" />
    </svg>
  )
}

export function ArrowUpIcon({ size = 15, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M12 19V5M6 11l6-6 6 6" />
    </svg>
  )
}

export function ArrowDownIcon({ size = 15, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M12 5v14M6 13l6 6 6-6" />
    </svg>
  )
}

export function GripVerticalIcon({ size = 15, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)} fill="currentColor" stroke="none">
      {[5, 12, 19].map((y) => (
        <g key={y}>
          <circle cx="9" cy={y} r="1.65" />
          <circle cx="15" cy={y} r="1.65" />
        </g>
      ))}
    </svg>
  )
}

export function ChevronLeftIcon({ size = 14, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M15 6l-6 6 6 6" />
    </svg>
  )
}

export function ChevronRightIcon({ size = 14, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M9 6l6 6-6 6" />
    </svg>
  )
}

export function HardDriveIcon({ size = 17, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <rect x="3" y="5" width="18" height="14" rx="2.5" />
      <path d="M3 14h18M7 16.5h.01M10.5 16.5h.01" />
    </svg>
  )
}

export function SearchIcon({ size = 15, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <circle cx="11" cy="11" r="6.5" />
      <path d="M16 16l4 4" />
    </svg>
  )
}

export function ActivityIcon({ size = 15, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M3 12h4l2.5-6 4 12 2.5-6H21" />
    </svg>
  )
}

export function PlayIcon({ size = 16, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M6.5 4.8L19.2 12L6.5 19.2V4.8Z" fill="currentColor" stroke="none" />
    </svg>
  )
}

export function ClapperboardIcon({ size = 18, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M3.5 9.5h17v9.5a2 2 0 01-2 2h-13a2 2 0 01-2-2V9.5z" />
      <path d="M3.5 9.5l2-4.8h13.8l1.2 4.8M8.5 4.7l2 4.8M13.8 4.7l2 4.8" />
    </svg>
  )
}

export function PuzzleIcon({ size = 17, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M19 11V7.5a2 2 0 00-2-2h-3.2a2.2 2.2 0 01-4.4 0H6a2 2 0 00-2 2v3.2a2.2 2.2 0 010 4.4V18.5a2 2 0 002 2h3.4a2.2 2.2 0 014.4 0H17a2 2 0 002-2v-3.1a2.2 2.2 0 010-4.4z" />
    </svg>
  )
}

export function InboxIcon({ size = 17, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M22 12h-6l-2 3h-4l-2-3H2" />
      <path d="M5.5 5.1 2 12v6a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-6l-3.5-6.9A2 2 0 0 0 16.8 4H7.2a2 2 0 0 0-1.7 1.1z" />
    </svg>
  )
}

export function LinkIcon({ size = 16, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M10 14a4.5 4.5 0 006.4.4l2.6-2.6a4.5 4.5 0 00-6.4-6.4l-1.2 1.2" />
      <path d="M14 10a4.5 4.5 0 00-6.4-.4L5 12.2a4.5 4.5 0 006.4 6.4l1.2-1.2" />
    </svg>
  )
}

export function BellIcon({ size = 17, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M6 16.5V11a6 6 0 0112 0v5.5l1.5 2h-15l1.5-2z" />
      <path d="M10 20.5a2.2 2.2 0 004 0" />
    </svg>
  )
}

export function HeartIcon({ size = 16, filled = false, ...props }: IconProps & { filled?: boolean }) {
  return (
    <svg {...baseProps(size, props)}>
      <path
        d="M12 20.3s-7.5-4.6-7.5-10.1A4.3 4.3 0 0112 7.6a4.3 4.3 0 017.5 2.6c0 5.5-7.5 10.1-7.5 10.1z"
        fill={filled ? 'currentColor' : 'none'}
      />
    </svg>
  )
}

export function StarIcon({ size = 14, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path
        d="M12 3.2l2.6 5.4 6 .9-4.3 4.2 1 6-5.3-2.8-5.3 2.8 1-6-4.3-4.2 6-.9L12 3.2z"
        fill="currentColor"
        stroke="none"
      />
    </svg>
  )
}

export function CheckCircleIcon({ size = 15, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <circle cx="12" cy="12" r="9" />
      <path d="M8.5 12.2l2.3 2.3 4.8-5" />
    </svg>
  )
}

export function InfoIcon({ size = 15, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <circle cx="12" cy="12" r="9" />
      <path d="M12 11v5M12 7.8h.01" />
    </svg>
  )
}

export function SkipForwardIcon({ size = 16, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M5 5.5l9 6.5-9 6.5V5.5z" fill="currentColor" stroke="none" />
      <path d="M18 5.5v13" />
    </svg>
  )
}

export function TvIcon({ size = 17, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <rect x="3" y="6.5" width="18" height="12.5" rx="2.5" />
      <path d="M9 3.5l3 3 3-3M9 21h6" />
    </svg>
  )
}

export function SubtitlesIcon({ size = 15, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <rect x="3" y="5" width="18" height="14" rx="3" />
      <path d="M7 12.5h4M14 12.5h3M7 15.5h7" />
    </svg>
  )
}

export function RotateCcwIcon({ size = 15, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M4 10a8 8 0 102.5-5.6L4 7M4 3.5V7h3.5" />
    </svg>
  )
}

export function UsersIcon({ size = 17, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M16 20v-1.8a3.6 3.6 0 00-3.6-3.6H6.6A3.6 3.6 0 003 18.2V20" />
      <circle cx="9.5" cy="8.2" r="3.4" />
      <path d="M21 20v-1.6a3.4 3.4 0 00-2.6-3.3M15.8 5a3.3 3.3 0 010 6.4" />
    </svg>
  )
}

export function GaugeIcon({ size = 15, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="m12 14 4-4" />
      <path d="M3.34 19a10 10 0 1 1 17.32 0" />
    </svg>
  )
}

export function MessageIcon({ size = 17, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M20 12.5a7.5 7.5 0 01-11.1 6.6L4 20l1-4.3A7.5 7.5 0 1120 12.5z" />
      <path d="M9 11.5h.01M12.5 11.5h.01M16 11.5h.01" />
    </svg>
  )
}

export function StopIcon({ size = 14, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <rect x="7" y="7" width="10" height="10" rx="2" fill="currentColor" stroke="none" />
    </svg>
  )
}

export function ExternalLinkIcon({ size = 14, ...props }: IconProps) {
  return (
    <svg {...baseProps(size, props)}>
      <path d="M14 4h6v6M20 4l-8.5 8.5M18 14v4.5a1.5 1.5 0 01-1.5 1.5h-11A1.5 1.5 0 014 18.5v-11A1.5 1.5 0 015.5 6H10" />
    </svg>
  )
}
