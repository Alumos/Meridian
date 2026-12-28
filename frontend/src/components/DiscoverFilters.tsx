import { GlassSelect, type GlassSelectOption } from './GlassSelect'

export type DiscoverKind = 'movie' | 'tv' | 'anime'
export type DiscoverSort = 'popular' | 'rating' | 'newest'

export interface DiscoverFilterState {
  kind: DiscoverKind
  genre: string
  region: string
  year: string
  sort: DiscoverSort
}

export const ANY = 'all'

export const DEFAULT_DISCOVER_FILTER: DiscoverFilterState = {
  kind: 'movie',
  genre: ANY,
  region: ANY,
  year: ANY,
  sort: 'popular',
}

const MOVIE_GENRES: [number, string][] = [
  [28, '动作'],
  [12, '冒险'],
  [16, '动画'],
  [35, '喜剧'],
  [80, '犯罪'],
  [99, '纪录'],
  [18, '剧情'],
  [10751, '家庭'],
  [14, '奇幻'],
  [36, '历史'],
  [27, '恐怖'],
  [10402, '音乐'],
  [9648, '悬疑'],
  [10749, '爱情'],
  [878, '科幻'],
  [53, '惊悚'],
  [10752, '战争'],
  [37, '西部'],
]

const TV_GENRES: [number, string][] = [
  [10759, '动作冒险'],
  [16, '动画'],
  [35, '喜剧'],
  [80, '犯罪'],
  [99, '纪录'],
  [18, '剧情'],
  [10751, '家庭'],
  [10762, '儿童'],
  [9648, '悬疑'],
  [10764, '真人秀'],
  [10765, '科幻奇幻'],
  [10768, '战争政治'],
  [37, '西部'],
]

const GENRE_NAMES = new Map([...MOVIE_GENRES, ...TV_GENRES, [10767, '脱口秀']] as [number, string][])

export function genreName(id: number) {
  return GENRE_NAMES.get(id)
}

const REGIONS: [string, string][] = [
  ['CN', '中国大陆'],
  ['HK', '中国香港'],
  ['TW', '中国台湾'],
  ['JP', '日本'],
  ['KR', '韩国'],
  ['US', '美国'],
  ['GB', '英国'],
  ['FR', '法国'],
  ['DE', '德国'],
  ['ES', '西班牙'],
  ['IN', '印度'],
  ['TH', '泰国'],
]

const KIND_OPTIONS: GlassSelectOption[] = [
  { value: 'movie', label: '电影' },
  { value: 'tv', label: '剧集' },
  { value: 'anime', label: '动画' },
]

const SORT_OPTIONS: GlassSelectOption[] = [
  { value: 'popular', label: '热度' },
  { value: 'rating', label: '评分' },
  { value: 'newest', label: '最新' },
]

export const YEAR_OPTIONS: GlassSelectOption[] = [
  { value: ANY, label: '全部年份' },
  ...Array.from({ length: new Date().getFullYear() - 1959 }, (_, i) => {
    const y = String(new Date().getFullYear() - i)
    return { value: y, label: `${y} 年` }
  }),
]

function genreOptions(kind: DiscoverKind): GlassSelectOption[] {
  const list = kind === 'movie' ? MOVIE_GENRES : TV_GENRES.filter(([id]) => kind !== 'anime' || id !== 16)
  return [{ value: ANY, label: '全部题材' }, ...list.map(([id, label]) => ({ value: String(id), label }))]
}

const REGION_OPTIONS: GlassSelectOption[] = [
  { value: ANY, label: '全部地区' },
  ...REGIONS.map(([value, label]) => ({ value, label })),
]

/** Query parameters for `GET /api/v1/discover/charts?chart=discover`. */
export function discoverFilterParams(f: DiscoverFilterState) {
  return {
    kind: f.kind,
    sort: f.sort,
    genre: f.genre === ANY ? undefined : f.genre,
    region: f.region === ANY ? undefined : f.region,
    year: f.year === ANY ? undefined : f.year,
  }
}

export function DiscoverFilterBar({
  value,
  onChange,
}: {
  value: DiscoverFilterState
  onChange: (next: DiscoverFilterState) => void
}) {
  const set = (patch: Partial<DiscoverFilterState>) => onChange({ ...value, ...patch })
  return (
    <div className="flex flex-wrap items-center gap-2">
      <div className="w-24">
        <GlassSelect
          size="sm"
          ariaLabel="类型"
          value={value.kind}
          options={KIND_OPTIONS}
          onChange={(v) => set({ kind: v as DiscoverKind, genre: ANY })}
        />
      </div>
      <div className="w-32">
        <GlassSelect
          size="sm"
          ariaLabel="题材"
          value={value.genre}
          options={genreOptions(value.kind)}
          onChange={(v) => set({ genre: v })}
        />
      </div>
      <div className="w-32">
        <GlassSelect
          size="sm"
          ariaLabel="地区"
          value={value.region}
          options={REGION_OPTIONS}
          onChange={(v) => set({ region: v })}
        />
      </div>
      <div className="w-32">
        <GlassSelect
          size="sm"
          ariaLabel="年份"
          value={value.year}
          options={YEAR_OPTIONS}
          onChange={(v) => set({ year: v })}
        />
      </div>
      <div className="w-24">
        <GlassSelect
          size="sm"
          ariaLabel="排序"
          value={value.sort}
          options={SORT_OPTIONS}
          onChange={(v) => set({ sort: v as DiscoverSort })}
        />
      </div>
    </div>
  )
}
