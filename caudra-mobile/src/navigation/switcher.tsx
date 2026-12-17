import { useEffect, useEffectEvent } from "react"
import { useWindowDimensions, View } from "react-native"
import { router, useNavigation } from "expo-router"

import { SheetFrame, SheetTitle } from "~/asks/controls"
import { TERMINALS_ROUTE } from "~/navigation/routes"
import type { ServerConnection } from "~/servers/connection"
import { Workspace } from "~/sessions/workspace"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"

const SWITCHER_TITLE = "Switch to"
export const TERMINALS = "Terminals"
const BODY_FRACTION = 0.72

export type SwitcherTab = "Sessions" | "Projects"

export function Switcher({ connection, tab, onClose }: { connection: ServerConnection; tab: SwitcherTab; onClose: () => void }) {
  const navigation = useNavigation()
  const { height } = useWindowDimensions()
  const left = useEffectEvent(onClose)

  useEffect(() => navigation.addListener("blur", () => left()), [navigation])

  function openTerminals() {
    onClose()
    router.push(TERMINALS_ROUTE)
  }

  return (
    <SheetFrame testID="switcher" visible onClose={onClose} header={
      <View className="flex-row items-center gap-2">
        <View className="min-w-0 flex-1"><SheetTitle icon={icons.grouping}>{SWITCHER_TITLE}</SheetTitle></View>
        <IconButton testID="switcher-terminals" icon={icons.terminal} label={TERMINALS} chipLabel={TERMINALS} onPress={openTerminals} />
      </View>
    }>
      <View className="shrink" style={{ height: height * BODY_FRACTION }}>
        <Workspace connection={connection} initialProjects={tab === "Projects"} />
      </View>
    </SheetFrame>
  )
}
