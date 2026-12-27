import { StrictMode, lazy, Suspense } from 'react'
import { createRoot } from 'react-dom/client'
import './index.css'
import App from './App'

// Standalone component demo, kept out of the main panel bundle
const SerfDemo = lazy(() => import('./demo/serf-dashboard-demo'))
const isSerfDemo = window.location.pathname.replace(/\/+$/, '') === '/serf-demo'

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    {isSerfDemo ? (
      <Suspense fallback={null}>
        <SerfDemo />
      </Suspense>
    ) : (
      <App />
    )}
  </StrictMode>,
)

// After an upgrade an open tab still asks for the old page files: load the new version, once.
window.addEventListener('vite:preloadError', (e) => {
  const last = Number(sessionStorage.getItem('reloaded-at') ?? 0)
  if (Date.now() - last < 30_000) return
  e.preventDefault()
  sessionStorage.setItem('reloaded-at', String(Date.now()))
  window.location.reload()
})
