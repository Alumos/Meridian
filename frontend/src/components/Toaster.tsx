import { Toast } from '@base-ui/react/toast'
import { CheckCircleIcon, InfoIcon, XIcon } from './Icons'

export interface Notice {
  kind: 'ok' | 'err'
  text: string
  /** Optional shortcut to where the result can be seen. */
  action?: { label: string; onClick: () => void }
}

const manager = Toast.createToastManager()

/** Reports the result of an action in the corner, from anywhere in the app. */
export function notify({ kind, text, action }: Notice) {
  manager.add({
    type: kind,
    description: text,
    // Failures and shortcuts stay long enough to act on.
    timeout: kind === 'err' || action ? 10_000 : 4_500,
    priority: kind === 'err' ? 'high' : 'low',
    actionProps: action ? { children: action.label, onClick: action.onClick } : undefined,
  })
}

export function Toaster() {
  return (
    <Toast.Provider toastManager={manager} limit={3}>
      <Toast.Portal>
        <Toast.Viewport className="mrd-toasts">
          <ToastList />
        </Toast.Viewport>
      </Toast.Portal>
    </Toast.Provider>
  )
}

function ToastList() {
  const { toasts } = Toast.useToastManager()
  return toasts.map((toast) => (
    <Toast.Root key={toast.id} toast={toast} className="mrd-toast" swipeDirection={['right', 'down']}>
      <Toast.Content className="mrd-toast-content flex items-start gap-2.5 px-4 py-3 text-xs">
        {toast.type === 'err' ? (
          <InfoIcon size={16} className="mt-px shrink-0" style={{ color: 'var(--mrd-danger)' }} />
        ) : (
          <CheckCircleIcon size={16} className="mt-px shrink-0" style={{ color: 'var(--mrd-success)' }} />
        )}
        <div className="min-w-0 flex-1">
          <Toast.Description className="max-h-40 overflow-y-auto whitespace-pre-line leading-relaxed wrap-anywhere" />
          <Toast.Action className="mt-1 cursor-pointer font-medium hover:underline" style={{ color: 'var(--mrd-accent)' }} />
        </div>
        <Toast.Close aria-label="关闭提示" className="cursor-pointer opacity-60 hover:opacity-100">
          <XIcon size={14} />
        </Toast.Close>
      </Toast.Content>
    </Toast.Root>
  ))
}
