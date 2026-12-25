import { Fragment, useLayoutEffect, useRef, useState, type ReactNode } from 'react'
import { ChevronDownIcon } from '../Icons'

// Both renderers build React nodes from text, so nothing the bot or the model writes is
// ever parsed as live HTML.

const SAFE_URL = /^https?:\/\//i
const BORDER = { borderColor: 'var(--mrd-border-subtle)' }
const CODE = 'rounded-md px-1 py-px font-mono text-[12px] wrap-anywhere'
const SUBTLE = { backgroundColor: 'var(--mrd-bg-subtle)' }
const QUOTE = { borderColor: 'var(--mrd-border-strong)', color: 'var(--mrd-text-secondary)' }

function Link({ href, children }: { href: string; children: ReactNode }) {
  return (
    <a href={href} target="_blank" rel="noreferrer" className="underline decoration-dotted underline-offset-2" style={{ color: 'var(--mrd-accent)' }}>
      {children}
    </a>
  )
}

/** A quotation cut to three lines until it is opened; short ones get no button. */
function ExpandableQuote({ children }: { children: ReactNode }) {
  const body = useRef<HTMLDivElement>(null)
  const [open, setOpen] = useState(false)
  const [long, setLong] = useState(false)
  useLayoutEffect(() => {
    const el = body.current
    if (!el || open) return
    const measure = () => setLong(el.scrollHeight > el.clientHeight + 1)
    measure()
    const observer = new ResizeObserver(measure)
    observer.observe(el)
    return () => observer.disconnect()
  }, [open])
  return (
    <div className="my-1.5 flex items-end gap-1 border-l-2 pl-2.5" style={QUOTE}>
      <div ref={body} className={`min-w-0 flex-1 ${open ? '' : 'line-clamp-3'}`}>{children}</div>
      {(long || open) && (
        <button type="button" aria-label={open ? '收起' : '展开'} aria-expanded={open} onClick={() => setOpen((v) => !v)} className="shrink-0 cursor-pointer p-0.5">
          <ChevronDownIcon size={14} className={open ? 'rotate-180' : undefined} />
        </button>
      )}
    </div>
  )
}

const NAMED: Record<string, string> = {
  lt: '<', gt: '>', amp: '&', quot: '"', apos: "'", nbsp: ' ', hellip: '…', mdash: '—', ndash: '–',
  lsquo: '‘', rsquo: '’', ldquo: '“', rdquo: '”',
}

function decodeEntities(text: string): string {
  return text.replace(/&(?:#(\d{1,7})|#x([\da-f]{1,6})|([a-z]+));/gi, (all, dec?: string, hex?: string, name?: string) => {
    if (name) return NAMED[name.toLowerCase()] ?? all
    const code = dec ? Number(dec) : parseInt(hex ?? '', 16)
    return code > 0 && code <= 0x10ffff ? String.fromCodePoint(code) : all
  })
}

type HtmlNode = { tag: string; attrs: Record<string, string>; children: (HtmlNode | string)[] }

const TAG = /<(\/?)([a-z][a-z0-9-]*)((?:\s[^<>]*)?)\/?>/gi
const ATTR = /([a-z-]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'))?/gi
const VOID = new Set(['br', 'hr', 'img', 'input'])

function parseBotHtml(html: string): HtmlNode {
  const root: HtmlNode = { tag: 'root', attrs: {}, children: [] }
  const stack: HtmlNode[] = [root]
  // A message cut at the length limit may end inside a tag.
  const text = html.replace(/<\/?[a-z][^<>]*$/i, '')
  let last = 0
  for (const m of text.matchAll(TAG)) {
    const top = stack[stack.length - 1]
    if (m.index > last) top.children.push(decodeEntities(text.slice(last, m.index)))
    last = m.index + m[0].length
    const tag = m[2].toLowerCase()
    if (m[1]) {
      const at = stack.map((n) => n.tag).lastIndexOf(tag)
      if (at > 0) stack.length = at
      continue
    }
    const attrs: Record<string, string> = {}
    for (const a of m[3].matchAll(ATTR)) attrs[a[1].toLowerCase()] = decodeEntities(a[2] ?? a[3] ?? '')
    const node: HtmlNode = { tag, attrs, children: [] }
    top.children.push(node)
    if (!VOID.has(tag)) stack.push(node)
  }
  if (last < text.length) stack[stack.length - 1].children.push(decodeEntities(text.slice(last)))
  return root
}

function elements(node: HtmlNode, ...tags: string[]): HtmlNode[] {
  return node.children.filter((c): c is HtmlNode => typeof c !== 'string' && tags.includes(c.tag))
}

const span = (value?: string) => Math.min(Math.max(Number(value) || 1, 1), 20)

function textAlign(value?: string) {
  return value === 'left' || value === 'center' || value === 'right' ? value : undefined
}

function renderTable(node: HtmlNode, key: number): ReactNode {
  const rows = [node, ...elements(node, 'thead', 'tbody', 'tfoot')].flatMap((n) => elements(n, 'tr'))
  const [caption] = elements(node, 'caption')
  const striped = 'striped' in node.attrs
  return (
    <div key={key} className="my-2 max-w-full overflow-x-auto rounded-lg border" style={BORDER}>
      <table className="w-full border-collapse text-[12.5px] leading-snug">
        {caption && <caption className="caption-bottom p-1.5 text-[11.5px]">{caption.children.map(renderHtmlNode)}</caption>}
        <tbody>
          {rows.map((row, r) => (
            <tr key={r} className="[&:not(:last-child)>*]:border-b" style={striped && r % 2 ? SUBTLE : undefined}>
              {elements(row, 'th', 'td').map((cell, c) => {
                const head = cell.tag === 'th'
                const Cell = head ? 'th' : 'td'
                return (
                  <Cell
                    key={c}
                    colSpan={span(cell.attrs.colspan)}
                    rowSpan={span(cell.attrs.rowspan)}
                    className={`px-2.5 py-1.5 not-last:border-r ${head ? 'whitespace-nowrap font-medium' : 'wrap-anywhere'}`}
                    style={{
                      ...BORDER,
                      ...(head ? { ...SUBTLE, color: 'var(--mrd-text-secondary)' } : null),
                      textAlign: textAlign(cell.attrs.align) ?? (head ? 'center' : 'left'),
                    }}
                  >
                    {cell.children.map(renderHtmlNode)}
                  </Cell>
                )
              })}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  )
}

function renderHtmlNode(node: HtmlNode | string, key: number): ReactNode {
  if (typeof node === 'string') return <Fragment key={key}>{node}</Fragment>
  if (node.tag === 'table') return renderTable(node, key)
  return renderTag(node, node.children.map(renderHtmlNode), key)
}

function renderTag(node: HtmlNode, kids: ReactNode[], key: number): ReactNode {
  switch (node.tag) {
    case 'b':
    case 'strong':
      return <strong key={key} className="font-semibold">{kids}</strong>
    case 'i':
    case 'em':
    case 'cite':
      return <em key={key} style={{ color: 'var(--mrd-text-secondary)' }}>{kids}</em>
    case 'u':
    case 'ins':
      return <u key={key}>{kids}</u>
    case 's':
    case 'strike':
    case 'del':
      return <s key={key}>{kids}</s>
    case 'sub':
      return <sub key={key}>{kids}</sub>
    case 'sup':
      return <sup key={key}>{kids}</sup>
    case 'mark':
      return <mark key={key} className="rounded-sm px-0.5" style={{ backgroundColor: 'var(--mrd-accent-soft)', color: 'inherit' }}>{kids}</mark>
    case 'pre':
      return <pre key={key} className="my-1.5 overflow-x-auto rounded-xl p-3 font-mono text-[12px] leading-relaxed" style={SUBTLE}>{kids}</pre>
    case 'code':
      return <code key={key} className={CODE} style={SUBTLE}>{kids}</code>
    case 'a':
      return SAFE_URL.test(node.attrs.href ?? '') ? <Link key={key} href={node.attrs.href}>{kids}</Link> : <Fragment key={key}>{kids}</Fragment>
    case 'h1':
    case 'h2':
    case 'h3':
      return <p key={key} className="text-[15px] font-semibold leading-snug">{kids}</p>
    case 'h4':
    case 'h5':
    case 'h6':
      return <p key={key} className="font-semibold">{kids}</p>
    case 'p':
    case 'figure':
      return <div key={key} className="my-1">{kids}</div>
    case 'figcaption':
    case 'footer':
      return <div key={key} className="mt-1.5 text-[11.5px]" style={{ color: 'var(--mrd-text-tertiary)' }}>{kids}</div>
    case 'br':
      return <br key={key} />
    case 'hr':
      return <hr key={key} className="my-2" style={BORDER} />
    case 'img':
      return SAFE_URL.test(node.attrs.src ?? '') ? (
        <img key={key} src={node.attrs.src} alt={node.attrs.alt ?? ''} loading="lazy" referrerPolicy="no-referrer" className="my-1.5 max-h-80 max-w-full rounded-xl" />
      ) : null
    case 'ul':
    case 'ol': {
      const List = node.tag
      return (
        <List key={key} className={`my-1 space-y-0.5 pl-5 ${List === 'ol' ? 'list-decimal' : 'list-disc'}`} start={List === 'ol' && node.attrs.start ? Number(node.attrs.start) || 1 : undefined}>
          {elements(node, 'li').map((li, n) => <li key={n}>{li.children.map(renderHtmlNode)}</li>)}
        </List>
      )
    }
    case 'input':
      return node.attrs.type === 'checkbox' ? <input key={key} type="checkbox" checked={'checked' in node.attrs} readOnly tabIndex={-1} className="mr-1.5 align-middle" /> : null
    case 'details': {
      const [summary] = elements(node, 'summary')
      return (
        <details key={key} className="my-1.5" open={'open' in node.attrs || undefined}>
          <summary className="cursor-pointer font-medium">{summary ? summary.children.map(renderHtmlNode) : '详情'}</summary>
          <div className="mt-1">{node.children.filter((c) => c !== summary).map(renderHtmlNode)}</div>
        </details>
      )
    }
    case 'blockquote':
      return 'expandable' in node.attrs ? (
        <ExpandableQuote key={key}>{kids}</ExpandableQuote>
      ) : (
        <div key={key} className="my-1 border-l-2 pl-2.5" style={QUOTE}>{kids}</div>
      )
    default:
      return <Fragment key={key}>{kids}</Fragment>
  }
}

/** The HTML the bot writes: Telegram's message tags and its rich messages (headings, tables,
 *  lists, quotes …). Tags it does not know are dropped and their text is kept. */
export function BotHtml({ html }: { html: string }) {
  return <div className="whitespace-pre-wrap wrap-anywhere">{parseBotHtml(html).children.map(renderHtmlNode)}</div>
}

const INLINE = new RegExp(
  [
    /\\([\\`*_{}[\]()#+\-.!|~>])/, // 1: escaped character
    /`([^`\n]+)`/, // 2: code
    /!?\[([^\]\n]*)\]\((https?:\/\/[^)\s]+)(?:\s+"[^"\n]*")?\)/, // 3, 4: link or image
    /\*\*(?=\S)(.+?)\*\*/, // 5: bold
    /__(?=\S)(.+?)__/, // 6: bold
    /~~(?=\S)(.+?)~~/, // 7: strikethrough
    /\*([^\s*][^*\n]*)\*/, // 8: italic
    /_([^\s_][^_\n]*)_/, // 9: italic
    { source: String.raw`<(b|strong|i|em|u|s|del|code|kbd|sub|sup|mark)>(.+?)<\/\10>` }, // 10, 11: inline tag
    /(<br\s*\/?>)/, // 12: line break
    /(https?:\/\/[^\s<>()[\]"'`，。；：！？、（）【】《》“”]+)/, // 13: bare address
  ]
    .map((r) => r.source)
    .join('|'),
  'gi',
)

const WORD = /[A-Za-z0-9_]/

function inline(text: string): ReactNode[] {
  const out: ReactNode[] = []
  let last = 0
  const re = new RegExp(INLINE)
  for (let m = re.exec(text); m; m = re.exec(text)) {
    const end = m.index + m[0].length
    // `snake_case_name` and `2*3*4` are not emphasis.
    if ((m[6] ?? m[8] ?? m[9]) && (WORD.test(text[m.index - 1] ?? '') || WORD.test(text[end] ?? ''))) {
      re.lastIndex = m.index + 1
      continue
    }
    if (m.index > last) out.push(text.slice(last, m.index))
    const k = out.length
    if (m[1]) out.push(m[1])
    else if (m[2]) out.push(<code key={k} className={CODE} style={SUBTLE}>{m[2]}</code>)
    else if (m[4]) out.push(<Link key={k} href={m[4]}>{m[3] ? inline(m[3]) : m[4]}</Link>)
    else if (m[5] ?? m[6]) out.push(<strong key={k} className="font-semibold">{inline(m[5] ?? m[6])}</strong>)
    else if (m[7]) out.push(<s key={k}>{inline(m[7])}</s>)
    else if (m[8] ?? m[9]) out.push(<em key={k}>{inline(m[8] ?? m[9])}</em>)
    else if (m[10]) {
      const tag = m[10].toLowerCase()
      out.push(renderTag({ tag: tag === 'kbd' ? 'code' : tag, attrs: {}, children: [] }, inline(m[11]), k))
    } else if (m[12]) out.push(<br key={k} />)
    else if (m[13]) {
      const url = m[13].replace(/[.,;:!?*_~]+$/, '')
      out.push(<Link key={k} href={url}>{url}</Link>)
      last = re.lastIndex = m.index + url.length
      continue
    }
    last = end
  }
  if (last < text.length) out.push(text.slice(last))
  return out
}

/** Cells of a table row; `\|` is a literal bar. */
function cells(row: string): string[] {
  const out = ['']
  const text = row.trim().replace(/^\|/, '')
  for (let i = 0; i < text.length; i++) {
    if (text[i] === '\\' && text[i + 1] === '|') {
      out[out.length - 1] += '|'
      i++
    } else if (text[i] === '|') out.push('')
    else out[out.length - 1] += text[i]
  }
  if (out.length > 1 && !out[out.length - 1].trim()) out.pop()
  return out.map((c) => c.trim())
}

const FENCE = /^\s*(```+|~~~+)/
const HEADING = /^\s{0,3}(#{1,6})\s+(.*?)\s*#*$/
const RULE = /^\s{0,3}([-*_])(\s*\1){2,}\s*$/
const ITEM = /^(\s*)([-*+]|\d{1,9}[.)])\s+(.*)$/
const QUOTED = /^\s{0,3}>\s?/
const DIVIDER = /^\s*\|?\s*:?-+:?\s*(\|\s*:?-+:?\s*)*\|?\s*$/
const TASK = /^\[([ xX])\]\s+/

const isTable = (lines: string[], i: number) =>
  lines[i].includes('|') && i + 1 < lines.length && lines[i + 1].includes('-') && lines[i + 1].includes('|') && DIVIDER.test(lines[i + 1])

const startsBlock = (lines: string[], i: number) =>
  [FENCE, HEADING, RULE, ITEM, QUOTED].some((r) => r.test(lines[i])) || isTable(lines, i)

const indentOf = (line: string) => line.length - line.trimStart().length

function parseBlocks(lines: string[]): ReactNode[] {
  const blocks: ReactNode[] = []
  let i = 0
  while (i < lines.length) {
    const line = lines[i]
    const key = blocks.length
    if (!line.trim()) {
      i++
      continue
    }
    const fence = FENCE.exec(line)
    if (fence) {
      const body: string[] = []
      const indent = indentOf(line)
      i++
      while (i < lines.length && !lines[i].trim().startsWith(fence[1])) {
        body.push(lines[i].slice(Math.min(indent, indentOf(lines[i]))))
        i++
      }
      i++
      blocks.push(
        <pre key={key} className="overflow-x-auto rounded-xl p-3 font-mono text-[12px] leading-relaxed" style={SUBTLE}>
          <code>{body.join('\n')}</code>
        </pre>,
      )
      continue
    }
    const heading = HEADING.exec(line)
    if (heading) {
      blocks.push(
        <p key={key} className={heading[1].length <= 2 ? 'text-[15px] font-semibold' : 'font-semibold'}>
          {inline(heading[2])}
        </p>,
      )
      i++
      continue
    }
    if (RULE.test(line)) {
      blocks.push(<hr key={key} style={BORDER} />)
      i++
      continue
    }
    if (isTable(lines, i)) {
      const head = cells(line)
      const align = cells(lines[i + 1]).map((c) => (c.endsWith(':') ? (c.startsWith(':') ? 'center' : 'right') : 'left') as 'left' | 'center' | 'right')
      i += 2
      const rows: string[][] = []
      while (i < lines.length && lines[i].trim() && lines[i].includes('|')) rows.push(cells(lines[i++]))
      blocks.push(
        <div key={key} className="max-w-full overflow-x-auto rounded-lg border" style={BORDER}>
          <table className="w-full border-collapse text-[12.5px] leading-snug">
            <thead>
              <tr style={SUBTLE}>
                {head.map((h, n) => <th key={n} className="px-2.5 py-1.5 font-semibold not-last:border-r" style={{ ...BORDER, textAlign: align[n] }}>{inline(h)}</th>)}
              </tr>
            </thead>
            <tbody>
              {rows.map((r, rn) => (
                <tr key={rn}>
                  {head.map((_, cn) => <td key={cn} className="border-t px-2.5 py-1.5 align-top wrap-anywhere not-last:border-r" style={{ ...BORDER, textAlign: align[cn] }}>{inline(r[cn] ?? '')}</td>)}
                </tr>
              ))}
            </tbody>
          </table>
        </div>,
      )
      continue
    }
    const first = ITEM.exec(line)
    if (first) {
      const base = first[1].length
      const ordered = /\d/.test(first[2])
      const items: { text: string; rest: string[] }[] = []
      while (i < lines.length) {
        const item = ITEM.exec(lines[i])
        if (item && item[1].length <= base + 1 && !RULE.test(lines[i])) {
          if (/\d/.test(item[2]) !== ordered) break
          items.push({ text: item[3], rest: [] })
          i++
          continue
        }
        // Anything indented further belongs to the item, also after a blank line.
        const next = lines[i].trim() ? i : i + 1
        if (next >= lines.length || !lines[next].trim()) break
        const again = ITEM.exec(lines[next])
        if (next > i && again && again[1].length <= base + 1 && /\d/.test(again[2]) === ordered) {
          i = next
          continue
        }
        if (indentOf(lines[next]) <= base + 1) break
        const current = items[items.length - 1]
        if (next > i) current.rest.push('')
        current.rest.push(lines[next].slice(Math.min(indentOf(lines[next]), base + (ordered ? 3 : 2))))
        i = next + 1
      }
      const List = ordered ? 'ol' : 'ul'
      blocks.push(
        <List key={key} start={ordered ? parseInt(first[2], 10) : undefined} className={`${ordered ? 'list-decimal' : 'list-disc'} space-y-0.5 pl-5`}>
          {items.map((it, n) => {
            const task = TASK.exec(it.text)
            return (
              <li key={n} className={task ? '-ml-5 list-none' : undefined}>
                {task && <input type="checkbox" checked={task[1] !== ' '} readOnly tabIndex={-1} className="mr-1.5 align-middle" />}
                {inline(task ? it.text.slice(task[0].length) : it.text)}
                {it.rest.length > 0 && <div className="mt-0.5 space-y-1">{parseBlocks(it.rest)}</div>}
              </li>
            )
          })}
        </List>,
      )
      continue
    }
    if (QUOTED.test(line)) {
      const quote: string[] = []
      while (i < lines.length && QUOTED.test(lines[i])) quote.push(lines[i++].replace(QUOTED, ''))
      blocks.push(
        <blockquote key={key} className="space-y-1 border-l-2 pl-3" style={QUOTE}>
          {parseBlocks(quote)}
        </blockquote>,
      )
      continue
    }
    const para = [lines[i++]]
    while (i < lines.length && lines[i].trim() && !startsBlock(lines, i)) para.push(lines[i++])
    blocks.push(
      <p key={key} className="wrap-anywhere">
        {para.map((p, n) => <Fragment key={n}>{n > 0 && <br />}{inline(p.trim())}</Fragment>)}
      </p>,
    )
  }
  return blocks
}

/** The model's Markdown: headings, nested and task lists, quotes, tables, rules and code. */
export function Markdown({ text }: { text: string }) {
  return <div className="space-y-2">{parseBlocks(text.replace(/\r\n/g, '\n').replace(/\t/g, '    ').split('\n'))}</div>
}
