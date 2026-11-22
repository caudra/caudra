import { useEffect, useState } from "react"
import { Pressable, Text, TextInput, View } from "react-native"
import { useStore } from "zustand"
import { Stack } from "expo-router"

import { ScanPairingCode } from "~/qr/scan-pairing-code"
import { usePairing } from "~/servers/use-pairing"
import { usePush } from "~/push/provider"
import { SetupChecklist, useReached } from "~/servers/setup-checklist"
import { useServers } from "~/servers/provider"
import { Button } from "~/ui/button"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"
import { KeyboardScroll } from "~/ui/keyboard-scroll"
import { Notice } from "~/ui/notice"

const TITLE = "Pair a server"
const HINT = "Run caudra serve pair on your computer, then scan its QR code or paste its sign-in link."
const PLACEHOLDER = "https://…/#code=…"
const LINK_LABEL = "Sign-in link"
const KEYBOARD_GAP_PX = 16
const SIGN_IN = "Sign in"
const SCAN = "Scan QR code"
const CANCEL = "Cancel"
const NO_SERVER = "No server yet?"
const LAN_HINT = "Same Wi-Fi: run caudra mobile setup --lan IP, with your computer's local address as IP. The link uses plain HTTP, so use only a network you trust."
const CONNECT_HINT = "Away from home: run caudra mobile setup and choose Connect for a private HTTPS address, then scan the code."
const TEST_HINT = "After pairing, send a test notification from Settings."

export default function Pair() {
  const [link, setLink] = useState("")
  const [scanning, setScanning] = useState(false)
  const { busy, error, submit, cancel } = usePairing()
  const [walkthrough, setWalkthrough] = useState(false)
  const { active, pairing } = useServers()
  const manager = usePush()
  const allowed = useStore(manager.device, (device) => device.allowed)
  const reached = useReached(pairing ?? active)
  const pairedId = !pairing && active?.id
  const [receipt, setReceipt] = useState<string | null>(null)
  useEffect(() => {
    setReceipt(null)
    if (!pairedId || !reached) return
    let current = true
    void manager.registration(pairedId).lastAccepted().then((date) => { if (current && date) setReceipt(pairedId) }, () => {})
    return () => { current = false }
  }, [pairedId, reached, manager])
  const ready = link.trim() !== "" && !busy

  return (
    <KeyboardScroll className="flex-1 bg-background" contentContainerClassName="gap-4 p-4" keyboardShouldPersistTaps="handled" bottomOffset={KEYBOARD_GAP_PX}>
      <Stack.Screen options={{ title: TITLE }} />
      <Text className="text-sm text-muted-foreground">{HINT}</Text>
      {scanning ? (
        <ScanPairingCode
          onLink={(scanned) => {
            setLink(scanned)
            setScanning(false)
            void submit(scanned)
          }}
        />
      ) : (
        <Button testID="scan" tone="primary" icon={icons.scan} label={SCAN} onPress={() => setScanning(true)} />
      )}
      <View className="gap-2">
        <TextInput
          testID="pairing-link"
          accessibilityLabel={LINK_LABEL}
          value={link}
          onChangeText={setLink}
          placeholder={PLACEHOLDER}
          placeholderTextColorClassName="accent-muted-foreground"
          autoCapitalize="none"
          autoCorrect={false}
          keyboardType="url"
          className="min-h-11 rounded-md border border-border px-3 py-2 text-foreground"
          onSubmitEditing={() => ready && void submit(link)}
        />
        {error !== null && <Notice testID="pairing-error" tone="danger" text={error} />}
        <Button testID="pair" icon={icons.signIn} label={SIGN_IN} busy={busy} disabled={!ready} onPress={() => void submit(link)} />
        {busy && <Button tone="ghost" label={CANCEL} onPress={cancel} />}
      </View>
      <Pressable accessibilityRole="button" accessibilityState={{ expanded: walkthrough }} onPress={() => setWalkthrough(!walkthrough)}
        className="min-h-11 flex-row items-center gap-1 self-start">
        <Text className="text-primary">{NO_SERVER}</Text>
        <Icon icon={walkthrough ? icons.up : icons.down} size="sm" className="text-primary" />
      </Pressable>
      {walkthrough && <View className="gap-3">
        <Text className="text-foreground">{LAN_HINT}</Text>
        <Text className="text-foreground">{CONNECT_HINT}</Text>
      </View>}
      <SetupChecklist reached={reached} allowed={allowed} accepted={!!pairedId && receipt === pairedId} />
      <Text className="text-sm text-muted-foreground">{TEST_HINT}</Text>
    </KeyboardScroll>
  )
}
