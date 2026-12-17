import { useCallback, useState } from "react"
import { Platform, Text, View } from "react-native"
import { Stack, useFocusEffect } from "expo-router"
import { useStore } from "zustand"

import { useServers } from "~/servers/provider"
import type { ServerRecord } from "~/servers/registry"
import { serverName } from "~/servers/server-name"
import { CHATS_TITLE, TERMINAL_TITLE } from "~/settings/pages"
import { SettingsBlock, SettingsGroup, SettingsScroll, SettingSwitch } from "~/settings/rows"
import { chooseClipboardAccess, CLIPBOARD_CHOICES, clipboardAccess, type ClipboardChoice, type ClipboardUse } from "~/terminal/clipboard-access"
import { chooseTerminalPreference, useTerminalPreference, type TerminalPreferences } from "~/terminal/preferences"
import { ChoiceChips } from "~/ui/choice-chips"
import { chooseFullScreen, useFullScreenChoice } from "~/ui/full-screen"
import { chooseKeepAwake, useKeepAwakeChoice } from "~/ui/keep-awake"
import type { ScreenKind } from "~/ui/screen-choices"
import { terminalKeys } from "../../modules/terminal-keys"

const SCREEN = "Screen"
const KEYS = "Keys"
/** What Settings calls each kind of screen, in its switches' labels and test IDs. */
const SCREENS: Record<ScreenKind, string> = { terminal: "terminals", chat: "chats" }
const SWIPE_FOR_BARS = Platform.select({ android: " Swipe in from an edge of the screen to show the system bars for a moment.", default: "" })
const screenDetail = (where: string) =>
  `The full screen and keep screen on buttons in a ${where} change these too. The screen stays on only while the ${where} is open and the app is in the foreground.${SWIPE_FOR_BARS}`
const VOLUME_KEYS = "Volume keys as Ctrl and Fn"
const BACK_ESCAPE = "Back sends Escape"
const VOLUME_KEYS_DETAIL = "Volume down holds Ctrl and volume up holds Fn for the next key. With Fn, W, A, S and D are the arrows, P and N page up and down, T is Tab, E is Escape, and the digits are F1 to F10. A hardware keyboard's own volume keys still change the volume."
const BACK_ESCAPE_DETAIL = "Back sends Escape instead of leaving the terminal or full screen. The back arrow and Exit full screen still do."
const HAPTICS = "Haptic feedback"
const HAPTICS_DETAIL = "The phone vibrates briefly for each extra key and for the terminal's bell, if Android's touch feedback is on."
/** The terminal preferences this platform can keep. Only Android has the volume, Back and haptic hooks. */
const KEY_PREFERENCES: { key: keyof TerminalPreferences; testID: string; label: string; detail: string }[] = terminalKeys
  ? [
      { key: "volumeKeys", testID: "terminal-volume-keys", label: VOLUME_KEYS, detail: VOLUME_KEYS_DETAIL },
      { key: "backSendsEscape", testID: "terminal-back-escape", label: BACK_ESCAPE, detail: BACK_ESCAPE_DETAIL },
      { key: "haptics", testID: "terminal-haptics", label: HAPTICS, detail: HAPTICS_DETAIL },
    ]
  : []
const CLIPBOARD_USES: { use: ClipboardUse; label: string }[] = [
  { use: "write", label: "Programs may copy to the clipboard" },
  { use: "read", label: "Programs may read the clipboard" },
]
const CLIPBOARD_CHOICE_LABELS: Record<ClipboardChoice, string> = { ask: "Ask", always: "Always", never: "Never" }
const CLIPBOARD_OPTIONS = CLIPBOARD_CHOICES.map((value) => ({ value, label: CLIPBOARD_CHOICE_LABELS[value] }))
const clipboardTitle = (server: string) => `Clipboard on ${server}`
const CLIPBOARD_DETAIL = "Programs such as tmux and Neovim use OSC 52 to copy and paste. A program that reads the clipboard sees whatever you copied last, passwords included."

/** How a kind of screen opens and whether it keeps the display on. */
function ScreenGroup({ kind }: { kind: ScreenKind }) {
  const full = useFullScreenChoice(kind)
  const kept = useKeepAwakeChoice(kind)
  const screens = SCREENS[kind]
  return (
    <SettingsGroup title={SCREEN} footer={screenDetail(kind)}>
      <SettingSwitch testID={`full-screen-${screens}`} label={`Open ${screens} in full screen`} value={full} onChange={(value) => chooseFullScreen(kind, value)} />
      <SettingSwitch testID={`keep-awake-${screens}`} label={`Keep the screen on in ${screens}`} value={kept} onChange={(value) => chooseKeepAwake(kind, value)} />
    </SettingsGroup>
  )
}

function KeySwitch({ preference, testID, label, detail }: { preference: keyof TerminalPreferences; testID: string; label: string; detail: string }) {
  const value = useTerminalPreference(preference)
  return <SettingSwitch testID={testID} label={label} detail={detail} value={value} onChange={(chosen) => chooseTerminalPreference(preference, chosen)} />
}

/** What the shown server's terminal programs may do with the clipboard, which the server's own storage keeps. */
function ClipboardGroup({ server }: { server: ServerRecord }) {
  const { registry } = useServers()
  const storage = registry.storageFor(server.id)
  const [access, setAccess] = useState(() => clipboardAccess(storage))
  // A terminal's Always allow changes it while Settings waits in the stack.
  useFocusEffect(useCallback(() => setAccess(clipboardAccess(storage)), [storage]))
  return (
    <SettingsGroup title={clipboardTitle(serverName(server))} footer={CLIPBOARD_DETAIL}>
      <SettingsBlock>
        {CLIPBOARD_USES.map(({ use, label }) => (
          <View key={use} className="gap-2">
            <Text className="text-base text-foreground">{label}</Text>
            <ChoiceChips testID={`terminal-clipboard-${use}`} label={label} options={CLIPBOARD_OPTIONS} chosen={access[use]} onChoose={(choice) => {
              chooseClipboardAccess(storage, use, choice)
              setAccess(clipboardAccess(storage))
            }} />
          </View>
        ))}
      </SettingsBlock>
    </SettingsGroup>
  )
}

export function TerminalSettings() {
  const { registry } = useServers()
  const shown = useStore(registry.state, (state) => state.servers.find((server) => server.id === state.activeId))
  return (
    <>
      <Stack.Screen options={{ title: TERMINAL_TITLE }} />
      <SettingsScroll>
        <ScreenGroup kind="terminal" />
        {KEY_PREFERENCES.length > 0 && <SettingsGroup title={KEYS}>
          {KEY_PREFERENCES.map(({ key, ...preference }) => <KeySwitch key={key} preference={key} {...preference} />)}
        </SettingsGroup>}
        {shown && <ClipboardGroup key={shown.id} server={shown} />}
      </SettingsScroll>
    </>
  )
}

export function ChatSettings() {
  return (
    <>
      <Stack.Screen options={{ title: CHATS_TITLE }} />
      <SettingsScroll>
        <ScreenGroup kind="chat" />
      </SettingsScroll>
    </>
  )
}
