import { useEffect } from "react"

import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  AlertDialogTrigger,
} from "@/components/ui/alert-dialog"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import type { ConnectStatus } from "@/connect/api"
import { CONNECT_INTERFACE } from "@/lib/pair-interface"
import { useApp } from "@/store"

const REFRESH_MS = 5_000
export const CONNECT_UNAVAILABLE = "caudra connect is experimental and off on this server. Set connect = true under [experimental] in the global caudra.toml, then restart caudra serve."
export const FORGET_CONNECT = "This revokes the public address and removes its saved credentials. Devices using that address will disconnect."

export function connectLabel(status: ConnectStatus, now: number): string {
  if (status.state === "unavailable") return "Off"
  if (status.state === "off") return "Off"
  if (status.tunnel_error || status.certificate_error) return "Error"
  if (status.state !== "online") return "Connecting"
  return status.certificate_valid_until !== null && status.certificate_valid_until > now ? "Online" : "Waiting for certificate"
}

export function ConnectSection() {
  const status = useApp((state) => state.connectStatus)
  const error = useApp((state) => state.connectError)
  const busy = useApp((state) => state.connectBusy)
  const refresh = useApp((state) => state.refreshConnect)
  const change = useApp((state) => state.changeConnect)
  useEffect(() => {
    void refresh()
    const timer = window.setInterval(() => void refresh(), REFRESH_MS)
    return () => window.clearInterval(timer)
  }, [refresh])
  const available = status && status.state !== "unavailable"
  const active = available && status.state !== "off"
  return (
    <section className="flex flex-col gap-2 border-b pb-4" aria-label={CONNECT_INTERFACE} data-testid="connect-section">
      <div className="flex items-center justify-between gap-2">
        <h3 className="text-sm font-medium">{CONNECT_INTERFACE}</h3>
        <Badge variant="secondary" role="status" data-testid="connect-status">
          {busy === "enable" ? "Connecting" : error ? "Error" : status ? connectLabel(status, Date.now()) : "Loading…"}
        </Badge>
      </div>
      {status?.state === "unavailable" && <p className="text-xs text-muted-foreground">{CONNECT_UNAVAILABLE}</p>}
      {status?.host && <p className="break-all font-mono text-xs" data-testid="connect-url">https://{status.host}</p>}
      {error && <p role="alert" className="text-xs text-destructive">{error}</p>}
      {available && status.tunnel_error && <p role="alert" className="text-xs text-destructive">Tunnel: {status.tunnel_error}</p>}
      {available && status.certificate_error && <p role="alert" className="text-xs text-destructive">Certificate: {status.certificate_error}</p>}
      {available && (
        <div className="flex flex-wrap gap-2">
          <Button size="sm" variant="outline" disabled={busy !== null} onClick={() => void change(active ? "disable" : "enable")}>
            {active ? "Disable" : "Enable"}
          </Button>
          {(status.host || status.tunnel_error || status.certificate_error) && (
            <AlertDialog>
              <AlertDialogTrigger asChild>
                <Button size="sm" variant="outline" disabled={busy !== null}>Forget</Button>
              </AlertDialogTrigger>
              <AlertDialogContent>
                <AlertDialogHeader>
                  <AlertDialogTitle>Forget caudra connect?</AlertDialogTitle>
                  <AlertDialogDescription>{FORGET_CONNECT}</AlertDialogDescription>
                </AlertDialogHeader>
                <AlertDialogFooter>
                  <AlertDialogCancel>Cancel</AlertDialogCancel>
                  <AlertDialogAction variant="destructive" onClick={() => void change("forget")} data-testid="confirm-forget-connect">
                    Forget
                  </AlertDialogAction>
                </AlertDialogFooter>
              </AlertDialogContent>
            </AlertDialog>
          )}
        </div>
      )}
    </section>
  )
}
