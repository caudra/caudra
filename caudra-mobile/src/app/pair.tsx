import { useEffect, useState } from "react"
import { ActivityIndicator, Pressable, ScrollView, Text, TextInput, View } from "react-native"
import { useStore } from "zustand"
import { Stack } from "expo-router"

import { ScanPairingCode } from "~/qr/scan-pairing-code"
import { usePairing } from "~/servers/use-pairing"
import { usePush } from "~/push/provider"
import { SetupChecklist, useReached } from "~/servers/setup-checklist"
import { useServers } from "~/servers/provider"

const TITLE = "Pair a server"
const HINT = "On the computer running Caudra, run caudra serve pair, then scan the QR code it shows or paste the sign-in link it prints."
const PLACEHOLDER = "https://…/#code=…"
const SIGN_IN = "Sign in"
const SCAN = "Scan QR code"
const CANCEL = "Cancel"
const NO_SERVER = "No server yet?"
const LAN_HINT = "On the same Wi-Fi: run caudra mobile setup --lan IP on your computer. Replace IP with its local network address. Use a network you trust because this link uses plain HTTP."
const CONNECT_HINT = "Away from home: run caudra mobile setup and choose Connect for a private HTTPS address. Then scan the code."
const TEST_HINT = "After pairing, open Settings to send a test notification. Once the push service accepts it, your phone should show it shortly."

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
    <ScrollView className="flex-1 bg-background" contentContainerClassName="gap-4 p-4" keyboardShouldPersistTaps="handled">
      <Stack.Screen options={{ title: TITLE }} />
      <Text className="text-sm text-muted-foreground">{HINT}</Text>
      <Pressable accessibilityRole="button" accessibilityState={{ expanded: walkthrough }} onPress={() => setWalkthrough(!walkthrough)}>
        <Text className="text-primary">{NO_SERVER}</Text>
      </Pressable>
      {walkthrough && <View className="gap-3">
        <Text className="text-foreground">{LAN_HINT}</Text>
        <Text className="text-foreground">{CONNECT_HINT}</Text>
      </View>}
      {scanning ? (
        <ScanPairingCode
          onLink={(scanned) => {
            setLink(scanned)
            setScanning(false)
            void submit(scanned)
          }}
        />
      ) : (
        <Pressable testID="scan" onPress={() => setScanning(true)} className="items-center rounded-md border border-border px-4 py-3">
          <Text className="font-medium text-foreground">{SCAN}</Text>
        </Pressable>
      )}
      <TextInput
        testID="pairing-link"
        value={link}
        onChangeText={setLink}
        placeholder={PLACEHOLDER}
        autoCapitalize="none"
        autoCorrect={false}
        keyboardType="url"
        className="rounded-md border border-border px-3 py-2 text-foreground"
        onSubmitEditing={() => ready && void submit(link)}
      />
      <Pressable
        testID="pair"
        disabled={!ready}
        onPress={() => void submit(link)}
        className={`items-center rounded-md bg-primary px-4 py-3 ${ready ? "" : "opacity-50"}`}
      >
        {busy ? <ActivityIndicator /> : <Text className="font-medium text-primary-foreground">{SIGN_IN}</Text>}
      </Pressable>
      {busy && <Pressable accessibilityRole="button" onPress={cancel}><Text className="text-primary">{CANCEL}</Text></Pressable>}
      <SetupChecklist reached={reached} allowed={allowed} accepted={!!pairedId && receipt === pairedId} />
      <Text className="text-sm text-muted-foreground">{TEST_HINT}</Text>
      {error !== null && (
        <Text testID="pairing-error" className="text-sm text-destructive">
          {error}
        </Text>
      )}
    </ScrollView>
  )
}
