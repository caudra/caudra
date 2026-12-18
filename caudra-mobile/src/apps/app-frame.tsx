import { useEffect, useLayoutEffect, useReducer, useRef, useState } from "react"
import { ActivityIndicator, AppState, Modal, Text, View } from "react-native"
import { useSafeAreaInsets } from "react-native-safe-area-context"
import { useStore } from "zustand"

import { RevisionChanged, type AppSummary, type AppTool, type ConfirmRequest } from "@/apps/api"
import { frameCalls, runTool } from "@/apps/frame-calls"
import { changed, theme, type ParentMessage } from "@/apps/protocol"
import { useApp } from "@/store"
import { NativeAppFrame, type AppFrameHandle } from "../../modules/app-frame"
import { APP_ICON, LOADING_APP, RETRY } from "~/apps/app-sheet"
import { orderedJson, ReviewCall } from "~/apps/tool-runner"
import { SheetFrame, SheetTitle } from "~/asks/controls"
import { useDark } from "~/dom/use-dark"
import type { ServerConnection } from "~/servers/connection"
import { Button } from "~/ui/button"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"
import { Notice, SCREEN_NOTICE } from "~/ui/notice"

const LOAD_TIMEOUT = 30000
const FAILED = "Couldn’t open this app. Check your connection and try again."
const STALE = "This app has changed. Reload to open the latest version."
const OFFLINE = "Waiting for a connection to the server…"
const TICKET = /^\/apps\/frame\/[\w-]+$/

type Media = ServerConnection["media"]
type Ask = { id: number; request: ConfirmRequest; tool: AppTool; answer: (allow: boolean) => void }

function Frame({ app, media, origin, fail, restart }: { app: AppSummary; media: Media; origin: string; fail: (message: string) => void; restart: () => void }) {
  const api = useApp(state => state.appsApi)
  const change = useApp(state => state.appChanges[app.name])
  const dark = useDark()
  const [ticket, setTicket] = useState<string>()
  const [ready, setReady] = useState(false)
  const [mounted, setMounted] = useState(false)
  const [report, setReport] = useState("")
  const [asks, setAsks] = useState<Ask[]>([])
  const native = useRef<AppFrameHandle>(null)
  const [grant] = useState(media.getState)
  const calls = useRef<ReturnType<typeof frameCalls> | null>(null)
  const { name, revision } = app
  const [tools] = useState(app.tools)
  const ask = asks[0]

  function send(message: ParentMessage) {
    if (media.getState() !== grant || AppState.currentState !== "active") return
    void native.current?.send(JSON.stringify(message)).catch(() => fail(FAILED))
  }

  useLayoutEffect(() => {
    const controller = new AbortController()
    const active = () => !controller.signal.aborted && AppState.currentState === "active" && media.getState() === grant && grant?.origin === origin
    const release = (frame: string) => void api.releaseFrame(name, frame).catch(() => {})
    let minted: string | undefined
    let asked = 0
    const opened = frameCalls({
      tools: new Set(tools.map(tool => tool.name)),
      send,
      mounted: () => setMounted(true),
      failed: setReport,
      run: async (tool, input, signal) => {
        if (!active()) throw new Error(OFFLINE)
        return runTool({ api, app: name, revision, changed: () => fail(STALE), confirm: async request => {
          const selected = tools.find(item => item.name === tool)
          if (!active() || signal.aborted || !selected || request.tool !== tool || orderedJson(request.input) !== orderedJson(input)) return null
          return new Promise(resolve => {
            const entry: Ask = { id: ++asked, request, tool: selected, answer: allow => {
              signal.removeEventListener("abort", cancel)
              setAsks(current => current.filter(other => other !== entry))
              resolve(allow && active() && !signal.aborted ? "once" : null)
            } }
            const cancel = () => entry.answer(false)
            signal.addEventListener("abort", cancel, { once: true })
            setAsks(current => [...current, entry])
          })
        } }, tool, input, signal).catch(() => { throw new Error("Could not run the tool.") })
      },
    })
    calls.current = opened
    function revoke() {
      controller.abort()
      opened.close()
      calls.current = null
      void native.current?.revoke().catch(() => {})
      if (minted) release(minted)
      minted = undefined
    }
    const unsubscribe = media.subscribe(() => {
      revoke()
      restart()
    })
    void api.frameTicket(name, revision, controller.signal).then(result => {
      if (!active() || !TICKET.test(result.url)) {
        release(result.frame)
        if (!controller.signal.aborted) fail(FAILED)
        return
      }
      minted = result.frame
      setTicket(origin + result.url)
    }, error => {
      if (!controller.signal.aborted) fail(error instanceof RevisionChanged ? STALE : FAILED)
    })
    return () => {
      unsubscribe()
      revoke()
    }
  }, [api, name, revision, origin, tools, media, grant, fail, restart])

  useEffect(() => {
    if (mounted) return
    const timer = setTimeout(() => fail(FAILED), LOAD_TIMEOUT)
    return () => clearTimeout(timer)
  }, [mounted, fail])
  useEffect(() => { if (ready) send(theme(dark ? "dark" : "light")) }, [ready, dark])
  useEffect(() => {
    if (ready && change?.revision === revision && change.state_clock !== null) send(changed(change.state_clock))
  }, [ready, change, revision])

  function receive(text: string) {
    if (text === "ready") return setReady(true)
    if (text === "closed") {
      calls.current?.close()
      return fail("The app page closed. Reload to open it again.")
    }
    try {
      calls.current?.hear(JSON.parse(text))
    } catch {
      fail(FAILED)
    }
  }

  return <>
    {report !== "" && <View className="flex-row items-center border-b border-border px-3">
      <Text numberOfLines={3} className="flex-1 text-sm text-destructive">{`${name}: ${report}`}</Text>
      <IconButton label="Dismiss app error" icon={icons.close} onPress={() => setReport("")} />
    </View>}
    {ticket && NativeAppFrame && <NativeAppFrame key={ticket} ref={native} ticket={ticket} style={{ flex: 1 }} onFrameMessage={event => receive(event.nativeEvent.text)} />}
    {!mounted && <View className="absolute inset-0 items-center justify-center bg-background"><ActivityIndicator accessibilityLabel={LOADING_APP} /></View>}
    {ask && <SheetFrame key={ask.id} testID="app-confirm" visible onClose={() => ask.answer(false)} header={<SheetTitle icon={APP_ICON}>{`${name} wants to run ${ask.tool.name}`}</SheetTitle>}>
      <ReviewCall review={{ stage: "review", request: ask.request, input: ask.request.input, round: ask.id }} tool={ask.tool} cancel={() => ask.answer(false)} run={() => ask.answer(true)} />
    </SheetFrame>}
  </>
}

export function AppWindow({ app, media, close, settings }: { app: AppSummary; media: Media; close: () => void; settings: () => void }) {
  const { top, bottom, left, right } = useSafeAreaInsets()
  const access = useStore(media)
  const revision = useApp(state => state.appChanges[app.name]?.revision)
  const refresh = useApp(state => state.refreshApps)
  const [attempt, restart] = useReducer(value => value + 1, 0)
  const [error, fail] = useState<string | null>(null)
  const message = revision !== undefined && revision !== app.revision ? STALE : error
  function reload() {
    fail(null)
    restart()
    void refresh()
  }
  return <Modal visible onRequestClose={close} statusBarTranslucent navigationBarTranslucent>
    <View className="flex-1 bg-background" style={{ paddingTop: top, paddingBottom: bottom, paddingLeft: left, paddingRight: right }}>
      <View className="flex-row items-center gap-1 border-b border-border px-1">
        <IconButton icon={icons.close} label="Close app" onPress={close} />
        <Text numberOfLines={1} className="min-w-0 flex-1 text-base font-semibold text-foreground">{app.name}</Text>
        <IconButton icon={icons.retry} label="Reload app" onPress={reload} />
        <IconButton icon={icons.settings} label="App settings" onPress={settings} />
      </View>
      <View className="flex-1">
        {message || !access ? <Notice className={SCREEN_NOTICE} tone="warning" text={message ?? OFFLINE} action={<Button label={RETRY} onPress={reload} />} /> :
          <Frame key={`${app.revision}:${access.origin}:${attempt}`} app={app} media={media} origin={access.origin} fail={fail} restart={restart} />}
      </View>
    </View>
  </Modal>
}
