import { BellIcon, BellOffIcon } from "lucide-react"
import { useEffect, useState } from "react"
import { toast } from "sonner"

import { Button } from "#web/components/ui/button"
import { useApp } from "@/store"
import { disableNotifications, enableNotifications, serverKey, subscription, unsupported } from "./browser"
import { NOTIFICATIONS_BLOCKED, NOTIFICATIONS_OFF, NOTIFICATIONS_ON, TURN_OFF, TURN_ON } from "./notification-text"

const CHECKING = "Checking notifications…"
const UNAVAILABLE = "Notifications unavailable on this server"

type Choice = { enabled: true } | { key: string } | { reason: string }

/** Whether this browser shows the server's alerts, and a button that turns them on or off. */
export function BrowserNotifications() {
  const online = useApp((state) => state.connection === "online")
  const [choice, setChoice] = useState<Choice>({ reason: CHECKING })
  const [busy, setBusy] = useState(false)
  const [changes, setChanges] = useState(0)
  useEffect(() => {
    let current = true
    async function read(): Promise<Choice> {
      const reason = unsupported()
      if (reason) return { reason }
      if (await subscription()) return { enabled: true }
      if (Notification.permission === "denied") return { reason: NOTIFICATIONS_BLOCKED }
      return { key: await serverKey() }
    }
    if (online) void read().catch(() => ({ reason: UNAVAILABLE })).then((choice) => {
      if (current) setChoice(choice)
    })
    return () => { current = false }
  }, [online, changes])

  async function toggle() {
    if ("reason" in choice) return
    setBusy(true)
    try {
      if ("enabled" in choice) await disableNotifications()
      else await enableNotifications(choice.key)
      toast.success("enabled" in choice ? "Browser notifications turned off" : "Browser notifications turned on")
    } catch (error) {
      toast.error(error instanceof Error ? error.message : "Could not change notifications")
    } finally {
      setBusy(false)
      setChanges((count) => count + 1)
    }
  }
  const enabled = "enabled" in choice
  return (
    <section aria-label="Browser notifications" className="flex flex-col items-start gap-2" data-testid="browser-notifications">
      <p role="status" className="text-sm">{"reason" in choice ? choice.reason : enabled ? NOTIFICATIONS_ON : NOTIFICATIONS_OFF}</p>
      {!("reason" in choice) && (
        <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" disabled={!online || busy} onClick={() => void toggle()}>
          {enabled ? <BellOffIcon /> : <BellIcon />}
          {enabled ? TURN_OFF : TURN_ON}
        </Button>
      )}
    </section>
  )
}
