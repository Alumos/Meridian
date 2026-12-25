import { useState, type FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { AnimatePresence, motion } from 'motion/react'
import { BrandMark } from '../components/BrandMark'
import { Switch } from '../components/Switch'
import { EyeIcon, EyeOffIcon, ShieldCheckIcon } from '../components/Icons'
import { ThemeMenu } from '../components/ThemeMenu'
import { ApiClientError, fetchSystemHealth, login } from '../lib/api'

export function LoginPage() {
  const navigate = useNavigate()
  const queryClient = useQueryClient()
  const [username, setUsername] = useState('')
  const [password, setPassword] = useState('')
  const [rememberMe, setRememberMe] = useState(true)
  const [showPassword, setShowPassword] = useState(false)
  const [errorMsg, setErrorMsg] = useState<string | null>(null)

  const healthQuery = useQuery({
    queryKey: ['system', 'health'],
    queryFn: fetchSystemHealth,
  })

  const loginMutation = useMutation({
    mutationFn: login,
    onSuccess: async (data) => {
      setErrorMsg(null)
      queryClient.setQueryData(['auth', 'me'], data.user)
      await queryClient.invalidateQueries({ queryKey: ['system', 'overview'] })
      await navigate({ to: data.user.role === 'super_admin' ? '/' : '/cinema' })
    },
    onError: (err) => {
      if (err instanceof ApiClientError) {
        setErrorMsg(err.detail)
      } else {
        setErrorMsg('无法连接 Meridian 服务，请确认后端已启动')
      }
    },
  })

  function handleSubmit(e: FormEvent) {
    e.preventDefault()
    if (!username.trim() || !password) {
      setErrorMsg('请输入用户名与密码')
      return
    }
    setErrorMsg(null)
    loginMutation.mutate({
      username: username.trim(),
      password,
      remember_me: rememberMe,
    })
  }

  return (
    <div className="relative flex min-h-screen flex-col items-center justify-between px-4 py-6 sm:px-6">
      <div className="mrd-ambient-bg" />

      <header className="flex w-full max-w-5xl items-center justify-between">
        <div className="flex items-center gap-2.5">
          <BrandMark />
          <div>
            <p className="text-sm font-semibold tracking-tight">Meridian</p>
            <p className="text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
              私有媒体库中枢
            </p>
          </div>
        </div>
        <ThemeMenu />
      </header>

      <main className="my-auto w-full max-w-md py-10">
        <motion.section
          initial={{ opacity: 0, y: 18, scale: 0.985 }}
          animate={{ opacity: 1, y: 0, scale: 1 }}
          transition={{ type: 'spring', stiffness: 320, damping: 28 }}
          className="mrd-glass rounded-[26px] p-7 sm:p-9"
        >
          <div className="text-center">
            <BrandMark className="mx-auto h-14 w-14 rounded-2xl" />
            <h1 className="mt-4 text-2xl font-semibold tracking-tight">欢迎回到 Meridian</h1>
            <p className="mt-1.5 text-sm" style={{ color: 'var(--mrd-text-secondary)' }}>
              使用管理员或家庭成员账号登录控制台与影院
            </p>
          </div>

          <form onSubmit={handleSubmit} className="mt-7 space-y-4">
            <div>
              <label
                htmlFor="login-username"
                className="mb-1.5 block text-xs font-medium"
                style={{ color: 'var(--mrd-text-secondary)' }}
              >
                用户名
              </label>
              <input
                id="login-username"
                type="text"
                autoComplete="username"
                value={username}
                onChange={(e) => setUsername(e.target.value)}
                placeholder="输入用户名"
                className="mrd-input"
              />
            </div>

            <div>
              <label
                htmlFor="login-password"
                className="mb-1.5 block text-xs font-medium"
                style={{ color: 'var(--mrd-text-secondary)' }}
              >
                密码
              </label>
              <div className="relative">
                <input
                  id="login-password"
                  type={showPassword ? 'text' : 'password'}
                  autoComplete="current-password"
                  value={password}
                  onChange={(e) => setPassword(e.target.value)}
                  placeholder="输入密码"
                  className="mrd-input pr-11"
                />
                <button
                  type="button"
                  onClick={() => setShowPassword(!showPassword)}
                  aria-label={showPassword ? '隐藏密码' : '显示密码'}
                  className="absolute inset-y-0 right-2 flex cursor-pointer items-center px-2 transition-opacity hover:opacity-80"
                  style={{ color: 'var(--mrd-text-tertiary)' }}
                >
                  {showPassword ? <EyeOffIcon size={17} /> : <EyeIcon size={17} />}
                </button>
              </div>
            </div>

            <div className="flex items-center justify-between pt-1">
              <div className="flex items-center gap-2.5">
                <Switch id="remember-me-switch" checked={rememberMe} onChange={setRememberMe} />
                <label
                  htmlFor="remember-me-switch"
                  className="cursor-pointer text-xs font-medium"
                  style={{ color: 'var(--mrd-text-secondary)' }}
                >
                  保持登录状态 30 天
                </label>
              </div>

              <span className="inline-flex items-center gap-1 text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
                <ShieldCheckIcon size={14} />
                Argon2id 保护
              </span>
            </div>

            <AnimatePresence initial={false}>
              {errorMsg && (
                <motion.div
                  initial={{ opacity: 0, height: 0, y: -4 }}
                  animate={{ opacity: 1, height: 'auto', y: 0 }}
                  exit={{ opacity: 0, height: 0, y: -4 }}
                  transition={{ duration: 0.2 }}
                  className="overflow-hidden"
                >
                  <div
                    role="alert"
                    className="rounded-xl px-3.5 py-2.5 text-xs font-medium"
                    style={{
                      backgroundColor: 'var(--mrd-danger-soft)',
                      color: 'var(--mrd-danger)',
                    }}
                  >
                    {errorMsg}
                  </div>
                </motion.div>
              )}
            </AnimatePresence>

            <motion.button
              type="submit"
              whileTap={{ scale: 0.985 }}
              disabled={loginMutation.isPending}
              className="mt-2 flex w-full cursor-pointer items-center justify-center gap-2 rounded-2xl px-4 py-3 text-sm font-semibold text-white transition-opacity disabled:cursor-not-allowed disabled:opacity-60"
              style={{ backgroundColor: 'var(--mrd-accent)' }}
            >
              {loginMutation.isPending ? '正在验证身份…' : '立即登录'}
            </motion.button>
          </form>
        </motion.section>
      </main>

      <footer className="flex items-center gap-2 text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
        <span
          className="inline-block h-2 w-2 rounded-full"
          style={{
            backgroundColor: healthQuery.data?.database_ok ? 'var(--mrd-success)' : 'var(--mrd-warning)',
          }}
        />
        <span>
          {healthQuery.data
            ? `Meridian v${healthQuery.data.version} · PostgreSQL ${healthQuery.data.database_ok ? '已就绪' : '连接异常'}`
            : '正在检测服务运行状态…'}
        </span>
      </footer>
    </div>
  )
}
