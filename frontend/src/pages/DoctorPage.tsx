import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Button, LinkButton } from '../components/Button'
import { AppShell } from '../components/AppShell'
import { DatabaseCleanup } from '../components/DatabaseCleanup'
import { ArrowRightIcon, CheckIcon, ChevronDownIcon, InfoIcon, RefreshIcon } from '../components/Icons'
import { fetchDoctor, type DoctorCheck, type SessionUserInfo } from '../lib/api'

const STATUS_META: Record<Exclude<DoctorCheck['status'], 'ok'>, { label: string; color: string; soft: string }> = {
  warn: { label: '警告', color: 'var(--mrd-warning)', soft: 'var(--mrd-warning-soft)' },
  error: { label: '错误', color: 'var(--mrd-danger)', soft: 'var(--mrd-danger-soft)' },
}

export function DoctorPage({ user }: { user: SessionUserInfo }) {
  const doctorQuery = useQuery({ queryKey: ['doctor'], queryFn: fetchDoctor, staleTime: 0 })
  const queryClient = useQueryClient()
  const recheck = () => {
    void doctorQuery.refetch()
    void queryClient.invalidateQueries({ queryKey: ['database-cleanup'] })
  }
  const report = doctorQuery.data
  const problems = (report?.checks ?? [])
    .flatMap((c) => (c.status === 'ok' ? [] : [{ ...c, status: c.status }]))
    .sort((a, b) => Number(b.status === 'error') - Number(a.status === 'error'))
  const healthy = (report?.checks ?? []).filter((c) => c.status === 'ok')

  return (
    <AppShell
      user={user}
      title="系统体检"
      subtitle={report ? `检查于 ${new Date(report.checked_at).toLocaleString()}` : undefined}
      headerActions={
        <Button variant="primary" disabled={doctorQuery.isFetching} onClick={recheck}>
          <RefreshIcon size={13} className={doctorQuery.isFetching ? 'animate-spin' : undefined} />
          <span>{doctorQuery.isFetching ? '检查中…' : '重新检查'}</span>
        </Button>
      }
    >
      {!report ? (
        <p className="py-16 text-center text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
          {doctorQuery.isError ? '体检没有完成，请重新检查。' : '正在检查…'}
        </p>
      ) : (
        <div className={`space-y-4 transition-opacity ${doctorQuery.isFetching ? 'opacity-60' : ''}`}>
          {problems.length === 0 ? (
            <section className="mrd-surface flex flex-col items-center rounded-[28px] px-6 py-14 text-center">
              <span
                className="grid h-16 w-16 place-items-center rounded-full"
                style={{ backgroundColor: 'var(--mrd-success-soft)', color: 'var(--mrd-success)' }}
              >
                <CheckIcon size={30} />
              </span>
              <h2 className="mt-4 text-lg font-semibold tracking-tight">一切正常</h2>
            </section>
          ) : (
            <div className="grid gap-4 lg:grid-cols-2">
              {problems.map((c) => {
                const meta = STATUS_META[c.status]
                return (
                  <section key={c.id} className="mrd-surface flex flex-col gap-4 rounded-[24px] p-5">
                    <div className="flex items-start gap-3.5">
                      <span
                        className="grid h-10 w-10 shrink-0 place-items-center rounded-2xl"
                        style={{ backgroundColor: meta.soft, color: meta.color }}
                      >
                        <InfoIcon size={19} />
                      </span>
                      <div className="min-w-0 wrap-anywhere">
                        <h2 className="text-sm font-semibold">
                          {c.title}
                          <span className="ml-2 text-xs font-medium" style={{ color: meta.color }}>
                            {meta.label}
                          </span>
                        </h2>
                        <p className="mt-1 text-sm leading-relaxed">{c.detail}</p>
                        {c.hint && (
                          <p className="mt-1 text-xs leading-relaxed" style={{ color: 'var(--mrd-text-secondary)' }}>
                            {c.hint}
                          </p>
                        )}
                      </div>
                    </div>
                    {c.link && (
                      <LinkButton
                        variant="tonal"
                        className="mt-auto self-end"
                        to={c.link.split('?')[0]}
                        search={Object.fromEntries(new URLSearchParams(c.link.split('?')[1] ?? ''))}
                      >
                        <span>去处理</span>
                        <ArrowRightIcon size={13} />
                      </LinkButton>
                    )}
                  </section>
                )
              })}
            </div>
          )}

          <DatabaseCleanup />

          <details className="mrd-surface group rounded-[24px]" open={problems.length === 0}>
            <summary className="flex cursor-pointer list-none items-center gap-3 px-5 py-4 text-sm font-medium [&::-webkit-details-marker]:hidden">
              <CheckIcon size={16} style={{ color: 'var(--mrd-success)' }} />
              {healthy.length} 项正常
              <ChevronDownIcon size={15} className="ml-auto opacity-60 transition-transform group-open:rotate-180" />
            </summary>
            <dl className="grid gap-x-8 gap-y-3 px-5 pb-5 text-xs sm:grid-cols-2 xl:grid-cols-3">
              {healthy.map((c) => (
                <div key={c.id} className="min-w-0">
                  <dt className="font-medium">{c.title}</dt>
                  <dd className="mt-0.5 truncate" title={c.detail} style={{ color: 'var(--mrd-text-tertiary)' }}>
                    {c.detail}
                  </dd>
                </div>
              ))}
            </dl>
          </details>
        </div>
      )}
    </AppShell>
  )
}
