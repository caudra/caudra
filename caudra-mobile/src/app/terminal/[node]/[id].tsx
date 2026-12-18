import { useEffect, useRef, useState } from "react"
import { Alert, Linking, Text, View } from "react-native"
import { getStringAsync } from "expo-clipboard"
import Constants from "expo-constants"
import { Stack, router, useIsFocused, useLocalSearchParams } from "expo-router"
import { useHeaderHeight } from "expo-router/react-navigation"
import { KeyboardAvoidingView, KeyboardEvents } from "react-native-keyboard-controller"
import { useSafeAreaInsets } from "react-native-safe-area-context"

import { toBase64 } from "@/lib/base64"
import { nodeIdSchema, nodeOf, type NodeId } from "@/lib/node"
import { FULL_SCREEN } from "@/navigation/full-screen"
import { terminalKey, useApp, type TokenStorage } from "@/store"
import { terminalLabel } from "@/terminal/api"
import type { TerminalLink } from "@/terminal/link"
import { PING_SEEN_MS } from "@/terminal/rtt"
import { isWebLink } from "@/terminal/selected-target"
import TerminalDom, { type TerminalHandle } from "~/dom/terminal"
import { useDark } from "~/dom/use-dark"
import { useLastScreen } from "~/navigation/remember-screen"
import { EdgeNavigation } from "~/navigation/edge-navigation"
import type { SwitcherTab } from "~/navigation/switcher"
import { fileHref } from "~/navigation/routes"
import { useCurrentCheck } from "~/navigation/use-current-check"
import { nativeNotifier } from "~/servers/notifier"
import { ServerScreen } from "~/servers/server-screen"
import { binaryBytes } from "~/terminal/bytes"
import { keepTerminalDraft, terminalDraft } from "~/terminal/drafts"
import { OutputBatches, type Schedule } from "~/terminal/output-batch"
import { TerminalProgressBar } from "~/terminal/progress"
import { SwitchTerminalButton, TerminalTitle } from "~/terminal/switcher"
import { CANCEL_LINK, OPEN_LINK, OPEN_LINK_ASK, targetPlace } from "~/terminal/targets"
import { useForeground } from "~/terminal/use-foreground"
import { BELL_NOTICE, useTerminalSignals } from "~/terminal/use-signals"
import { useBackSendsEscape, useKeyTap, useVolumeLatches } from "~/terminal/use-terminal-keys"
import { FullScreenExit, fullScreenPadding, useFullScreen } from "~/ui/full-screen"
import { icons } from "~/ui/icons"
import { KeepAwakeButton, useKeepScreenOn } from "~/ui/keep-awake"
import { HeaderAction } from "~/workbench/header-action"

const TITLE = "Terminal"
const END = "End"
const EXITED = "The shell exited."
const ONLINE = "online"
const FILL = { flex: 1 }
/** Android's keyboard apps send keys to xterm's field, which turns off suggestions and corrections, as they do in
 * Termux: no suggestions or toolbar. The compose field keeps them. */
const DOM_PROPS = { style: FILL, plainFieldsTakeKeys: true, nestedScrollEnabled: false }
const SCREEN_KIND = "terminal"
const LINK_FAILED = "Could not open the link."
const RELEASE_VARIANT = "prod"
/** Test builds let Maestro read the screen's rows. */
const MIRROR_ROWS = Constants.expoConfig?.extra?.appVariant !== RELEASE_VARIANT

const nextFrame: Schedule = (run) => {
  const frame = requestAnimationFrame(run)
  return () => cancelAnimationFrame(frame)
}

/**
 * One server terminal. Its socket lives here on the native side, as the store's link opens it,
 * and only while the screen has focus and the app is in the foreground: each open socket takes one of
 * the relay's connections.
 */
function TerminalScreen({ server, storage, node, id }: { server: string; storage: TokenStorage; node: NodeId; id: number }) {
  const screen = useRef<TerminalHandle>(null)
  const link = useRef<TerminalLink | null>(null)
  const [batches] = useState(() => new OutputBatches(nextFrame, (write, output, marks) => screen.current?.write(write, toBase64(output), marks)))
  const [opened, setOpened] = useState(0)
  const foreground = useForeground()
  const focused = useIsFocused()
  const shown = foreground && focused
  const current = useCurrentCheck(shown)
  const key = terminalKey(id, node)
  const signals = useTerminalSignals(shown, `${server}/${key}`, storage)
  const dark = useDark()
  const insets = useSafeAreaInsets()
  const headerHeight = useHeaderHeight()
  const fullScreen = useFullScreen(SCREEN_KIND)
  const keepAwake = useKeepScreenOn(SCREEN_KIND)
  const linkTerminal = useApp((state) => state.linkTerminal)
  const resizeTerminal = useApp((state) => state.resizeTerminal)
  const closeTerminal = useApp((state) => state.closeTerminal)
  const resolveClickedFile = useApp((state) => state.resolveClickedFile)
  const updateStatus = useApp((state) => state.updateTerminalStatus)
  const fontSize = useApp((state) => state.terminalFontSize)
  const setFontSize = useApp((state) => state.setTerminalFontSize)
  const info = useApp((state) => state.terminals.find((terminal) => terminal.id === id && nodeOf(terminal) === node))
  const status = useApp((state) => state.terminalStatus[key])
  const refreshTerminals = useApp((state) => state.refreshTerminals)
  const online = useApp((state) => state.connection === ONLINE)
  const [listed, setListed] = useState(false)
  const exited = info?.exited || (listed && info === undefined)
  useLastScreen(exited ? null : { server, kind: "terminal", node, id })
  useVolumeLatches(opened > 0 && shown, screen)
  const backSendsEscape = useBackSendsEscape(shown, (data) => link.current?.input(data) !== undefined)
  const tap = useKeyTap()
  const seen = useRef<string | null>(null)
  const ending = useRef(false)

  // Goes back once the terminal it showed closes, as a login shell that exits does. End goes back itself.
  useEffect(() => {
    if (info !== undefined) seen.current = key
    else if (seen.current === key && focused && !ending.current) {
      seen.current = null
      router.back()
    }
  }, [info, key, focused])

  useEffect(() => {
    if (!online) return
    let current = true
    refreshTerminals(node).then(
      () => { if (current) setListed(true) },
      (error: unknown) => console.debug("Caudra could not list the terminals", error)
    )
    return () => {
      current = false
    }
  }, [online, node, refreshTerminals])

  useEffect(() => {
    if (opened === 0 || !shown) return
    screen.current?.reset()
    const linked = linkTerminal(id, { write: (output, drawn) => batches.write(output, drawn), mark: (mark, drawn) => batches.mark(mark, drawn) }, node)
    link.current = linked
    let rtt: number | null = null
    const measuring = setInterval(() => {
      const srtt = linked.rtt?.srtt ?? null
      if (srtt === rtt) return
      rtt = srtt
      screen.current?.setRtt(srtt)
    }, PING_SEEN_MS)
    return () => {
      clearInterval(measuring)
      linked.dispose()
      link.current = null
      batches.clear()
    }
  }, [opened, shown, id, node, linkTerminal, batches])

  useEffect(() => {
    if (opened > 0) screen.current?.restoreDraft(terminalDraft(storage, key))
  }, [opened, storage, key])

  // Tells the screen of the system's keyboard only once it is ready, through its handle: a prop changed
  // while the WebView starts reaches no view, and neither does a call once the screen unmounts.
  useEffect(() => {
    if (opened === 0) return
    if (!shown) {
      screen.current?.setKeyboard(false)
      return
    }
    const tell = (keyboard: boolean) => () => screen.current?.setKeyboard(keyboard)
    const listeners = [KeyboardEvents.addListener("keyboardWillShow", tell(true)), KeyboardEvents.addListener("keyboardWillHide", tell(false))]
    return () => {
      for (const listener of listeners) listener.remove()
    }
  }, [opened, shown])

  return (
    <View testID="terminal" className="flex-1 bg-background" style={[{ paddingBottom: insets.bottom }, fullScreenPadding(fullScreen.full, insets)]}>
      <Stack.Screen
        options={{
          title: status?.title ?? status?.cwd ?? (info ? terminalLabel(info) : TITLE),
          headerTitle: ({ children, tintColor }) => <TerminalTitle title={children} tint={tintColor} node={node} id={id} current={current} />,
          headerShown: !fullScreen.full,
          headerRight: ({ tintColor }) => (
            <View className="flex-row">
              <HeaderAction testID="terminal-keep-awake" label={keepAwake.label} icon={keepAwake.icon} tint={tintColor} onPress={keepAwake.toggle} />
              <HeaderAction testID="terminal-full-screen" label={FULL_SCREEN} icon={icons.fullScreen} tint={tintColor} onPress={fullScreen.enter} />
              <HeaderAction
                testID="terminal-end"
                label={END}
                icon={icons.stop}
                tint={tintColor}
                onPress={() => {
                  ending.current = true
                  void closeTerminal(id, node).then(() => router.back())
                }}
              />
            </View>
          ),
        }}
      />
      {exited && (
        <Text testID="terminal-exited" className="px-4 py-2 text-sm text-muted-foreground">
          {EXITED}
        </Text>
      )}
      <KeyboardAvoidingView behavior="padding" keyboardVerticalOffset={headerHeight} style={FILL}>
        <TerminalDom
          ref={screen}
          fontSize={fontSize}
          dark={dark}
          mirrorRows={MIRROR_ROWS}
          onReady={async () => setOpened((count) => count + 1)}
          onInput={async (data, binary) => link.current?.input(binary ? binaryBytes(data) : data) ?? null}
          onResize={async (size) => resizeTerminal(id, size, node)}
          onDrawn={async (write) => batches.drawn(write)}
          onFontSize={async (size) => setFontSize(size)}
          onPaste={async () => {
            const still = current()
            const text = await getStringAsync().catch(() => "")
            if (still()) screen.current?.paste(text)
          }}
          onTitle={async (title) => updateStatus(id, node, { title: title || null })}
          onCwd={async (cwd) => updateStatus(id, node, { cwd })}
          onProgress={async (progress) => updateStatus(id, node, { progress })}
          onNotify={async ({ title, body }) => signals.notice([title, body].filter(Boolean).join(": "))}
          onHaptic={async () => tap()}
          onDraft={async (text) => keepTerminalDraft(storage, key, text)}
          onBell={async () => {
            tap()
            signals.notice(BELL_NOTICE)
          }}
          onClipboard={async (text, source) => signals.clipboard(text, source)}
          onClipboardRead={signals.clipboardRead}
          onOpenUrl={async (url) => {
            if (!isWebLink(url)) return
            const still = current()
            Alert.alert(OPEN_LINK_ASK, url, [
              { text: CANCEL_LINK, style: "cancel" },
              {
                text: OPEN_LINK,
                onPress: () => {
                  if (still()) void Linking.openURL(url).catch(() => nativeNotifier.error(LINK_FAILED))
                },
              },
            ])
          }}
          onOpenFile={async (file) => {
            const still = current()
            const target = await resolveClickedFile(id, node, file)
            if (!still()) return
            if (typeof target === "string") nativeNotifier.message(target)
            else router.push(fileHref(targetPlace(node, target)))
          }}
          dom={DOM_PROPS}
        />
      </KeyboardAvoidingView>
      {status?.progress && !exited && <TerminalProgressBar progress={status.progress} />}
      {fullScreen.full && <FullScreenExit onExit={fullScreen.exit} onBack={backSendsEscape ? undefined : fullScreen.leave} actions={<>
        <SwitchTerminalButton node={node} id={id} current={current} />
        <KeepAwakeButton action={keepAwake} />
      </>} />}
    </View>
  )
}

export default function TerminalRoute() {
  const params = useLocalSearchParams<{ node: string; id: string }>()
  const [switching, setSwitching] = useState<SwitcherTab | null>(null)
  return <ServerScreen>{(connection) => <EdgeNavigation connection={connection} tab={switching} show={setSwitching}>
    <TerminalScreen server={connection.id} storage={connection.storage} node={nodeIdSchema.parse(params.node)} id={Number(params.id)} />
  </EdgeNavigation>}</ServerScreen>
}
