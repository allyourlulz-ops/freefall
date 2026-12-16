import { StrictMode, useEffect, useRef, useState } from 'react'
import { createRoot } from 'react-dom/client'

import { GlassButton } from './components/liquid-glass/glass-button'
import { GlassInput } from './components/liquid-glass/glass-input'
import { GlassStyles } from './components/liquid-glass/glass-layer'
import { drag, Droplet, GlassPill, QuietButton, Scene, Stage, type Tone } from './glass'

type Status = { phase: string; line: string; summary: string }
type Received = { status?: Status; firstRun?: string }

declare global {
  interface Window {
    ipc?: { postMessage: (message: string) => void }
    freefall?: { receive: (message: Received) => void }
  }
}

const params = new URLSearchParams(window.location.search)
const kind = params.get('kind') ?? 'ask'
const tone: Tone = params.get('theme') === 'light' ? 'light' : 'dark'
document.documentElement.classList.toggle('dark', tone === 'dark')

function post(message: Record<string, unknown>) {
  window.ipc?.postMessage(JSON.stringify(message))
}

// The first state from the host (the first-run text or the current status):
// the page asks for it before React renders, so the first paint has it while
// the glass engine is still taking its moment to draw its first frame.
const received: Received = {}
const listeners = new Set<(message: Received) => void>()
let started = false

function start() {
  if (started) return
  started = true
  createRoot(document.getElementById('root') as HTMLElement).render(
    <StrictMode>
      <App initial={received} />
    </StrictMode>,
  )
}

/** Register the host's channel, ask for the page's state, render the page. */
export function mount() {
  window.freefall = {
    receive: (message) => {
      if (message.status) received.status = message.status
      if (message.firstRun !== undefined) received.firstRun = message.firstRun
      for (const listener of listeners) listener(message)
      start()
    },
  }
  post({ type: 'ready' })
  // Never leave the window empty if the host's answer is late.
  window.setTimeout(start, 1000)
}

/** The dot of the status pill: amber while starting or running, green when done. */
function phaseColor(phase: string) {
  const dark = tone === 'dark'
  switch (phase) {
    case 'ready':
      return dark ? '#34D399' : '#16A36A'
    case 'stopped':
      return dark ? '#97A0B4' : '#6C7385'
    case 'error':
      return dark ? '#FF5577' : '#E3365A'
    default:
      return dark ? '#FFBB2E' : '#E09600'
  }
}

/** A plain panel (the kit's layout: glass is for the controls, plain panels hold them). */
const PANEL =
  'rounded-2xl border border-black/10 bg-white/60 backdrop-blur-md dark:border-white/10 dark:bg-white/5'

function StatusPill({ status }: { status?: Status }) {
  return (
    <GlassPill className="h-[30px] gap-2 px-3.5 text-[12.5px] font-medium">
      <span className="size-2 shrink-0 rounded-full" style={{ background: phaseColor(status?.phase ?? 'starting') }} />
      <span className="max-w-[440px] truncate">{status?.line || 'Starting'}</span>
    </GlassPill>
  )
}

function Header({ status }: { status?: Status }) {
  return (
    <header className="flex h-[84px] shrink-0 items-center justify-between px-10" {...drag(post)}>
      <div className="flex items-center gap-2.5">
        <Droplet size={34} />
        <span className="text-[21px] leading-none font-semibold text-(--ink)">Freefall</span>
      </div>
      <StatusPill status={status} />
    </header>
  )
}

function Summary({ status, className = '' }: { status?: Status; className?: string }) {
  return (
    <div className={`${PANEL} min-h-0 overflow-y-auto px-6 py-6 ${className}`}>
      <pre className="font-sans text-[13px] leading-5 whitespace-pre-wrap text-(--ink)">
        {status?.summary || 'Starting…'}
      </pre>
    </div>
  )
}

function Onboarding({ firstRun }: { firstRun: string }) {
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if ((event.target as HTMLElement | null)?.closest('button')) return
      if (event.key === 'Escape') post({ type: 'quit' })
      else if (event.key === 'Enter') post({ type: 'continue' })
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [])
  // Centre of each provider pill (logical px of the 800×760 window).
  const providers: [string, number, number][] = [
    ['Local', 400, 34],
    ['OpenRouter', 168, 82],
    ['Anthropic', 560, 76],
    ['OpenAI', 280, 142],
    ['Gemini', 600, 142],
  ]
  return (
    <Stage height={760}>
      <Scene tone={tone} />
      <GlassStyles />
      <div className="relative z-10 h-full w-full">
        <div className="absolute top-0 left-0 h-[210px] w-[800px]" {...drag(post)}>
          <Droplet size={60} className="absolute top-[108px] left-[370px]" />
          {providers.map(([name, cx, cy]) => (
            <GlassPill
              key={name}
              style={{ left: cx, top: cy }}
              className="absolute h-8 -translate-x-1/2 -translate-y-1/2 px-4 text-[13px]"
            >
              {name}
            </GlassPill>
          ))}
        </div>
        <Droplet size={24} className="absolute top-[234px] left-[40px]" />
        <span className="absolute top-[232px] left-[76px] text-[20px] leading-[28px] font-semibold text-(--ink)">
          Freefall
        </span>
        <GlassPill className="absolute top-[233px] right-[40px] h-[26px] px-3.5 text-[12px] font-medium">
          First run
        </GlassPill>
        <h1 className="absolute top-[280px] left-[40px] w-[720px] text-[30px] leading-[42px] font-semibold text-(--ink)">
          What Freefall shares
        </h1>
        <p className="absolute top-[326px] left-[40px] w-[720px] text-[15px] leading-6 text-(--ink-2)">
          Nothing leaves your PC until you choose.
        </p>
        <div
          className={`${PANEL} absolute top-[364px] left-[40px] h-[312px] w-[720px] min-h-0 overflow-y-auto px-6 py-6`}
        >
          <pre className="font-sans text-[13px] leading-5 whitespace-pre-wrap text-(--ink)">{firstRun}</pre>
        </div>
        <div className="absolute top-[688px] left-[40px] flex h-12 w-[720px] items-center">
          <QuietButton className="w-[88px] px-0" onClick={() => post({ type: 'quit' })}>
            Quit
          </QuietButton>
          <span className="ml-6 w-[320px] text-[12px] leading-4 text-(--ink-3)">Esc quits · Enter continues</span>
          <div className="ml-auto flex items-center gap-2">
            <GlassButton size="lg" className="w-[128px]" onClick={() => post({ type: 'continue' })}>
              Continue
            </GlassButton>
            <GlassButton
              size="lg"
              material="tinted"
              className="w-[156px] bg-[#FF6233] text-white"
              onClick={() => post({ type: 'demo' })}
            >
              Try Demo
            </GlassButton>
          </div>
        </div>
      </div>
    </Stage>
  )
}

function Ask({ status }: { status?: Status }) {
  const [text, setText] = useState('')
  const typed = useRef('')
  typed.current = text
  const submit = () => {
    const value = typed.current.trim()
    if (!value) return
    post({ type: 'ask', text: value })
    setText('')
    requestAnimationFrame(() => document.querySelector<HTMLInputElement>('input')?.focus())
  }
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        post({ type: 'close' })
        return
      }
      if (event.key === 'Enter' && !(event.target as HTMLElement | null)?.closest('button')) {
        event.preventDefault()
        submit()
      }
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [])
  useEffect(() => {
    document.querySelector<HTMLInputElement>('input')?.focus()
  }, [])
  return (
    <Stage height={620}>
      <Scene tone={tone} />
      <GlassStyles />
      <div className="relative z-10 flex h-full w-full flex-col">
        <Header status={status} />
        <div className="mt-3 flex shrink-0 items-center gap-2 px-10">
          <GlassInput
            size="lg"
            value={text}
            onValueChange={(next) => setText(next)}
            placeholder="Ask Freefall to do something…"
            aria-label="Ask Freefall"
            autoComplete="off"
            spellCheck={false}
            className="w-full min-w-0 flex-1"
            start={
              <>
                <Droplet size={20} />
                <span className="text-[11px] font-semibold tracking-[0.06em]">NOW</span>
              </>
            }
          />
          <GlassButton
            size="lg"
            material="tinted"
            className="w-[112px] bg-[#FF6233] text-white"
            onClick={submit}
          >
            Ask
          </GlassButton>
        </div>
        <Summary status={status} className="mx-10 mt-4 flex-1" />
        <footer className="flex h-[72px] shrink-0 items-center justify-between px-10 pb-8">
          <span className="text-[12px] leading-4 text-(--ink-3)">Esc closes · Enter asks</span>
          <GlassButton size="md" className="w-[96px]" onClick={() => post({ type: 'close' })}>
            Close
          </GlassButton>
        </footer>
      </div>
    </Stage>
  )
}

function StatusWindow({ status }: { status?: Status }) {
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') post({ type: 'close' })
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [])
  return (
    <Stage height={620}>
      <Scene tone={tone} />
      <GlassStyles />
      <div className="relative z-10 flex h-full w-full flex-col">
        <Header status={status} />
        <Summary status={status} className="mx-10 mt-5 mb-6 flex-1" />
        <footer className="flex h-[72px] shrink-0 items-center justify-between px-10 pb-8">
          <span className="text-[12px] leading-4 text-(--ink-3)">Esc closes</span>
          <GlassButton size="md" className="w-[96px]" onClick={() => post({ type: 'close' })}>
            Close
          </GlassButton>
        </footer>
      </div>
    </Stage>
  )
}

export function App({ initial }: { initial: Received }) {
  const [status, setStatus] = useState<Status | undefined>(initial.status)
  const [firstRun, setFirstRun] = useState(initial.firstRun ?? '')
  useEffect(() => {
    const onMessage = (message: Received) => {
      if (message.status) setStatus(message.status)
      if (message.firstRun !== undefined) setFirstRun(message.firstRun)
    }
    listeners.add(onMessage)
    onMessage(initial)
    return () => {
      listeners.delete(onMessage)
    }
  }, [initial])
  if (kind === 'onboarding') return <Onboarding firstRun={firstRun} />
  if (kind === 'status') return <StatusWindow status={status} />
  return <Ask status={status} />
}
