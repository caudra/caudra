import { useState } from "react"
import { ActivityIndicator, Pressable, Text, TextInput, View } from "react-native"
import { Stack } from "expo-router"

import { ScanPairingCode } from "~/qr/scan-pairing-code"
import { usePairing } from "~/servers/use-pairing"

const TITLE = "Pair a server"
const HINT = "On the computer running Caudra, run caudra serve pair, then scan the QR code it shows or paste the sign-in link it prints."
const PLACEHOLDER = "https://…/#code=…"
const SIGN_IN = "Sign in"
const SCAN = "Scan QR code"

export default function Pair() {
  const [link, setLink] = useState("")
  const [scanning, setScanning] = useState(false)
  const { busy, error, submit } = usePairing()
  const ready = link.trim() !== "" && !busy

  return (
    <View className="flex-1 gap-4 bg-background p-4">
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
      {error !== null && (
        <Text testID="pairing-error" className="text-sm text-destructive">
          {error}
        </Text>
      )}
    </View>
  )
}
