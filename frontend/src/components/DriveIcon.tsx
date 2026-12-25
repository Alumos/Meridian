import { useQuery } from '@tanstack/react-query'
import { fetchAccounts, fetchPlugins, isPluginDrive, type StorageAccountSummary } from '../lib/api'
import { CloudIcon } from './Icons'

/** Finds the icon of a drive account: 115 comes with Meridian, other drives bring theirs in the plugin. */
export function useDriveIcon() {
  const accountsQuery = useQuery({ queryKey: ['accounts', 'list'], queryFn: fetchAccounts })
  const accounts = accountsQuery.data ?? []
  const pluginsQuery = useQuery({
    queryKey: ['plugins'],
    queryFn: fetchPlugins,
    enabled: accounts.some(isPluginDrive),
  })
  const iconOf = (account: StorageAccountSummary) => {
    if (!isPluginDrive(account)) return '/brand/115.png'
    const instance = pluginsQuery.data?.instances.find((i) => `plugin:${i.id}` === account.driver_type)
    return typeof instance?.manifest.icon === 'string' ? instance.manifest.icon : null
  }
  return { accounts, iconOf }
}

export function DriveIcon({ src, size, name = '' }: { src: string | null; size: number; name?: string }) {
  return src ? (
    <img src={src} alt={name} width={size} height={size} className="shrink-0 object-contain" />
  ) : (
    <CloudIcon size={size} className="shrink-0" aria-label={name || undefined} />
  )
}
