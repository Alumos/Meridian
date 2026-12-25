import { AppShell } from '../components/AppShell'
import { WorkflowList } from '../components/workflow/WorkflowList'
import type { SessionUserInfo } from '../lib/api'

export function AutomationPage({ user }: { user: SessionUserInfo }) {
  return (
    <AppShell user={user} title="自动化">
      <WorkflowList />
    </AppShell>
  )
}
