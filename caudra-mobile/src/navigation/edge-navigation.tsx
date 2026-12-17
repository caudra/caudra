import { router } from "expo-router"
import { useRef, useState } from "react"
import { View, type GestureResponderEvent } from "react-native"

import { TERMINALS_ROUTE } from "~/navigation/routes"
import { Switcher } from "~/navigation/switcher"
import type { ServerConnection } from "~/servers/connection"
import { CurrentChat } from "~/sessions/session-row"

const RISE = 28
const DRIFT = 16
const PULL = 48
const EDGE = 16
const HANDLE = 96

type Side = "left" | "right"
type Point = { pageX: number; pageY: number }

function edgeSwipe(side: Side, start: Point) {
  const direction = side === "left" ? 1 : -1
  const x = start.pageX
  const y = start.pageY
  let turned: number | undefined
  let cancelled = false
  return (point: Point) => {
    const up = y - point.pageY
    const inward = direction * (point.pageX - x)
    if (turned === undefined) {
      if (up < -DRIFT || Math.abs(inward) > DRIFT) cancelled = true
      if (up >= RISE) turned = inward
    }
    return !cancelled && turned !== undefined && up >= RISE - DRIFT && inward - turned >= PULL
  }
}

function Handle({ side, open }: { side: Side; open: () => void }) {
  const track = useRef<ReturnType<typeof edgeSwipe> | null>(null)
  const [active, setActive] = useState(false)
  function cancel() {
    track.current = null
    setActive(false)
  }
  function move({ nativeEvent }: GestureResponderEvent) {
    if (nativeEvent.touches.length !== 1) return cancel()
    setActive(track.current?.(nativeEvent) ?? false)
  }
  function release({ nativeEvent }: GestureResponderEvent) {
    const done = nativeEvent.touches.length === 0 && track.current?.(nativeEvent)
    cancel()
    if (done) open()
  }
  return <View testID={`edge-${side}`} accessible={false} importantForAccessibility="no"
    style={{ position: "absolute", [side]: 0, top: "50%", marginTop: -HANDLE / 2, width: EDGE, height: HANDLE }}
    className={`justify-center ${side === "left" ? "items-start" : "items-end"}`}
    onStartShouldSetResponder={() => true}
    onResponderGrant={({ nativeEvent }) => { track.current = edgeSwipe(side, nativeEvent) }}
    onResponderStart={({ nativeEvent }) => { if (nativeEvent.touches.length > 1) cancel() }}
    onResponderMove={move} onResponderRelease={release} onResponderTerminate={cancel}>
    <View className={`h-12 w-0.5 rounded-full ${active ? "bg-primary" : "bg-muted-foreground/30"}`} />
  </View>
}

export function EdgeNavigation({ connection, sessionId, visible, show }: { connection: ServerConnection; sessionId?: string; visible: boolean; show: (open: boolean) => void }) {
  const close = () => show(false)
  return <>
    <Handle side="left" open={() => show(true)} />
    <Handle side="right" open={() => router.push(TERMINALS_ROUTE)} />
    {visible && <CurrentChat value={sessionId ? { id: sessionId, resume: close } : null}>
      <Switcher connection={connection} onClose={close} />
    </CurrentChat>}
  </>
}
