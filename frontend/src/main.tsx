import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { App } from './App'
import './styles/app.css'

// A picture that fails to load leaves the placeholder behind it, not the browser's broken-image icon.
for (const [event, visibility] of [['error', 'hidden'], ['load', '']] as const) {
  document.addEventListener(
    event,
    ({ target }) => {
      if (target instanceof HTMLImageElement) target.style.visibility = visibility
    },
    true,
  )
}

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App />
  </StrictMode>,
)
