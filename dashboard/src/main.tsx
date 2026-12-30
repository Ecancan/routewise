import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import './index.css'
import App from './App.tsx'
import { Toaster } from '@/components/ui/sonner'
import { TooltipProvider } from '@/components/ui/tooltip'
import { ConfigProvider } from '@/state/config'
import { SessionProvider } from '@/state/session'

document.documentElement.classList.add('dark')

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <SessionProvider>
      <TooltipProvider delayDuration={300}>
        <ConfigProvider>
          <App />
        </ConfigProvider>
        <Toaster position="bottom-right" />
      </TooltipProvider>
    </SessionProvider>
  </StrictMode>,
)
