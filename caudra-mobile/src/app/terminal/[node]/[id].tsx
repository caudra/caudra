import { useEffect, useRef, useState } from "react"
import { Text, View } from "react-native"
import { Stack, router, useIsFocused, useLocalSearchParams } from "expo-router"
import { useHeaderHeight } from "expo-router/react-navigation"
import { KeyboardAvoidingView } from "react-native-keyboard-controller"
import { useSafeAreaInsets } from "react-native-safe-area-context"

import { toBase64 } from "@/lib/base64"
import { nodeIdSchema, nodeOf, type NodeId } from "@/lib/node"
import { useApp } from "@/store"
import { terminalLabel } from "@/terminal/api"
import type { TerminalLink } from "@/terminal/link"
import TerminalDom, { type TerminalHandle } from "~/dom/terminal"
import { useDark } from "~/dom/use-dark"
import { ServerScreen } from "~/servers/server-screen"
import { binaryBytes } from "~/terminal/bytes"
import { useForeground } from "~/terminal/use-foreground"
import { HeaderAction } from "~/workbench/header-action"

const TITLE = "Terminal"
const END = "End"
const EXITED = "The shell exited."
const FILL = { flex: 1 }
const DOM_STYLE = { style: FILL }

/**
 * One server terminal. Its socket lives here on the native side, as the store's link opens it,
 * and only while the screen has focus and the app is in the foreground: each open socket takes one of
 * the relay's connections.
 */
function TerminalScreen({ node, id }: { node: NodeId; id: number }) {
  const screen = useRef<TerminalHandle>(null)
  const link = useRef<TerminalLink | null>(null)
  const written = useRef(0)
  const drawn = useRef(new Map<number, () => void>())
  const [opened, setOpened] = useState(0)
  const foreground = useForeground()
  const focused = useIsFocused()
  const shown = foreground && focused
  const dark = useDark()
  const insets = useSafeAreaInsets()
  const headerHeight = useHeaderHeight()
  const linkTerminal = useApp((state) => state.linkTerminal)
  const resizeTerminal = useApp((state) => state.resizeTerminal)
  const closeTerminal = useApp((state) => state.closeTerminal)
  const fontSize = useApp((state) => state.terminalFontSize)
  const setFontSize = useApp((state) => state.setTerminalFontSize)
  const info = useApp((state) => state.terminals.find((terminal) => terminal.id === id && nodeOf(terminal) === node))

  useEffect(() => {
    if (opened === 0 || !shown) return
    const pending = drawn.current
    screen.current?.reset()
    const linked = linkTerminal(
      id,
      {
        write: (output, done) => {
          const write = ++written.current
          pending.set(write, done)
          screen.current?.write(write, toBase64(output))
        },
      },
      node
    )
    link.current = linked
    return () => {
      linked.dispose()
      link.current = null
      pending.clear()
    }
  }, [opened, shown, id, node, linkTerminal])

  return (
    <View testID="terminal" className="flex-1 bg-background" style={{ paddingBottom: insets.bottom }}>
      <Stack.Screen
        options={{
          title: info ? terminalLabel(info) : TITLE,
          headerRight: ({ tintColor }) => (
            <HeaderAction
              testID="terminal-end"
              label={END}
              tint={tintColor}
              onPress={() => void closeTerminal(id, node).then(() => router.back())}
            />
          ),
        }}
      />
      {info?.exited && (
        <Text testID="terminal-exited" className="px-4 py-2 text-sm text-muted-foreground">
          {EXITED}
        </Text>
      )}
      <KeyboardAvoidingView behavior="padding" keyboardVerticalOffset={headerHeight} style={FILL}>
        <TerminalDom
          ref={screen}
          fontSize={fontSize}
          dark={dark}
          onReady={async () => setOpened((count) => count + 1)}
          onInput={async (data, binary) => void link.current?.input(binary ? binaryBytes(data) : data)}
          onResize={async (size) => resizeTerminal(id, size, node)}
          onDrawn={async (write) => {
            drawn.current.get(write)?.()
            drawn.current.delete(write)
          }}
          onFontSize={async (size) => setFontSize(size)}
          dom={DOM_STYLE}
        />
      </KeyboardAvoidingView>
    </View>
  )
}

export default function TerminalRoute() {
  const params = useLocalSearchParams<{ node: string; id: string }>()
  return <ServerScreen>{() => <TerminalScreen node={nodeIdSchema.parse(params.node)} id={Number(params.id)} />}</ServerScreen>
}
