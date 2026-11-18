import { BellIcon } from "lucide-react"
import { useEffect, useState } from "react"
import { toast } from "sonner"

import { DropdownMenuItem } from "#web/components/ui/dropdown-menu"
import { disableNotifications, enableNotifications, serverKey, subscription, unsupported } from "./browser"

type Choice = { enabled: true } | { key: string } | { reason: string }

export function NotificationSetting({ online }: { online: boolean }) {
  const [choice, setChoice] = useState<Choice>({ reason: "Checking notifications…" })
  const [busy, setBusy] = useState(false)
  useEffect(() => {
    let current = true
    async function read(): Promise<Choice> {
      const reason = unsupported()
      if (reason) return { reason }
      if (await subscription()) return { enabled: true }
      if (Notification.permission === "denied") return { reason: "Notifications blocked in browser settings" }
      return { key: await serverKey() }
    }
    if (online) void read().catch(() => ({ reason: "Notifications unavailable on this server" })).then((choice) => {
      if (current) setChoice(choice)
    })
    return () => { current = false }
  }, [online])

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
    }
  }
  return <DropdownMenuItem disabled={!online || busy || "reason" in choice} onSelect={() => void toggle()}>
    <BellIcon />{"reason" in choice ? choice.reason : "enabled" in choice ? "Turn off browser notifications" : "Turn on browser notifications"}
  </DropdownMenuItem>
}
