import { useEffect, useRef, useState } from "react"
import { AppState, Linking, Pressable, Text, View } from "react-native"
import { qr, QrScannerView, type ScannerState } from "../../modules/qr"
import { parsePairingLink } from "~/servers/pairing-link"

type State = ScannerState | "unsupported" | "checking" | "scanned"

function isPairingLink(text: string): boolean {
  try {
    parsePairingLink(text)
    return true
  } catch {
    return false
  }
}

const messages: Record<State, string> = {
  unsupported: "QR scanning is not available on this platform. Paste the sign-in link instead.",
  checking: "Checking camera permission…",
  starting: "Starting camera…",
  ready: "Point the camera at the QR code from caudra serve pair.",
  paused: "Camera paused.",
  "permission-denied": "Camera access is off. Allow it to scan, or paste the sign-in link instead.",
  "no-camera": "No camera is available. Paste the sign-in link instead.",
  error: "Could not open the camera. Try again or paste the sign-in link instead.",
  scanned: "Sign-in link scanned.",
}

export function ScanPairingCode({ onLink }: { onLink: (link: string) => void }) {
  const [state, setState] = useState<State>(qr ? "checking" : "unsupported")
  const [canAskAgain, setCanAskAgain] = useState(true)
  const [attempt, setAttempt] = useState(0)
  const [active, setActive] = useState(AppState.currentState === "active")
  const [unrelated, setUnrelated] = useState(false)
  const delivered = useRef(false)
  /** The attempt that already asked for the camera. Android's dialog sends the app to the background, so coming back must only read the answer, never ask again. */
  const asked = useRef<number | null>(null)

  useEffect(() => {
    const subscription = AppState.addEventListener("change", (value) => setActive(value === "active"))
    return () => subscription.remove()
  }, [])

  useEffect(() => {
    if (!qr || !active || delivered.current) return
    let cancelled = false
    const camera = qr
    async function prepare() {
      setState("checking")
      try {
        if (!camera.hasCamera()) {
          if (!cancelled) setState("no-camera")
          return
        }
        let permission = await camera.getCameraPermission()
        if (cancelled) return
        if (!permission.granted && permission.canAskAgain && asked.current !== attempt) {
          asked.current = attempt
          permission = await camera.requestCameraPermission()
        }
        if (cancelled) return
        setCanAskAgain(permission.canAskAgain)
        setState(permission.granted ? "starting" : "permission-denied")
      } catch {
        if (!cancelled) setState("error")
      }
    }
    void prepare()
    return () => { cancelled = true }
  }, [active, attempt])

  const scanning = active && (state === "starting" || state === "ready")
  return (
    <View className="gap-3 rounded-xl bg-background p-4">
      <Text className="text-lg font-semibold text-foreground">Scan the QR code</Text>
      {scanning && QrScannerView && (
        <View className="h-72 overflow-hidden rounded-lg">
          <QrScannerView
            style={{ flex: 1 }}
            onState={({ nativeEvent }) => {
              if (!delivered.current) setState(nativeEvent.state)
            }}
            onCode={({ nativeEvent }) => {
              if (delivered.current) return
              if (!isPairingLink(nativeEvent.text)) {
                setUnrelated(true)
                return
              }
              delivered.current = true
              setState("scanned")
              setUnrelated(false)
              onLink(nativeEvent.text)
            }}
          />
        </View>
      )}
      <Text className="text-muted-foreground" accessibilityLiveRegion="polite">{messages[state]}</Text>
      {unrelated && scanning && <Text className="text-muted-foreground">This QR code is not a Caudra sign-in link.</Text>}
      {(state === "permission-denied" || state === "error" || state === "scanned") && (
        <Pressable
          accessibilityRole="button"
          className="rounded-lg bg-primary px-4 py-3"
          onPress={() => {
            if (state === "permission-denied" && !canAskAgain) {
              void Linking.openSettings().catch(() => setState("error"))
            } else {
              delivered.current = false
              setUnrelated(false)
              setAttempt((value) => value + 1)
            }
          }}
        >
          <Text className="text-primary-foreground">{state === "permission-denied" ? canAskAgain ? "Allow camera" : "Open settings" : "Scan again"}</Text>
        </Pressable>
      )}
    </View>
  )
}
