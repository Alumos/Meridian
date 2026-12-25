import { Menu } from '@base-ui/react/menu'
import { CheckIcon, MoonIcon, SunIcon } from './Icons'
import { THEME_OPTIONS, useTheme, type ThemePreference } from './ThemeToggle'

const ITEM =
  'flex min-h-8 cursor-pointer items-center justify-between gap-4 rounded-xl px-2.5 py-2 text-xs font-medium outline-none data-[highlighted]:bg-[var(--mrd-bg-subtle)]'

/** Appearance picker folded into one icon. */
export function ThemeMenu({ side = 'bottom' }: { side?: 'top' | 'bottom' }) {
  const { preference, setPreference, resolvedTheme, reducedGlass, setReducedGlass } = useTheme()
  return (
    <Menu.Root>
      <Menu.Trigger
        aria-label="外观主题"
        title="外观主题"
        className="inline-flex h-9 w-9 shrink-0 cursor-pointer items-center justify-center rounded-xl hover:bg-[var(--mrd-bg-subtle)]"
        style={{ color: 'var(--mrd-text-secondary)' }}
      >
        {resolvedTheme === 'light' ? <SunIcon size={16} /> : <MoonIcon size={16} />}
      </Menu.Trigger>
      <Menu.Portal>
        <Menu.Positioner side={side} align="end" sideOffset={8} className="z-[150]">
          <Menu.Popup className="mrd-popup min-w-36 p-1.5">
            <Menu.RadioGroup value={preference} onValueChange={(v) => setPreference(v as ThemePreference)}>
              {THEME_OPTIONS.map((opt) => (
                <Menu.RadioItem
                  key={opt.id}
                  value={opt.id}
                  closeOnClick
                  className={ITEM}
                >
                  {opt.label}
                  <Menu.RadioItemIndicator style={{ color: 'var(--mrd-accent)' }}>
                    <CheckIcon size={14} />
                  </Menu.RadioItemIndicator>
                </Menu.RadioItem>
              ))}
            </Menu.RadioGroup>
            <Menu.Separator className="mx-2.5 my-1 h-px" style={{ backgroundColor: 'var(--mrd-border-subtle)' }} />
            <Menu.CheckboxItem checked={!reducedGlass} onCheckedChange={(on) => setReducedGlass(!on)} className={ITEM}>
              玻璃效果
              <Menu.CheckboxItemIndicator style={{ color: 'var(--mrd-accent)' }}>
                <CheckIcon size={14} />
              </Menu.CheckboxItemIndicator>
            </Menu.CheckboxItem>
          </Menu.Popup>
        </Menu.Positioner>
      </Menu.Portal>
    </Menu.Root>
  )
}
