import { useEffect, useState } from "react"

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
} from "#web/components/ui/alert-dialog"
import { Badge } from "#web/components/ui/badge"
import { Button } from "#web/components/ui/button"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { APPEAL, CAP_NOTICE, CONTACT_LABEL, FLOODED_LOG, FOREIGN_CERTIFICATE, KNOWN_NETWORKS, LABEL_PENDING, LABEL_PENDING_STATUS, LAST_CHECK, LOG_ENTRY_LABEL, MAYBE_ROTATED_AWAY, MORE_FOREIGN, ROTATE_CONNECT, ROTATE_HERE, ROTATE_LABEL, ROTATED_AWAY, ROTATING_LABEL, ROTATION_PENDING_HERE, ROTATION_PENDING_LABEL, SUSPENDED_CONNECT, SUSPENDED_LABEL, TRANSPARENCY_CHECKED, TRANSPARENCY_UNKNOWN, TRUST_MODEL_LABEL, TRUST_MODEL_URL, locationChoiceSchema, transportLine, type ConnectStatus, type LocationChoice } from "@/connect/api"
import { CONNECT_INTERFACE } from "@/lib/pair-interface"
import { useApp } from "@/store"

const REFRESH_MS = 5_000
export const CONNECT_UNAVAILABLE = "caudra connect is experimental and off on this server. Set connect = true under [experimental] in the global caudra.toml, then restart caudra serve."
export const FORGET_CONNECT = "This disconnects the device and queues revocation of its public address. If the relay is unreachable, caudra serve retries later, even while connect is off."
export const MOVE_CONNECT = "Moving gives this device a new address. Nodes that still reach this server over LAN or a tailnet learn the new address automatically. A node that reaches it only through connect needs a new invitation. Existing bookmarks and QR codes stop working."

function needsMove(status: ConnectStatus, location?: LocationChoice): boolean {
  if (location === undefined) return status.move_required
  return Boolean((status.host || status.device_id) && (!status.device_location || (location !== "auto" && location !== status.device_location)))
}

export function connectLabel(status: ConnectStatus, now: number): string {
  if (status.suspended) return SUSPENDED_LABEL
  if (status.state === "unavailable") return "Off"
  if (status.state === "off") return "Off"
  if (status.tunnel_error || status.certificate_error) return "Error"
  if (status.state === "registering") return "Registering"
  if (status.label_pending) return LABEL_PENDING_STATUS
  if (status.state !== "online") return "Connecting"
  return status.certificate_valid_until !== null && status.certificate_valid_until > now ? "Online" : "Waiting for certificate"
}

const HTTPS = "https://"

function moment(milliseconds: number): string {
  return new Date(milliseconds).toLocaleString()
}

/** Whether the log looks flooded, each foreign certificate the Certificate
 * Transparency watch found, then when its last full check succeeded, or that
 * the state is unknown. */
function Transparency({ transparency }: { transparency: ConnectStatus["transparency"] }) {
  const { checked_at: checkedAt, error, overflow, foreign, omitted } = transparency
  return (
    <>
      {overflow !== null && (
        <div role="alert" className="flex flex-col gap-1 text-xs text-destructive" data-testid="connect-flooded-log">
          <p>{FLOODED_LOG} It lists {overflow} certificates, so each check reads only the newest.</p>
          <p><a className="underline" href={TRUST_MODEL_URL} target="_blank" rel="noreferrer">{TRUST_MODEL_LABEL}</a></p>
        </div>
      )}
      {foreign.map((certificate) => (
        <div key={`${certificate.issuer}/${certificate.serial}`} role="alert" className="flex flex-col gap-1 text-xs text-destructive" data-testid="connect-foreign-certificate">
          <p>{FOREIGN_CERTIFICATE}</p>
          <p className="break-all">Serial {certificate.serial}, issued by {certificate.issuer}, valid from {moment(certificate.not_before)} until {moment(certificate.not_after)}.</p>
          <p className="flex gap-3">
            {certificate.link.startsWith(HTTPS) && <a className="underline" href={certificate.link} target="_blank" rel="noreferrer">{LOG_ENTRY_LABEL}</a>}
            <a className="underline" href={TRUST_MODEL_URL} target="_blank" rel="noreferrer">{TRUST_MODEL_LABEL}</a>
          </p>
        </div>
      ))}
      {omitted > 0 && <p role="alert" className="text-xs text-destructive" data-testid="connect-omitted-foreign">{omitted} {MORE_FOREIGN}</p>}
      {error !== null && (
        <p className="text-xs text-muted-foreground" data-testid="connect-transparency">
          {TRANSPARENCY_UNKNOWN} {error}.{checkedAt !== null && <> {LAST_CHECK} {moment(checkedAt)}.</>}
        </p>
      )}
      {error === null && checkedAt !== null && <p className="text-xs text-muted-foreground" data-testid="connect-transparency">{TRANSPARENCY_CHECKED} {moment(checkedAt)}.</p>}
    </>
  )
}

export function ConnectSection() {
  const status = useApp((state) => state.connectStatus)
  const error = useApp((state) => state.connectError)
  const busy = useApp((state) => state.connectBusy)
  const refresh = useApp((state) => state.refreshConnect)
  const change = useApp((state) => state.changeConnect)
  const pageHost = useApp((state) => state.connectPageHost)
  const movedAway = useApp((state) => state.connectMovedAway)
  const [pending, setPending] = useState<{ location?: LocationChoice; deviceId: string | null } | null>(null)
  const enable = async (location?: LocationChoice, deviceId?: string | null) => {
    const changed = await change("enable", location, deviceId)
    if (changed) setPending({ location, deviceId: changed.device_id })
  }
  useEffect(() => {
    void refresh()
    const timer = window.setInterval(() => void refresh(), REFRESH_MS)
    return () => window.clearInterval(timer)
  }, [refresh])
  const available = status && status.state !== "unavailable"
  const active = available && status.state !== "off"
  const here = status?.host === pageHost
  const transport = status && transportLine(status)
  return (
    <section className="flex flex-col gap-2 border-b pb-4" aria-label={CONNECT_INTERFACE} data-testid="connect-section">
      <div className="flex items-center justify-between gap-2">
        <h3 className="text-sm font-medium">{CONNECT_INTERFACE}</h3>
        <Badge variant="secondary" role="status" data-testid="connect-status">
          {status?.suspended ? SUSPENDED_LABEL : busy === "enable" ? "Connecting" : error ? "Error" : status ? connectLabel(status, Date.now()) : "Loading…"}
        </Badge>
      </div>
      {status?.state === "unavailable" && <p className="text-xs text-muted-foreground">{CONNECT_UNAVAILABLE}</p>}
      {status?.host && !status.suspended && <p className="break-all font-mono text-xs" data-testid="connect-url">https://{status.host}</p>}
      {active && status.label_pending && !status.suspended && <p className="text-xs text-muted-foreground" data-testid="connect-label-pending">{LABEL_PENDING}</p>}
      {active && status.rotation_pending && !status.suspended && <p className="text-xs text-muted-foreground" data-testid="connect-rotation-pending">{ROTATION_PENDING_LABEL} {status.rotation_pending}</p>}
      {active && status.rotation_pending && !status.suspended && here && <p role="alert" className="text-xs text-destructive" data-testid="connect-rotation-here">{ROTATION_PENDING_HERE}</p>}
      {movedAway && <p role="alert" className="text-xs text-destructive" data-testid="connect-rotated-away">{movedAway === "moved" ? ROTATED_AWAY : MAYBE_ROTATED_AWAY}</p>}
      {status?.rotation_refused && <p role="alert" className="text-xs text-destructive" data-testid="connect-rotation-refused">{status.rotation_refused}</p>}
      {status?.suspended && <p role="alert" className="text-xs text-destructive" data-testid="connect-suspension">
        {SUSPENDED_LABEL} ({status.suspended.reason_label}). {status.suspended.message && <>{status.suspended.message} </>}{status.suspended.contact && <>{CONTACT_LABEL} {status.suspended.contact} {APPEAL}. </>}{SUSPENDED_CONNECT}
      </p>}
      {status?.client_networks_capped_until != null && status.client_networks_capped_until > Date.now() && (
        <p className="text-xs text-muted-foreground" data-testid="connect-cap">
          {CAP_NOTICE} {new Date(status.client_networks_capped_until).toLocaleString()}. {KNOWN_NETWORKS}
        </p>
      )}
      {transport && <p className="text-xs text-muted-foreground" data-testid="connect-transport">{transport}</p>}
      {available && status.hosted && (
        <>
          <Select value={status.move_required ? "" : status.location_auto ? "auto" : status.location?.id ?? "auto"} disabled={busy !== null || status.suspended !== null} onValueChange={(value) => {
            const location = locationChoiceSchema.parse(value)
            if (needsMove(status, location)) setPending({ location, deviceId: status.device_id })
            else void enable(location)
          }}>
            <SelectTrigger aria-label="Location" size="sm"><SelectValue placeholder="Choose a location" /></SelectTrigger>
            <SelectContent>
              <SelectItem value="auto">Closest (automatic)</SelectItem>
              <SelectItem value="eu">Europe</SelectItem>
              <SelectItem value="us">United States</SelectItem>
            </SelectContent>
          </Select>
          {status.location && <p className="text-xs text-muted-foreground" data-testid="connect-location">{status.location.name}{status.location_auto ? " · chosen automatically" : ""}</p>}
        </>
      )}
      <AlertDialog open={pending !== null} onOpenChange={(open) => { if (!open) setPending(null) }}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Move caudra connect?</AlertDialogTitle>
            <AlertDialogDescription>{status?.host && `Current address: https://${status.host}. `}{MOVE_CONNECT}</AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>Cancel</AlertDialogCancel>
            <AlertDialogAction data-testid="confirm-move-connect" onClick={() => {
              if (pending) void enable(pending.location, pending.deviceId)
              setPending(null)
            }}>Move</AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
      {error && <p role="alert" className="text-xs text-destructive">{error}</p>}
      {available && status.tunnel_error && <p role="alert" className="text-xs text-destructive">Tunnel: {status.tunnel_error}</p>}
      {available && status.certificate_error && <p role="alert" className="text-xs text-destructive">Certificate: {status.certificate_error}</p>}
      {status && <Transparency transparency={status.transparency} />}
      {available && (
        <div className="flex flex-wrap gap-2">
          <Button size="sm" variant="outline" disabled={busy !== null || status.suspended !== null} onClick={() => {
            if (active) void change("disable")
            else if (status.move_required) setPending({ deviceId: status.device_id })
            else void enable()
          }}>
            {active ? "Disable" : "Enable"}
          </Button>
          {active && status.host && !status.suspended && (
            <AlertDialog>
              <AlertDialogTrigger asChild>
                <Button size="sm" variant="outline" disabled={busy !== null}>{busy === "rotate" ? ROTATING_LABEL : ROTATE_LABEL}</Button>
              </AlertDialogTrigger>
              <AlertDialogContent>
                <AlertDialogHeader>
                  <AlertDialogTitle>Rotate the caudra connect address?</AlertDialogTitle>
                  <AlertDialogDescription>Current address: https://{status.host}. {ROTATE_CONNECT}{here && <> {ROTATE_HERE}</>}</AlertDialogDescription>
                </AlertDialogHeader>
                <AlertDialogFooter>
                  <AlertDialogCancel>Cancel</AlertDialogCancel>
                  <AlertDialogAction onClick={() => void change("rotate")} data-testid="confirm-rotate-connect">Rotate</AlertDialogAction>
                </AlertDialogFooter>
              </AlertDialogContent>
            </AlertDialog>
          )}
          {(status.host || status.suspended || status.tunnel_error || status.certificate_error) && (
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
