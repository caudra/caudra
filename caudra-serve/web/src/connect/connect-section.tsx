import { useEffect, useState } from "react"
import { LoaderCircleIcon, RadioTowerIcon, SlidersHorizontalIcon } from "lucide-react"

import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { CONNECT_SUMMARY, ConnectDetails } from "#web/connect/connect-details"
import { ConnectAddress, FOREIGN_HOLD, ForgetConnect, PhaseBadge, TransparencyWarnings, WAITING_FOR_CERTIFICATE, WAITING_FOR_TUNNEL } from "#web/connect/connect-parts"
import { ConnectStepsInline } from "#web/connect/connect-steps"
import { APPEAL, CONTACT_LABEL, LABEL_PENDING, MAYBE_ROTATED_AWAY, ROTATED_AWAY, ROTATION_PENDING_HERE, ROTATION_PENDING_LABEL, SUSPENDED_CONNECT, SUSPENDED_LABEL, type ConnectStatus, type LocationChoice } from "@/connect/api"
import { connectProgress, connectRefreshMs, type ConnectPhase, type ConnectProgress } from "@/connect/progress"
import { CONNECT_INTERFACE } from "@/lib/pair-interface"
import { useApp } from "@/store"

export const CONNECT_UNAVAILABLE = "caudra connect is experimental and off on this server. Set connect = true under [experimental] in the global caudra.toml, then restart caudra serve."
export const MOVE_CONNECT = "Moving gives this device a new address. Nodes that still reach this server over LAN or a tailnet learn the new address automatically. A node that reaches it only through connect needs a new invitation. Existing bookmarks and QR codes stop working."
export const MOVE_BACK_CONNECT = "If the relay still knows the device this server kept at that location, the server returns to that address and its certificate, with no wait for a new certificate. Bookmarks and QR codes for that address then work again. Otherwise the server registers a new name there. Nodes that still reach this server over LAN or a tailnet learn the address automatically."
export const KEEPS_CURRENT = "This server keeps its current address and certificate, and gets both back if it moves back."
export const DETAILS_LABEL = "Details"
export const OFF_HOLD = "This address works again once connect is on."
const ERROR_LABEL = "Error"

function needsMove(status: ConnectStatus, location?: LocationChoice): boolean {
  if (location === undefined) return status.move_required
  return Boolean((status.host || status.device_id) && (!status.device_location || (location !== "auto" && location !== status.device_location)))
}

/** What the move dialog tells about `location`: a move back to an address the server kept there, or a move to a new one. */
function moveDetail(status: ConnectStatus, location?: LocationChoice): string {
  const effective = location ?? (status.location_auto ? "auto" : status.location?.id)
  const back = status.hosted ? status.kept.find((kept) => kept.location === effective) : undefined
  const parks = status.hosted && status.device_location !== null && status.device_host !== null
  const current = status.host ? `Current address: https://${status.host}. ` : ""
  const move = back ? `Moves back to https://${back.host}. ${MOVE_BACK_CONNECT}` : MOVE_CONNECT
  return `${current}${move}${parks ? ` ${KEEPS_CURRENT}` : ""}`
}

/** Why a browser cannot open the address yet, or null when it can. */
function addressHold(status: ConnectStatus, progress: ConnectProgress, now: number): string | null {
  if (status.transparency.foreign.length > 0) return FOREIGN_HOLD
  if (progress.browsable) return null
  if (progress.phase === "off") return OFF_HOLD
  return status.certificate_valid_until !== null && status.certificate_valid_until > now ? WAITING_FOR_TUNNEL : WAITING_FOR_CERTIFICATE
}

/** Connect's card in Devices: its phase, address, setup progress, and anything that needs attention. Details opens the rest. */
export function ConnectSection() {
  const status = useApp((state) => state.connectStatus)
  const error = useApp((state) => state.connectError)
  const busy = useApp((state) => state.connectBusy)
  const refresh = useApp((state) => state.refreshConnect)
  const change = useApp((state) => state.changeConnect)
  const pageHost = useApp((state) => state.connectPageHost)
  const movedAway = useApp((state) => state.connectMovedAway)
  const [pending, setPending] = useState<{ location?: LocationChoice; deviceId: string | null } | null>(null)
  const [details, setDetails] = useState(false)
  const now = Date.now()
  const progress = connectProgress(status, busy, now)
  const every = connectRefreshMs(status, progress.phase)
  const failed = error !== null && progress.phase !== "suspended"
  const phase: ConnectPhase = failed ? "error" : progress.phase
  const label = failed ? ERROR_LABEL : progress.label
  const enable = async (location?: LocationChoice, deviceId?: string | null) => {
    const changed = await change("enable", location, deviceId)
    if (changed) setPending({ location, deviceId: changed.device_id })
  }
  const turnOn = () => {
    if (status?.move_required) setPending({ deviceId: status.device_id })
    else void enable()
  }
  const chooseLocation = (location: LocationChoice) => {
    if (status && needsMove(status, location)) setPending({ location, deviceId: status.device_id })
    else void enable(location)
  }
  useEffect(() => {
    void refresh()
  }, [refresh])
  useEffect(() => {
    const timer = window.setInterval(() => void refresh(), every)
    return () => window.clearInterval(timer)
  }, [refresh, every])
  const available = status && status.state !== "unavailable"
  const active = available && status.state !== "off"
  const here = status?.host === pageHost
  const hold = status && addressHold(status, progress, now)
  const coming = progress.phase === "starting" || progress.phase === "error"
  return (
    <section className="flex flex-col gap-3 rounded-xl border bg-card p-3 text-card-foreground shadow-xs" aria-label={CONNECT_INTERFACE} data-testid="connect-section">
      <div className="flex flex-col gap-1">
        <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
          <RadioTowerIcon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
          <h3 className="flex-1 text-sm font-medium whitespace-nowrap">{CONNECT_INTERFACE}</h3>
          <PhaseBadge phase={phase} label={label} role="status" data-testid="connect-status" />
        </div>
        <p className="text-xs text-muted-foreground">{CONNECT_SUMMARY}</p>
      </div>
      {status?.state === "unavailable" && <p className="text-xs text-muted-foreground">{CONNECT_UNAVAILABLE}</p>}
      {status?.host && !status.suspended && <ConnectAddress host={status.host} browsable={progress.browsable} here={here} hold={hold ?? null} />}
      {coming && <ConnectStepsInline steps={progress.steps} />}
      {movedAway && <Notice tone="danger" role="alert" data-testid="connect-rotated-away">{movedAway === "moved" ? ROTATED_AWAY : MAYBE_ROTATED_AWAY}</Notice>}
      {status?.rotation_refused && <Notice tone="danger" role="alert" data-testid="connect-rotation-refused">{status.rotation_refused}</Notice>}
      {status?.suspended && (
        <Notice tone="danger" role="alert" data-testid="connect-suspension">
          {SUSPENDED_LABEL} ({status.suspended.reason_label}). {status.suspended.message && <>{status.suspended.message} </>}{status.suspended.contact && <>{CONTACT_LABEL} {status.suspended.contact} {APPEAL}. </>}{SUSPENDED_CONNECT}
        </Notice>
      )}
      {error && <Notice tone="danger" role="alert">{error}</Notice>}
      {available && status.tunnel_error && <Notice tone="danger" role="alert">Tunnel: {status.tunnel_error}</Notice>}
      {available && status.certificate_error && <Notice tone="danger" role="alert">Certificate: {status.certificate_error}</Notice>}
      {status && <TransparencyWarnings transparency={status.transparency} />}
      {active && !status.suspended && status.label_pending && <Notice tone="info" data-testid="connect-label-pending">{LABEL_PENDING}</Notice>}
      {active && !status.suspended && status.rotation_pending && (
        <>
          <Notice tone="warning" data-testid="connect-rotation-pending">{ROTATION_PENDING_LABEL} {status.rotation_pending}</Notice>
          {here && <Notice tone="danger" role="alert" data-testid="connect-rotation-here">{ROTATION_PENDING_HERE}</Notice>}
        </>
      )}
      {available && (
        <div className="flex flex-wrap items-center gap-2">
          {status.suspended ? (
            <ForgetConnect disabled={busy !== null} onForget={() => void change("forget")} />
          ) : (
            <>
              {!active && (
                <Button size="sm" disabled={busy !== null} onClick={turnOn}>
                  {busy === "enable" && <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" />}
                  Enable
                </Button>
              )}
              <Button size="sm" variant="outline" onClick={() => setDetails(true)} data-testid="connect-open-details">
                <SlidersHorizontalIcon aria-hidden />
                {DETAILS_LABEL}
              </Button>
            </>
          )}
        </div>
      )}
      {available && (
        <ConnectDetails
          open={details && !status.suspended}
          onOpenChange={setDetails}
          status={status}
          progress={progress}
          phase={phase}
          label={label}
          hold={hold ?? null}
          now={now}
          onEnable={turnOn}
          onLocation={chooseLocation}
        />
      )}
      <ConfirmAction
        open={pending !== null}
        onOpenChange={(open) => { if (!open) setPending(null) }}
        title="Move caudra connect?"
        detail={status ? moveDetail(status, pending?.location) : MOVE_CONNECT}
        confirm="Move"
        destructive={false}
        testId="confirm-move-connect"
        onConfirm={() => {
          if (pending) void enable(pending.location, pending.deviceId)
          setPending(null)
        }}
      />
    </section>
  )
}
